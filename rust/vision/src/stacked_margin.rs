//! Read a long annotation against the separate printed question lines it crosses.
use crate::{
    checked_papers::{extend, number, remove, rows, rows_for_review, text},
    desk,
    detector::{PageOcr, Row},
    ink::{self, BoxRect},
    photos::{self, PhotoResult},
};
use image::{GenericImageView, GrayImage, Rgb, RgbImage, imageops};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Write},
    path::Path,
    sync::LazyLock,
    time::{Duration, Instant},
};

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z0-9]+").unwrap());
// Black-on-white 6×10 glyphs rendered from Pillow 12.2's 10pt Aileron Regular.
// The font author permits redistribution, https://dotcolon.net/fonts/aileron/ .
const DIGITS: &[u8; 600] = include_bytes!("../native/aileron-digits.gray");
fn label(sheet: &mut RgbImage, left: u32, top: u32, n: i32) {
    for (col, c) in n.to_string().bytes().filter(u8::is_ascii_digit).enumerate() {
        let offset = usize::from(c - b'0') * 6;
        for y in 0..10 {
            for x in 0..6 {
                let px = left + (6 * col + x) as u32;
                let py = top + y as u32;
                if px < sheet.width() && py < sheet.height() {
                    sheet.put_pixel(px, py, Rgb([DIGITS[y * 60 + offset + x]; 3]));
                }
            }
        }
    }
}
fn words(s: &str) -> Vec<String> {
    WORD.find_iter(&s.to_lowercase())
        .map(|m| m.as_str().to_owned())
        .collect()
}

pub fn panels(
    image: &RgbImage,
    mask: &GrayImage,
    rows: &[Value],
    boxes: &[BoxRect],
    readings: &[Row],
) -> Option<[RgbImage; 2]> {
    let lines: Vec<_> = readings
        .iter()
        .map(|(b, t, _)| (*b, format!(" {} ", words(t).join(" "))))
        .collect();
    let mut anchors = Vec::new();
    for row in rows {
        let parts = words(&format!("{} {}", text(&row["before"]), text(&row["after"])));
        let n = number(row);
        if parts.len() < 4 || n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let cue = format!(" {} ", parts.join(" "));
        let hits: Vec<_> = lines.iter().filter(|(_, s)| s.contains(&cue)).collect();
        let [(b, _)] = hits.as_slice() else {
            return None;
        };
        anchors.push((n.parse::<i32>().ok()?, *b));
    }
    anchors.sort_unstable();
    let centers: Vec<_> = anchors.iter().map(|(_, b)| (b[1] + b[3]) / 2).collect();
    if anchors.len() < 2
        || anchors.windows(2).any(|w| w[0].0 + 1 != w[1].0)
        || centers.windows(2).any(|w| w[0] >= w[1])
    {
        return None;
    }
    let crosses = boxes.iter().any(|[_, y, r, b]| {
        centers
            .iter()
            .zip(&anchors)
            .filter(|(cy, (_, a))| y < *cy && *cy < b && *r <= a[0] + 2 * (a[3] - a[1]))
            .count()
            >= 2
    });
    if !crosses {
        return None;
    }
    let mut cuts = vec![(centers[0] - (centers[1] - centers[0])).max(0)];
    cuts.extend(centers.windows(2).map(|w| (w[0] + w[1]) / 2));
    let last = centers.len() - 1;
    cuts.push((2 * centers[last] - centers[last - 1]).min(image.height() as i32));
    let mut strips = Vec::new();
    for (&(n, [left, y, _, b]), band) in anchors.iter().zip(cuts.windows(2)) {
        let h = b - y;
        let (x0, x1) = ((left - 5 * h).max(0), (left + h).min(image.width() as i32));
        let (start, end) = (band[0], band[1]);
        if start >= end || x0 >= x1 {
            return None;
        }
        let tile = imageops::crop_imm(
            mask,
            x0 as u32,
            start as u32,
            (x1 - x0) as u32,
            (end - start) as u32,
        );
        let sep = RgbImage::from_fn(tile.width(), tile.height(), |x, y| {
            Rgb(
                [if image::GenericImageView::get_pixel(&*tile, x, y)[0] == 0 {
                    255
                } else {
                    0
                }; 3],
            )
        });
        if sep.pixels().all(|p| p[0] == 255) {
            return None;
        }
        let orig = imageops::crop_imm(
            image,
            x0 as u32,
            start as u32,
            ((left + 8 * h).min(image.width() as i32) - x0) as u32,
            (end - start) as u32,
        )
        .to_image();
        strips.push((n, [orig, sep]));
    }
    Some(std::array::from_fn(|col| {
        let w = 50
            + strips
                .iter()
                .map(|(_, ims)| ims[col].width())
                .max()
                .unwrap();
        let h = strips.iter().map(|(_, ims)| ims[col].height() + 12).sum();
        let mut sheet = RgbImage::from_pixel(w, h, Rgb([255; 3]));
        let mut pos = 0;
        for (n, im) in &strips {
            label(&mut sheet, 5, pos + im[col].height() / 2, *n);
            imageops::replace(&mut sheet, &im[col], 46, pos.into());
            pos += im[col].height() + 12;
        }
        sheet
    }))
}

