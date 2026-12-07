use super::{Table, locate};
use crate::{
    detector::{PageOcr, Row},
    grade_inputs::{crop, url},
    grade_read::{Ask, ordered},
    grading,
    photos::PhotoResult,
};
use image::{Rgb, RgbImage, imageops};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
    thread,
};
static PROMPTS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../native/cloze-table-prompts.json")).unwrap()
});
pub fn request_purpose(messages: &Value) -> Option<&'static str> {
    let first = messages.get(0)?;
    if first["role"] == "system" {
        return ["_read_mark", "read"]
            .into_iter()
            .find(|key| PROMPTS[*key] == first["content"]);
    }
    (first["role"] == "user" && first["content"][0]["text"] == PROMPTS["_read_printed"])
        .then_some("_read_printed")
}
// Pillow's 19-point Aileron label. Letter advances are 10 for '#' and 11 for each digit.
const LABELS: &[u8; 2280] = include_bytes!("../../native/aileron-cloze-labels.gray");
fn label(canvas: &mut RgbImage, y: u32, n: &str) {
    let mut left = 3;
    for ch in std::iter::once(b'#').chain(n.bytes()) {
        let (start, width) = match ch {
            b'#' => (0, 10),
            b'0'..=b'9' => (10 + (ch - b'0') as usize * 11, 11),
            _ => continue,
        };
        for dy in 0..19 {
            for dx in 0..width {
                let (x, y) = (left + dx as u32, y + dy as u32);
                if x < canvas.width() && y < canvas.height() {
                    let a = LABELS[120 * dy + start + dx];
                    canvas.put_pixel(x, y, Rgb([255 - a, 255 - a, 255]));
                }
            }
        }
        left += width as u32;
    }
}
pub fn printed_blanks(
    image: &RgbImage,
    rows: &[Row],
    table: &Table,
) -> (Option<RgbImage>, BTreeSet<String>) {
    let wanted = table
        .closeups
        .keys()
        .map(i32::to_string)
        .collect::<BTreeSet<_>>();
    let mut boxes = Vec::<(&str, Vec<[i32; 4]>)>::new();
    for (b, t, _) in rows {
        let n = t.trim();
        if b[1] <= table.passage_bounds[0] || b[1] >= table.passage_bounds[1] || !wanted.contains(n)
        {
            continue;
        }
        if let Some((_, rs)) = boxes.iter_mut().find(|(k, _)| *k == n) {
            rs.push(*b)
        } else {
            boxes.push((n, vec![*b]))
        }
    }
    let mut strips = Vec::new();
    let mut located = BTreeSet::new();
    for (n, bs) in boxes {
        let [[x, y, r, end]] = bs.as_slice() else {
            continue;
        };
        let h = (end - y).max(10);
        let top = table.passage_bounds[0].max(y - 2 * h);
        let bottom = table.passage_bounds[1].min(end + 2 * h);
        let mut strip = crop(image, [0, top, image.width() as i32, bottom]);
        let (left, up, right, down) = (x - 3, y - top - 2, r + 3, end - top + 2);
        for py in up.max(0)..=down.min(strip.height() as i32 - 1) {
            for px in left.max(0)..=right.min(strip.width() as i32 - 1) {
                if px < left + 2 || py < up + 2 || px > right - 2 || py > down - 2 {
                    strip.put_pixel(px as u32, py as u32, Rgb([0, 0, 255]));
                }
            }
        }
        strips.push((n, strip));
        located.insert(n.to_string());
    }
    if strips.is_empty() {
        return (None, located);
    }
    let height = strips.iter().map(|(_, s)| s.height() + 5).sum();
    let mut sheet = RgbImage::from_pixel(image.width() + 50, height, Rgb([255; 3]));
    let mut y = 0;
    for (n, strip) in strips {
        label(&mut sheet, y + strip.height() / 2, n);
        imageops::replace(&mut sheet, &strip, 50, y.into());
        y += strip.height() + 5;
    }
    (Some(sheet), located)
}
pub fn written_b(img: &RgbImage) -> PhotoResult<bool> {
    unsafe extern "C" {
        fn aa_written_b(gray: *const u8, width: i32, height: i32) -> i32;
    }
    let gray = img.pixels().map(crate::ink::grayscale).collect::<Vec<_>>();
    match unsafe { aa_written_b(gray.as_ptr(), img.width() as i32, img.height() as i32) } {
        1 => Ok(true),
        0 => Ok(false),
        _ => Err("无法复核手写字母的封闭笔画".into()),
    }
}
fn pic(img: &RgbImage, scale: f64) -> PhotoResult<Value> {
    Ok(json!({"type":"image_url","image_url":{"url":url(img,92,scale)?}}))
}
fn call(ask: &Ask, messages: Value) -> PhotoResult<Value> {
    Ok(grading::response_json(&ask(&messages, None, None, 3)?)?)
}
fn string(value: &Value) -> String {
    match value {
        Value::String(s) => s.to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}
fn letter(s: &str) -> bool {
    matches!(s, "A" | "B" | "C" | "D")
}
#[derive(Clone)]
struct Mark {
    mark: String,
    correction: String,
    student: String,
}
fn read_mark(views: &[RgbImage; 2], ask: &Ask) -> PhotoResult<Option<Mark>> {
    let content = views
        .iter()
        .map(|im| pic(im, (480. / f64::from(im.width())).clamp(1., 4.)))
        .collect::<PhotoResult<Vec<_>>>()?;
    let value = call(
        ask,
        json!([{"role":"system","content":PROMPTS["_read_mark"]},{"role":"user","content":content}]),
    )?;
    let mut mark = string(&value["mark"]);
    if !matches!(mark.as_str(), "对" | "错" | "未批改" | "看不清") {
        return Ok(None);
    }
    let mut correction = string(&value["correction"]).trim().to_uppercase();
    if !letter(&correction) || mark != "错" {
        correction.clear();
    }
    if correction != "B" && written_b(&views[0])? {
        mark = "错".into();
        correction = "B".into();
    }
    let mut student = string(&value["student"]).trim().to_uppercase();
    if !letter(&student) {
        student = "?".into();
    }
    Ok(Some(Mark {
        mark,
        correction,
        student,
    }))
}
fn by_number(value: &Value) -> BTreeMap<String, Value> {
    value["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r.is_object())
        .map(|r| (string(&r["number"]), r.clone()))
        .collect()
}
pub fn read(ocr: &mut PageOcr, image: &RgbImage, ask: &Ask) -> PhotoResult<Option<Value>> {
    let rows = ocr.rows(image, true, false)?;
    let Some(table) = locate(ocr, image, &rows)? else {
        return Ok(None);
    };
    let (excerpts, located) = printed_blanks(image, &rows, &table);
    let wanted = table
        .closeups
        .keys()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join("、");
    let body = json!([{"role":"system","content":PROMPTS["read"]},{"role":"user","content":[pic(image,1.)?,{"type":"text","text":format!("选项表为 {} 至 {}，只抄第 {} 空的原文和选项。全表的点题记号都要读。{}",table.numbers.start,table.numbers.end-1,wanted,grading::STUDENT_MARKS)}]}]);
    let jobs = table.closeups.iter().collect::<Vec<_>>();
    let (value, marks, anchors) = thread::scope(|scope| -> PhotoResult<_> {
        let printed=scope.spawn(||->PhotoResult<_>{
            let Some(excerpts)=excerpts.as_ref()else{return Ok(BTreeMap::new())};
            let v=call(ask,json!([{"role":"user","content":[{"type":"text","text":PROMPTS["_read_printed"]},pic(excerpts,1.)?]}]))?;
            Ok(by_number(&v))
        });
        let marks = scope.spawn(|| {
            ordered(
                &jobs,
                if excerpts.is_some() { 5 } else { 6 },
                |(n, views)| Ok((**n, read_mark(views, ask)?)),
            )
            .into_iter()
            .collect::<PhotoResult<BTreeMap<_, _>>>()
        });
        let result = call(ask, body)?;
        Ok((
            result,
            marks.join().map_err(|_| "订正特写读取中断")??,
            printed
                .join()
                .map_err(|_| "印刷正文读取中断")?
                .unwrap_or_default(),
        ))
    })?;
    if !value.is_object() || !matches!(string(&value["other_marking"]).trim(), "" | "无" | "没有")
    {
        return Ok(None);
    }
    let page = value["students"]
        .as_array()
        .filter(|v| v.len() == table.numbers.len());
    let numbered = by_number(&value);
    let mut items = Vec::new();
    for (i, n) in table.numbers.enumerate() {
        let mut student = page
            .map(|v| string(&v[i]).trim().to_uppercase())
            .unwrap_or_else(|| "?".into());
        if !letter(&student) && !student.is_empty() {
            student = "?".into();
        }
        let m = match marks.get(&n) {
            Some(Some(m)) => m.clone(),
            Some(None) => read_mark(&table.closeups[&n], ask)?.unwrap_or(Mark {
                mark: "看不清".into(),
                correction: String::new(),
                student: "?".into(),
            }),
            None => Mark {
                mark: if student.is_empty() {
                    "未作答"
                } else {
                    "未批改"
                }
                .into(),
                correction: String::new(),
                student: student.clone(),
            },
        };
        let original = if m.mark == "错" && !m.correction.is_empty() && m.student == m.correction {
            if student.is_empty() || student == m.correction {
                "?".into()
            } else {
                student
            }
        } else {
            m.student
        };
        let num = n.to_string();
        let row = numbered.get(&num).unwrap_or(&Value::Null);
        let anchor = anchors.get(&num).filter(|v| {
            located.contains(&num)
                && !string(&v["before"]).is_empty()
                && !string(&v["after"]).is_empty()
        });
        let mut item = json!({"number":num,"student":original,"mark":m.mark,"correction":m.correction,"evidence":"按印刷选项行分离批改笔迹并读特写","located":anchor.is_some(),"ids":[],"hint":""});
        for field in ["before", "after", "options"] {
            let source = if field == "options" {
                row
            } else {
                anchor.unwrap_or(row)
            };
            item[field] = string(&source[field])
                .trim()
                .chars()
                .take(250)
                .collect::<String>()
                .into();
        }
        items.push(item);
    }
    let material = string(&value["material"]);
    let material = if material.is_empty() {
        "完形填空"
    } else {
        &material
    };
    Ok(Some(
        json!({"materials":[{"material":material.chars().take(120).collect::<String>(),"type":"完形填空","items":items}],"note":"按原图选项表逐行核对","red_marks":table.closeups.len(),"student_marks":grading::student_marks(std::slice::from_ref(&value))}),
    ))
}
