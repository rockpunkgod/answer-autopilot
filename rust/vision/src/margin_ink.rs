//! Recheck ambiguous margin letters against the paper, its printed question and independent views.
use crate::{
    checked_papers::{extend, number, remove, rows, text, truthy},
    detector::{PageOcr, Row},
    grade_inputs::{self, crop},
    grade_page::{self, Grader},
    grade_read::ordered,
    grading,
    ink::BoxRect,
    mark_geometry::{self, Shape, reading_rows},
    photos::{self, PhotoResult},
    reading_ink,
};
use image::{GrayImage, Rgb, RgbImage};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::Path,
    sync::LazyLock,
    time::Instant,
};
mod choices;
pub mod views;
type Pos = (usize, usize);
fn at(v: &Value, (m, i): Pos) -> &Value {
    &v["materials"][m]["items"][i]
}
fn row(v: &mut Value, (m, i): Pos) -> &mut Value {
    &mut v["materials"][m]["items"][i]
}
fn ids(r: &Value) -> BTreeSet<usize> {
    rows(&r["ids"])
        .iter()
        .filter_map(|i| i.as_u64().and_then(|v| v.try_into().ok()))
        .collect()
}
static MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:第\s*(\d+)\s*题|题\s*(\d+))").unwrap());
static NEGATIVE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"黑笔|铅笔|没有|未见|未发现|[无非]红").unwrap());
static RED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"红[色笔]?.{0,5}[勾钩叉√×]").unwrap());
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d{1,2})[.．、)]?\s*$").unwrap());
static A: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*A[.．、]\s*\S").unwrap());
fn claims(v: &Value, n: &str) -> Vec<String> {
    let mut out = Vec::new();
    for look in rows(&v["looks"]).iter().skip(2) {
        for s in text(&look["note"]).split(['。', '；', ';', '\n']) {
            let mut captures = MENTION.captures_iter(s);
            if let Some(m) = captures.next()
                && captures.next().is_none()
                && m.iter().skip(1).flatten().any(|num| num.as_str() == n)
                && !NEGATIVE.is_match(s)
                && RED.is_match(s)
            {
                out.push(s.to_string());
            }
        }
    }
    out
}
fn circled(
    mask: &GrayImage,
    readings: &[Row],
    wanted: &BTreeMap<String, Vec<String>>,
) -> PhotoResult<HashSet<String>> {
    unsafe extern "C" {
        fn aa_circled_rows(
            m: *const u8,
            w: i32,
            h: i32,
            boxes: *const i32,
            count: i32,
            wanted: *const u8,
            result: *mut u8,
        ) -> i32;
    }
    let boxes = readings.iter().flat_map(|r| r.0).collect::<Vec<_>>();
    let ns = readings
        .iter()
        .map(|(_, t, _)| {
            NUMBER
                .captures(t)
                .map(|m| m[1].to_string())
                .filter(|n| wanted.contains_key(n))
        })
        .collect::<Vec<_>>();
    let keys = ns.iter().map(|v| u8::from(v.is_some())).collect::<Vec<_>>();
    let mut found = vec![0; readings.len()];
    if unsafe {
        aa_circled_rows(
            mask.as_ptr(),
            mask.width() as i32,
            mask.height() as i32,
            boxes.as_ptr(),
            readings.len() as i32,
            keys.as_ptr(),
            found.as_mut_ptr(),
        )
    } == 0
    {
        return Err("圈号笔迹暂未核清".into());
    }
    Ok(ns
        .into_iter()
        .zip(found)
        .filter(|(_, b)| *b != 0)
        .filter_map(|(n, _)| n)
        .collect())
}
static LEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[(（]?\s*(\d{1,2})(?:\D|$)").unwrap());
#[derive(Debug)]
pub struct Region {
    pub n: i32,
    pub id: usize,
    pub b: BoxRect,
    pub stem_ids: Vec<usize>,
    pub context: BoxRect,
    /// Where the letter was written: "选项旁" beside option A, "题号旁" beside the question number.
    pub beside: &'static str,
}
/// A tall faint mark written left of (or over) one printed question number of this page, on
/// that number's line or one line away, is that question's margin letter.
pub fn beside_number(
    lines: &[Row],
    numbers: &HashSet<i32>,
    boxes: &[BoxRect],
    id: usize,
    b: BoxRect,
    (width, height): (u32, u32),
) -> Option<Region> {
    let [x, y, right, bottom] = b;
    let hits = lines
        .iter()
        .filter_map(|(row, t, _)| {
            let n = LEADING.captures(t)?[1].parse::<i32>().ok()?;
            let h = row[3] - row[1];
            (numbers.contains(&n)
                && y <= row[3] + h
                && bottom >= row[1] - h
                && 2 * (row[0] - 4 * h) <= x + right
                && x + right <= 2 * (row[0] + h))
                .then_some((n, *row))
        })
        .collect::<Vec<_>>();
    let [(n, [sx, sy, ex, ey])] = hits[..] else {
        return None;
    };
    let h = ey - sy;
    let stem_ids = boxes
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            2 * (sx - h) <= b[0] + b[2]
                && b[0] + b[2] <= 2 * ex
                && 2 * sy <= b[1] + b[3]
                && b[1] + b[3] <= 2 * ey
        })
        .map(|(i, _)| i + 1)
        .collect();
    Some(Region {
        n,
        id,
        b,
        stem_ids,
        context: [
            (x - h).min(sx - 2 * h).max(0),
            (sy.min(y) - h / 2).max(0),
            (sx + 8 * h).min(width as i32),
            (ey.max(bottom) + h / 2).min(height as i32),
        ],
        beside: "题号旁",
    })
}
pub fn regions(
    ocr: &mut PageOcr,
    image: &RgbImage,
    mask: &GrayImage,
    boxes: &[BoxRect],
    candidates: &BTreeSet<usize>,
    numbers: &HashSet<i32>,
    readings: Option<&[Row]>,
) -> PhotoResult<Vec<Region>> {
    let mut faint = Vec::new();
    for &id in candidates {
        let Some(&b) = id.checked_sub(1).and_then(|i| boxes.get(i)) else {
            continue;
        };
        let [x, y, r, end] = b;
        if end - y <= r - x || mark_geometry::shape(mask, b) != Shape::Other {
            continue;
        }
        let mut contrast = Vec::new();
        for yy in y as u32..end as u32 {
            for xx in x as u32..r as u32 {
                if mask.get_pixel(xx, yy)[0] > 0 {
                    let p = image.get_pixel(xx, yy);
                    contrast.push(f64::from(p[0]) - f64::from(p[1].max(p[2])));
                }
            }
        }
        if !contrast.is_empty() && mark_geometry::percentile(&mut contrast, 0.5) <= 30. {
            faint.push((id, b));
        }
    }
    if faint.is_empty() {
        return Ok(vec![]);
    }
    let local_rows;
    let lines = match readings {
        Some(v) => v,
        None => {
            local_rows = ocr.rows(image, true, false)?;
            &local_rows
        }
    };
    let starts = lines
        .iter()
        .filter(|(_, t, _)| A.is_match(t))
        .map(|(b, _, _)| b)
        .collect::<Vec<_>>();
    let anchors = reading_ink::locations(lines, image.width(), numbers);
    let mut out = Vec::new();
    for (id, b) in faint {
        let [x, y, right, bottom] = b;
        let near = starts
            .iter()
            .copied()
            .filter(|a| {
                let h = a[3] - a[1];
                2 * (a[0] - 2 * h) <= x + right
                    && x + right <= 2 * a[0]
                    && 2 * a[1] - h <= y + bottom
                    && y + bottom < 2 * (a[1] + 2 * h)
                    && bottom - y >= h
            })
            .collect::<Vec<_>>();
        let &[&[a, ay, c, d]] = near.as_slice() else {
            let size = (image.width(), image.height());
            out.extend(beside_number(lines, numbers, boxes, id, b, size));
            continue;
        };
        let h = d - ay;
        let left = (x - h).min(a - 2 * h).max(0);
        let top = (ay - 3 * h).max(0);
        let rx = c.max(a + 8 * h).min(image.width() as i32);
        let mut local = anchors
            .iter()
            .filter(|(_, s)| left <= s[0] && s[0] <= a && top <= s[1] && s[1] < ay && s[3] <= d)
            .map(|(&n, &s)| (n, s))
            .collect::<BTreeMap<_, _>>();
        if local.is_empty() {
            let region = crop(
                image,
                [left, top, rx, (ay + h / 2).min(image.height() as i32)],
            );
            local =
                reading_ink::locations(&ocr.rows(&region, true, false)?, region.width(), numbers)
                    .into_iter()
                    .map(|(n, [x, y, r, b])| (n, [x + left, y + top, r + left, b + top]))
                    .collect();
        }
        if local.len() != 1 {
            continue;
        }
        let (n, [sx, sy, ex, ey]) = local.into_iter().next().unwrap();
        let stem_ids = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                2 * (sx - (ey - sy)) <= b[0] + b[2]
                    && b[0] + b[2] <= 2 * ex
                    && 2 * sy <= b[1] + b[3]
                    && b[1] + b[3] <= 2 * ey
            })
            .map(|(i, _)| i + 1)
            .collect();
        out.push(Region {
            n,
            id,
            b,
            stem_ids,
            context: [
                left,
                (sy - h / 2).max(0),
                rx,
                (d.max(bottom + h)).min(image.height() as i32),
            ],
            beside: "选项旁",
        });
    }
    Ok(out)
}
fn apply(v: &mut Value, regions: &[Region], saved: &Value) -> Vec<String> {
    let mut warnings = Vec::new();
    let all = reading_rows(v);
    for r in regions {
        let n = r.n;
        let receipt = &saved[r.id.to_string()];
        if receipt["number"] != n.to_string() {
            continue;
        }
        let owners = all
            .iter()
            .filter(|(k, _)| *k == n)
            .map(|(_, p)| *p)
            .collect::<Vec<_>>();
        let [p] = owners[..] else { continue };
        if regions.iter().filter(|reg| reg.n == n).count() != 1 {
            continue;
        }
        let target = row(v, p);
        if truthy(&target["paired_mark_verified"]) || truthy(&target["frame_region_ids"]) {
            continue;
        }
        let assigned = r
            .stem_ids
            .iter()
            .copied()
            .chain([r.id])
            .collect::<BTreeSet<_>>();
        if !ids(target).is_subset(&assigned) {
            continue;
        }
        let l = text(&receipt["letter"]);
        if !l.is_empty() {
            if truthy(&target["correction"]) && target["correction"] != l {
                continue;
            }
            let mark = if target["student"] == l {
                "看不清"
            } else {
                "错"
            };
            extend(
                target,
                &json!({"mark":mark,"correction":l,"ids":[r.id],"margin_letter_verified":true,"evidence":format!("印刷第{n}题{}的浅红字母，经局部原图与分色复读为 {l}。", r.beside)}),
            );
            remove(target, "correction_unclear");
            for &(_, other) in &all {
                if other == p {
                    continue;
                }
                let item = row(v, other);
                let used = ids(item);
                if !used.is_empty()
                    && used.is_subset(&assigned)
                    && !truthy(&item["paired_mark_verified"])
                    && !truthy(&item["margin_letter_verified"])
                    && !truthy(&item["correction"])
                {
                    extend(
                        item,
                        &json!({"mark":"看不清","ids":[],"evidence":format!("原判所用色笔落在印刷第{n}题，当前题对错待核。")}),
                    );
                }
            }
        } else if (truthy(&receipt["open_arc"])
            || truthy(&receipt["single_bowl"])
            || rows(&receipt["views"])
                .iter()
                .any(|v| matches!(text(v), "A" | "B" | "C" | "D")))
            && !truthy(&target["correction"])
        {
            let note = format!("第{n}题的浅红笔迹在不同视角下读法有分歧。");
            extend(
                target,
                &json!({"mark":"看不清","correction_unclear":true,"evidence":note}),
            );
            warnings.push(note);
        }
    }
    warnings
}
fn observe(
    image: &RgbImage,
    mask: &GrayImage,
    regions: &[Region],
    key: &str,
    g: &Grader,
    allow: bool,
    deadline: Option<Instant>,
) -> Value {
    let file = g.home.join("u2-margin").join(format!("{key}.json"));
    let lock = grade_page::lock_for(&file);
    let end = Instant::now() + g.timeout;
    let end = deadline.map_or(end, |d| d.min(end));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut saved = fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let missing = regions
        .iter()
        .filter(|r| saved[r.id.to_string()]["number"] != r.n.to_string())
        .collect::<Vec<_>>();
    if allow && !missing.is_empty() {
        let get = |prompt: &str, url: &str| -> PhotoResult<Value> {
            for attempt in 0..2 {
                let remaining = end.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("U2_RETRY_WINDOW_EXPIRED".into());
                }
                match (g.ask)(
                    &grade_inputs::messages(prompt, url),
                    Some("high"),
                    Some(remaining),
                    1,
                ) {
                    Ok(raw) => return Ok(grading::response_json(&raw)?),
                    Err(e) if attempt == 0 && grade_page::retryable(&e.to_string()) => (),
                    Err(e) => return Err(e),
                }
            }
            Err("U2_RETRY_WINDOW_EXPIRED".into())
        };
        for obs in ordered(&missing, 3, |r| views::read(image, mask, r, &get).ok())
            .into_iter()
            .flatten()
        {
            let k = obs["id"].to_string();
            saved[k] = obs;
        }
        if saved.as_object().is_some_and(|v| !v.is_empty())
            && let Err(e) = grade_page::save(&file, &saved)
        {
            (g.warn)(&format!("浅红笔复读记录暂时无法保存：{e}"));
        }
    }
    saved
}
pub fn review(
    ocr: &mut PageOcr,
    v: &mut Value,
    path: &Path,
    key: &str,
    g: &Grader,
    allow: bool,
    deadline: Option<Instant>,
) -> PhotoResult<bool> {
    review_source(ocr, v, &grade_page::Source::new(path), key, g, allow, deadline)
}