pub fn apply_readings(record: &mut Value, observations: &Value) -> bool {
    let Some(items) = rows_for_review(record) else {
        return false;
    };
    let expected: HashSet<_> = items.iter().map(number).collect();
    let [a, b] = rows(observations) else {
        return false;
    };
    if [a, b].iter().any(|v| {
        v.as_object()
            .is_none_or(|m| m.len() != expected.len() || !m.keys().all(|k| expected.contains(k)))
    }) {
        return false;
    }
    for row in record["materials"][0]["items"].as_array_mut().unwrap() {
        let key = number(row);
        let first = &a[&key];
        let second = &b[&key];
        extend(
            row,
            &json!({"mark":"看不清","correction":"","ids":[],"paired_mark_verified":false}),
        );
        if first == second && matches!(text(first), "A" | "B" | "C" | "D") {
            remove(row, "correction_unclear");
            remove(row, "joined_margin_letters");
            extend(
                row,
                &json!({"margin_letter":first,"evidence":format!("按印刷题干分行，两个视角均读到红字 {}；本图无对应黑笔原选。",text(first))}),
            );
        } else {
            extend(
                row,
                &json!({"correction_unclear":true,"evidence":"两次分行读字未能确认红字，保留两份读数。"}),
            );
        }
    }
    record["margin_row_observations"] = observations.clone();
    true
}

const PROMPT: &str = "左栏是对应原卷题号。每行只抄该行中央的手写英文字母，忽略印刷题干、选项和其他行。这是笔迹辨认，不做题。看不清填 ?。只输出 JSON 对象，键为左栏题号，值为一个大写字母或 ?。";

pub fn review<F>(
    ocr: &mut PageOcr,
    record: &mut Value,
    path: &Path,
    data_dir: &Path,
    key: &str,
    allow_model: bool,
    timeout: Duration,
    deadline: Option<Instant>,
    ask: F,
) -> PhotoResult<bool>
where
    F: FnMut(&str, &RgbImage, Duration) -> PhotoResult<Value>,
{
    review_source(
        ocr,
        record,
        &crate::grade_page::Source::new(path),
        data_dir,
        key,
        allow_model,
        timeout,
        deadline,
        ask,
    )
}

pub(crate) fn review_source<F>(
    ocr: &mut PageOcr,
    record: &mut Value,
    source: &crate::grade_page::Source<'_>,
    data_dir: &Path,
    key: &str,
    allow_model: bool,
    timeout: Duration,
    deadline: Option<Instant>,
    mut ask: F,
) -> PhotoResult<bool>
where
    F: FnMut(&str, &RgbImage, Duration) -> PhotoResult<Value>,
{
    let Some(items) = rows_for_review(record) else {
        return Ok(false);
    };
    let target = data_dir.join("u2-margin").join(format!("{key}.rows.json"));
    let cached = match fs::read(&target) {
        Ok(v) => serde_json::from_slice::<Value>(&v).ok(),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if let Some(prior) = cached {
        return Ok(apply_readings(record, &prior));
    }
    if !allow_model {
        return Ok(false);
    }
    let image = source.upright(ocr)?;
    let mut marks = ink::detect(image)?;
    desk::recover(ocr, image, &mut marks)?;
    if marks.colour != "红" {
        return Ok(false);
    }
    let boxes = ink::red_marks(&marks.mask)?;
    let lines = ocr.rows(image, true, false)?;
    let Some(views) = panels(image, &marks.mask, items, &boxes, &lines) else {
        return Ok(false);
    };
    let end = Instant::now() + timeout;
    let end = deadline.map(|d| d.min(end)).unwrap_or(end);
    let mut obs = Vec::new();
    let ns: HashSet<_> = items.iter().map(number).collect();
    for view in views {
        let Some(remain) = end
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            return Ok(false);
        };
        let response = ask(PROMPT, &view, remain)?;
        let Some(map) = response
            .as_object()
            .filter(|m| m.len() == ns.len() && m.keys().all(|k| ns.contains(k)))
        else {
            return Ok(false);
        };
        let norm = map
            .iter()
            .map(|(n, value)| {
                (
                    n.clone(),
                    match value {
                        Value::String(s) => s.as_str().trim().to_uppercase(),
                        Value::Null => "NONE".to_owned(),
                        _ => value.to_string().trim().to_uppercase(),
                    }
                    .into(),
                )
            })
            .collect();
        obs.push(Value::Object(norm));
    }
    let observations = Value::Array(obs);
    let save = || -> PhotoResult<()> {
        let (mut f, physical) = photos::stage_beside(&target)?;
        serde_json::to_writer(&mut f, &observations)?;
        f.flush()?;
        f.persist(physical)?;
        Ok(())
    };
    if let Err(e) = save() {
        eprintln!("红笔分行结果写入失败：{e}");
    }
    Ok(apply_readings(record, &observations))
}