pub(crate) fn review_source(
    ocr: &mut PageOcr,
    v: &mut Value,
    source: &grade_page::Source<'_>,
    key: &str,
    g: &Grader,
    allow: bool,
    deadline: Option<Instant>,
) -> PhotoResult<bool> {
    if v["margin_ink_checked"] == 2 {
        return Ok(false);
    }
    let all = reading_rows(v);
    if all.is_empty() {
        return Ok(false);
    }
    let suspects = all
        .iter()
        .filter(|(_, p)| {
            let r = at(v, *p);
            truthy(&r["ids"])
                && !truthy(&r["paired_mark_verified"])
                && !truthy(&r["correction"])
                && !truthy(&r["frame_region_ids"])
        })
        .map(|(_, p)| *p)
        .collect::<Vec<_>>();
    let mut plain = BTreeMap::new();
    if !truthy(&v["red_marks"]) {
        for &(n, p) in &all {
            let r = at(v, p);
            if matches!(text(&r["mark"]), "错" | "对") && !truthy(&r["ids"]) {
                let c = claims(v, &n.to_string());
                if !c.is_empty() {
                    plain.insert(n.to_string(), c);
                }
            }
        }
    }
    let grid = all.iter().any(|(_, p)| {
        let r = at(v, *p);
        truthy(&r["ids"]) && !truthy(&r["paired_mark_verified"]) && !truthy(&r["frame_region_ids"])
    }) && (all.len() > 1 || all.iter().any(|(_, p)| at(v, *p)["mark"] == "错"));
    if suspects.is_empty() && plain.is_empty() && !grid {
        return Ok(false);
    }
    let image = source.upright(ocr)?;
    let (ink, _) = grade_page::original_ink(ocr, image)?;
    if ink.colour != "红" {
        v["margin_ink_checked"] = 2.into();
        return Ok(true);
    }
    let mut warnings = Vec::new();
    if !plain.is_empty() {
        let found = circled(&ink.mask, &ocr.rows(image, true, false)?, &plain)?;
        for &(n, p) in &all {
            if !found.contains(&n.to_string()) {
                continue;
            }
            let r = row(v, p);
            if matches!(text(&r["mark"]), "对" | "错") && !truthy(&r["ids"]) {
                extend(
                    r,
                    &json!({"mark":"看不清","correction":"","evidence":"彩笔只圈了印刷题号，原记录所说的彩色勾叉无法支持黑笔批改。"}),
                );
                let mut note = text(&v["note"]).to_string();
                for comment in &plain[&n.to_string()] {
                    note = note.replace(comment, &format!("第{n}题题号被圈出，对错待核"));
                }
                v["note"] = note.into();
                warnings.push(format!("第{n}题只核到圈题号，已撤下缺少依据的黑笔判定。"));
            }
        }
    }
    let mut boxes = crate::ink::red_marks(&ink.mask)?;
    boxes.extend(
        serde_json::from_value::<Vec<BoxRect>>(v["bottom_ink_boxes"].clone()).unwrap_or_default(),
    );
    let mut pending = false;
    if v["red_marks"] == boxes.len() {
        let mut candidates = BTreeSet::new();
        for p in &suspects {
            candidates.extend(ids(at(v, *p)));
        }
        let lines = if grid {
            let ls = ocr.rows(image, true, false)?;
            warnings.extend(choices::reconcile(ocr, v, image, &ink.mask, &boxes, &ls)?);
            Some(ls)
        } else {
            None
        };
        if !suspects.is_empty() {
            let numbers = reading_rows(v).into_iter().map(|(n, _)| n).collect();
            let regions = regions(
                ocr,
                image,
                &ink.mask,
                &boxes,
                &candidates,
                &numbers,
                lines.as_deref(),
            )?;
            if !regions.is_empty() {
                let saved = observe(image, &ink.mask, &regions, key, g, allow, deadline);
                pending = regions
                    .iter()
                    .any(|r| saved[r.id.to_string()]["number"] != r.n.to_string());
                if pending {
                    warnings.push("选项旁的浅红字母尚未完成复读，本轮保留原题材料。".into());
                }
                warnings.extend(apply(v, &regions, &saved));
                v["margin_ink_reads"] = saved;
            }
        }
    }
    for w in warnings {
        grade_page::add_warning(v, &w);
    }
    v["margin_ink_checked"] = (if pending { 0 } else { 2 }).into();
    Ok(!pending)
}

#[cfg(test)]
mod tests {
    use super::{apply, beside_number};
    use serde_json::json;
    use std::collections::HashSet;

    fn line(b: [i32; 4], s: &str) -> crate::detector::Row {
        (b, s.into(), 0.95)
    }

    /// Large faint red letters written in the gutter over the printed numbers 28 and 29 of a
    /// reading page. The stem line of 29 is read without its full stop.
    #[test]
    fn fs_vision_014_faint_letters_beside_question_numbers_are_read_as_letters() {
        let lines = [
            line(
                [573, 431, 1050, 480],
                "28. What does the study mainly focus on?",
            ),
            line([622, 517, 835, 545], "A. Two data sets."),
            line([573, 669, 774, 711], "29The people who"),
            line([615, 759, 884, 792], "A. read the news"),
            line([566, 925, 1079, 974], "30, What can be done to help?"),
            line([40, 1000, 500, 1040], "12 people were asked in the survey"),
        ];
        let numbers: HashSet<i32> = [28, 29, 30, 31].into();
        let boxes = [
            [553, 411, 584, 527],
            [547, 602, 628, 797],
            [900, 760, 930, 860],
            [20, 990, 40, 1080],
        ];
        let size = (1080, 1514);
        let first = beside_number(&lines, &numbers, &boxes, 1, boxes[0], size).unwrap();
        let second = beside_number(&lines, &numbers, &boxes, 2, boxes[1], size).unwrap();
        assert_eq!(
            (first.n, first.beside, &first.stem_ids[..]),
            (28, "题号旁", &[1][..])
        );
        assert_eq!((second.n, second.stem_ids.as_slice()), (29, &[2][..]));
        // Ink among the options, or beside a number that is no question of this page, is not.
        assert!(beside_number(&lines, &numbers, &boxes, 3, boxes[2], size).is_none());
        assert!(beside_number(&lines, &numbers, &boxes, 4, boxes[3], size).is_none());

        // A single stroke of the 28 letter was read as "1" and the 29 letter as a tick.
        let mut v = json!({"materials":[{"material":"C","type":"阅读理解","items":[
            {"number":"28","student":"","mark":"未作答","correction":"","ids":[1]},
            {"number":"29","student":"","mark":"对","correction":"","ids":[2]},
            {"number":"30","student":"","mark":"未作答","correction":"","ids":[]}]}]});
        let saved = json!({
            "1":{"number":"28","id":1,"views":["D","D"],"letter":"D"},
            "2":{"number":"29","id":2,"views":["D","D"],"letter":"D"}});
        apply(&mut v, &[first, second], &saved);
        let items = v["materials"][0]["items"].as_array().unwrap();
        for (r, n) in items.iter().zip(["28", "29"]) {
            assert_eq!(
                (r["mark"].as_str(), r["correction"].as_str()),
                (Some("错"), Some("D")),
                "{n}"
            );
            assert!(
                r["evidence"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("第{n}题题号旁"))
            );
        }
        assert_eq!(items[2]["mark"], "未作答");
    }
}
