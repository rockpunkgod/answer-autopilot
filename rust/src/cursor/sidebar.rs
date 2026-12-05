//! Sidebar, initial empty conversation and unread badges. All actions are returned as coordinates.
use super::{
    chat::{Row, frame_crop, region::components},
    controls::{Point, Rect, name_matches, strip_tag, title_matches},
    delivery::{Error, Result},
    fingerprint::{norm_name, read_name},
    pixels::Pixels,
};
use answer_vision::{detector::PageOcr, photos::resize_pixels};
use image::RgbImage;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

pub fn rect(l: i32, t: i32, r: i32, b: i32) -> Rect {
    Rect {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}
fn center([l, t, r, b]: [i32; 4]) -> Point {
    (((l + r) / 2) as f64, ((t + b) / 2) as f64)
}
pub fn ocr_rows(p: &Pixels, b: Rect, ocr: &mut PageOcr) -> Result<Vec<Row>> {
    ocr.rows(&frame_crop(p, b)?, false, false)
        .map_err(|e| Error::Navigation(e.to_string()))
}
struct Entry {
    text: String,
    point: Point,
    x: i32,
    y: i32,
}
fn entries(p: &Pixels, sidebar: Rect, ocr: &mut PageOcr) -> Result<Vec<Entry>> {
    let l = (sidebar.right as f64 * 0.2) as i32;
    Ok(
        ocr_rows(p, rect(l, 70, sidebar.right, sidebar.bottom), ocr)?
            .into_iter()
            .filter_map(|(b, s, v)| {
                if v < 0.4 || !read_name(&s) || norm_name(&s).chars().count() < 2 {
                    return None;
                }
                let c = center(b);
                Some(Entry {
                    text: s,
                    point: (c.0 + l as f64, c.1 + 70.),
                    x: l + b[0],
                    y: 70 + b[1],
                })
            })
            .collect(),
    )
}
static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\s*(外部|内部|\d{1,2}[:：]\d{2}|昨天|前天|星期.|\d{1,2}/\d{1,2}|刚刚|\d+分钟前)\s*$",
    )
    .unwrap()
});
fn key(s: &str) -> String {
    norm_name(&s.replace("...", "").replace('…', ""))
}
/// Visible text with brackets kept: emoji, spaces and the ellipsis dropped, brackets unified.
fn shown(s: &str) -> String {
    s.replace("...", "")
        .replace('…', "")
        .chars()
        .map(|c| match c {
            '[' | '［' => '【',
            ']' | '］' => '】',
            c => c,
        })
        .filter(|c| c.is_alphanumeric() || matches!(c, '【' | '】'))
        .flat_map(char::to_lowercase)
        .collect()
}
/// A row, truncated or not, whose visible text with brackets kept begins another configured
/// group's name but not `name`'s belongs to that other group: the row "27S🏵English答…" is
/// never "27S💡English【答疑2群】" (AA-052). Rows that begin no name stay to the old rules.
fn belongs_elsewhere(row: &str, name: &str, groups: &[String]) -> bool {
    let row = shown(row);
    row.chars().count() >= 4
        && !shown(name).starts_with(&row)
        && groups
            .iter()
            .any(|g| g != name && shown(g).starts_with(&row))
}
/// OCR pieces line by line, left to right. Bucketing by y/10 split a line whose pieces
/// straddled a multiple of ten ("English 【..." at 499, "27S" at 500), so the name was read
/// backwards and 2群's own row never matched (AA-052).
fn reading_order(entries: Vec<Entry>) -> Vec<Entry> {
    let mut entries = entries;
    entries.sort_by_key(|e| e.y);
    let mut lines: Vec<(i32, Vec<Entry>)> = vec![];
    for e in entries {
        match lines.last_mut() {
            Some((top, line)) if e.y - *top <= 6 => line.push(e),
            _ => lines.push((e.y, vec![e])),
        }
    }
    lines
        .into_iter()
        .flat_map(|(_, mut line)| {
            line.sort_by_key(|e| e.x);
            line
        })
        .collect()
}
pub fn list_matches(
    p: &Pixels,
    side: Rect,
    ocr: &mut PageOcr,
    name: &str,
    groups: &[String],
    unambiguous: bool,
    full: bool,
) -> Result<Vec<Point>> {
    let mut entries = entries(p, side, ocr)?;
    entries.retain(|e| !LABEL.is_match(&e.text));
    for e in &mut entries {
        e.text = strip_tag(&e.text).to_owned();
    }
    if unambiguous || full {
        let w = side.right as f64;
        let pos = entries
            .iter()
            .filter(|e| w * 0.25 < (e.x as f64) && (e.x as f64) < w * 0.65)
            .collect::<Vec<_>>();
        let anchor = pos
            .iter()
            .map(|a| {
                let rows = pos
                    .iter()
                    .filter(|e| (e.x - a.x).abs() <= 4)
                    .map(|e| e.y.div_euclid(10))
                    .collect::<BTreeSet<_>>();
                (rows.len(), -a.x)
            })
            .max();
        if let Some((n, negative)) = anchor {
            if n >= 3 {
                entries.retain(|e| e.x >= -negative - 7);
            }
        }
    }
    let mut merged: Vec<(Entry, i32)> = Vec::new();
    for e in reading_order(entries) {
        let right = e.x + 40;
        if let Some((last, edge)) = merged.last_mut() {
            if (e.y - last.y).abs() <= 6 && e.x - *edge < 60 {
                last.text.push_str(&e.text);
                *edge = right;
                continue;
            }
        }
        merged.push((e, right));
    }
    let target = norm_name(name);
    let mut choices = vec![];
    for (e, _) in merged {
        let k = key(&e.text);
        if full && !title_matches(&e.text, name, groups)
            || unambiguous
                && groups
                    .iter()
                    .any(|g| g != name && name_matches(&k, g, true, 2))
        {
            continue;
        }
        if k.chars().count() >= 2
            && (target.starts_with(&k) || name_matches(&k, name, true, 2))
            && !belongs_elsewhere(&e.text, name, groups)
        {
            choices.push((
                !target.starts_with(&k),
                -(k.chars().count() as i32),
                e.point.0 as i32,
                e.point.1 as i32,
            ));
        }
    }
    choices.sort();
    Ok(choices
        .into_iter()
        .map(|(_, _, x, y)| (x as f64, y as f64))
        .collect())
}
pub fn search_point(p: &Pixels, side: Rect, ocr: &mut PageOcr) -> Result<Point> {
    Ok(ocr_rows(p, rect(0, 0, side.right, 120), ocr)?
        .iter()
        .find(|r| r.1.contains("搜索"))
        .map(|r| center(r.0))
        .unwrap_or(((side.right as f64 * 0.55) as i32 as f64, 46.)))
}

/// Use a distinctive numbered suffix if WeCom did not return the full
/// displayed name, which may contain inaccessible icons or brackets.
pub fn numbered_group_query(name: &str, groups: &[String]) -> Option<String> {
    static TAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Han}]+[0-9]+群$").unwrap());
    let normalized = norm_name(name);
    let query = TAIL.find(&normalized)?.as_str();
    (query != normalized
        && groups.iter().filter(|g| norm_name(g).ends_with(query)).count() == 1)
        .then(|| query.to_owned())
}

#[cfg(test)]
mod tests {
    use super::numbered_group_query;

    #[test]
    fn retry_uses_the_unique_group_suffix_from_ticket_318() {
        let target = "27S💡English【答疑2群】";
        let mut actual = ["27S🌟English答疑1群", target, "27S🏵English答疑3群"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(numbered_group_query(target, &actual).as_deref(), Some("答疑2群"));
        actual.push("28E🍊English答疑2群".to_owned());
        assert_eq!(numbered_group_query(target, &actual), None);
    }
}
pub fn empty_chat(p: &Pixels, ocr: &mut PageOcr) -> Result<Option<(Rect, Point)>> {
    let (w, h) = (p.width, p.height);
    if w < 30 || h < 30 {
        return Ok(None);
    }
    let color = |x, y| {
        let i = (y * w + x) * 3;
        let values: &[u8] = &p.rgb[i..i + 3];
        [values[0], values[1], values[2]]
    };
    let bg = color(w * 4 / 5, h / 4);
    if bg.iter().any(|&v| v < 210) {
        return Ok(None);
    }
    let diff = |x, y| {
        color(x, y)
            .iter()
            .zip(bg)
            .map(|(x, b)| x.abs_diff(b))
            .max()
            .unwrap()
    };
    let lines = (h / 10..h / 3)
        .chain(h * 2 / 3..h * 9 / 10)
        .collect::<Vec<_>>();
    let Some(last) = (0..w * 9 / 10).rev().find(|&x| {
        lines.iter().filter(|&&y| diff(x, y) > 2).count() as f64 > 0.02 * lines.len() as f64
    }) else {
        return Ok(None);
    };
    let x = last + 1;
    if (x as f64) <= 0.12 * w as f64 || (x as f64) >= 0.55 * w as f64 {
        return Ok(None);
    }
    let y0 = h / 12;
    let (pw, ph) = (w - 4 - (x + 3), h - 2 * y0);
    let (mut l, mut r, mut t, mut b, mut n) = (pw, 0, ph, 0, 0);
    for y in 0..ph {
        for col in 0..pw {
            let d = diff(x + 3 + col, y + y0);
            if d > 80 {
                return Ok(None);
            }
            if d > 8 {
                l = l.min(col);
                r = r.max(col);
                t = t.min(y);
                b = b.max(y);
                n += 1;
            }
        }
    }
    let (rf, bf, lf, tf, wf, hf) = (r as f64, b as f64, l as f64, t as f64, pw as f64, ph as f64);
    let ratio = n as f64 / (wf * hf);
    if !(0.3 * wf < lf
        && lf < 0.49 * wf
        && 0.49 * wf < rf
        && rf < 0.7 * wf
        && 0.3 * hf < tf
        && tf < 0.5 * hf
        && 0.5 * hf < bf
        && bf < 0.7 * hf
        && 0.001 < ratio
        && ratio < 0.04)
    {
        return Ok(None);
    }
    let labels = ocr_rows(p, rect(0, 0, x as i32, (h / 2).min(420) as i32), ocr)?;
    let messages = labels
        .iter()
        .any(|r| r.1.trim() == "消息" && r.2 >= 0.7 && (r.0[0] as f64) < x as f64 * 0.2);
    let search = labels
        .iter()
        .filter(|(b, s, v)| {
            s.contains("搜索")
                && *v >= 0.7
                && (b[1] as f64) < 75.0f64.min(h as f64 * 0.12)
                && (b[0] as f64) > x as f64 * 0.2
        })
        .collect::<Vec<_>>();
    Ok((messages && search.len() == 1)
        .then(|| (rect(0, 0, x as i32, h as i32), center(search[0].0))))
}
fn badges(p: &Pixels, side: Rect) -> Result<Vec<(i32, i32, Rect)>> {
    let l = 80.max((side.right as f64 * 0.22) as i32);
    let t = 70;
    let image = frame_crop(p, rect(l, t, side.right, p.height as i32))?;
    let red = image
        .pixels()
        .map(|p| {
            u8::from(
                p[0] > 200 && p[1] < 125 && p[2] < 125 && i32::from(p[0]) - i32::from(p[1]) > 90,
            )
        })
        .collect::<Vec<_>>();
    let mut found = vec![];
    for c in components(&red, image.width() as i32, image.height() as i32, 1, None)? {
        if !(10..=28).contains(&c.h) || !(10..=44).contains(&c.w) || (c.w as f64) < c.h as f64 * 0.8
        {
            continue;
        }
        let white = (c.y..c.y + c.h)
            .flat_map(|y| (c.x..c.x + c.w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                image
                    .get_pixel(x as u32, y as u32)
                    .0
                    .iter()
                    .all(|&v| v > 225)
            })
            .count();
        if c.area + (white as f64) < 0.6 * f64::from(c.w * c.h) || c.h >= 14 && white < 4 {
            continue;
        }
        found.push((
            l + c.x + c.w / 2,
            t + c.y + c.h / 2,
            rect(l + c.x, t + c.y, l + c.x + c.w, t + c.y + c.h),
        ));
    }
    Ok(found)
}
pub fn badge_number(p: &Pixels, b: Rect, ocr: &mut PageOcr) -> Result<Option<u32>> {
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{1,3}").unwrap());
    let im = frame_crop(p, b)?;
    let (w, h) = (im.width() as i32, im.height() as i32);
    let mut whites: Vec<_> = im
        .pixels()
        .map(|p| ((f32::from(*p.0.iter().min().unwrap()) - 110.) / 130.).clamp(0., 1.))
        .collect();
    let mask = whites
        .iter()
        .map(|&v| u8::from(v > 0.15))
        .collect::<Vec<_>>();
    let mut labels = vec![0; mask.len()];
    let clear = components(&mask, w, h, 1, Some(&mut labels))?
        .into_iter()
        .filter(|c| c.x == 0 || c.y == 0 || c.x + c.w >= w || c.y + c.h >= h)
        .map(|c| c.id)
        .collect::<BTreeSet<_>>();
    for (v, id) in whites.iter_mut().zip(labels) {
        if clear.contains(&id) {
            *v = 0.;
        }
    }
    if whites.iter().sum::<f32>() < 3. {
        return Ok(None);
    }
    let side = w.max(h) + 16;
    let (cw, ch) = ((side + w) as usize, side as usize);
    let mut canvas = vec![255; cw * ch];
    for y in 0..h {
        for x in 0..w {
            canvas[(y + (side - h) / 2) as usize * cw + (side / 2 + x) as usize] =
                (255. - whites[(y * w + x) as usize] * 255.) as u8;
        }
    }
    let gray = resize_pixels(&canvas, cw, ch, 1, cw * 5, ch * 5);
    let rgb = RgbImage::from_raw(
        (cw * 5) as u32,
        (ch * 5) as u32,
        gray.into_iter().flat_map(|v| [v; 3]).collect(),
    )
    .unwrap();
    let s = ocr
        .rows(&rgb, true, false)
        .map_err(|e| Error::Navigation(e.to_string()))?
        .into_iter()
        .filter(|r| r.2 > 0.5)
        .map(|r| r.1)
        .collect::<String>()
        .replace(['O', 'o'], "0")
        .replace(['l', 'I'], "1");
    if s.contains('+') {
        return Ok(Some(99));
    }
    if let Some(m) = DIGITS.find(&s) {
        return Ok(m.as_str().parse().ok());
    }
    let mask = whites
        .iter()
        .map(|&v| u8::from(v > 0.5))
        .collect::<Vec<_>>();
    let strokes = components(&mask, w, h, 1, None)?
        .into_iter()
        .filter(|c| c.area >= 3.)
        .collect::<Vec<_>>();
    Ok((strokes.len() == 1 && strokes[0].h >= 6 && strokes[0].w * 2 <= strokes[0].h).then_some(1))
}
pub fn badge_counts(
    p: &Pixels,
    side: Rect,
    groups: &[String],
    ocr: &mut PageOcr,
) -> Result<BTreeMap<String, Option<u32>>> {
    static PREVIEW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\[［【](\d{1,4})\s*条[\]］】]").unwrap());
    let mut found = BTreeMap::new();
    let marks = badges(p, side)?;
    if marks.is_empty() {
        return Ok(found);
    }
    let entries = entries(p, side, ocr)?;
    for (bx, by, b) in marks {
        let mut row = entries
            .iter()
            .filter(|e| by - 8 <= e.y && e.y <= by + 30 && e.x > bx - 10)
            .collect::<Vec<_>>();
        row.sort_by_key(|e| (e.y.div_euclid(10), e.x));
        let Some(first) = row.first() else { continue };
        let y = first.y;
        let mut line = row
            .iter()
            .filter(|e| (e.y - y).abs() <= 6 && !LABEL.is_match(&e.text))
            .collect::<Vec<_>>();
        line.sort_by_key(|e| e.x);
        let text = line.iter().map(|e| e.text.as_str()).collect::<String>();
        let k = key(strip_tag(&text));
        if k.chars().count() < 2 {
            continue;
        }
        let hits = groups
            .iter()
            .filter(|g| {
                let target = norm_name(g);
                (target.starts_with(&k) || k.starts_with(&target) || name_matches(&k, g, true, 2))
                    && !belongs_elsewhere(strip_tag(&text), g, groups)
            })
            .collect::<Vec<_>>();
        let mut count = None;
        if hits.len() == 1 {
            count = badge_number(p, b, ocr)?;
            if count.is_none() {
                let mut below = entries
                    .iter()
                    .filter(|e| y + 8 <= e.y && e.y <= y + 45 && e.x > bx - 10)
                    .collect::<Vec<_>>();
                below.sort_by_key(|e| e.x);
                let s = below.iter().map(|e| e.text.as_str()).collect::<String>();
                count = PREVIEW.captures(&s).and_then(|m| m[1].parse().ok());
            }
        }
        for g in hits {
            found.entry(g.to_owned()).or_insert(count);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod row_tests {
    use super::{Entry, belongs_elsewhere, reading_order};

    fn groups() -> Vec<String> {
        [
            "27S🌟English答疑1群",
            "27S💡English【答疑2群】",
            "28E🍊English答疑3群",
            "27S🏵English答疑3群",
            "测试2群",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn fs_read_027_truncated_rows_keep_brackets_and_read_left_to_right() {
        // AA-052, captured 18:37: the sidebar shows "27S🏵English答…" for 1群 and 3群 and
        // "27S💡 English【…" for 2群; OCR returned 2群's pieces at y 499 and 500.
        let g = groups();
        assert!(belongs_elsewhere("27SEnglish答...", &g[1], &g));
        assert!(!belongs_elsewhere("27SEnglish 【...", &g[1], &g));
        assert!(belongs_elsewhere("27SEnglish 【...", &g[0], &g));
        assert!(!belongs_elsewhere("27SEnglish答...", &g[0], &g));
        // Rows too short to tell, and rows that begin no name, keep the old rules.
        assert!(!belongs_elsewhere("27S", &g[1], &g));
        assert!(!belongs_elsewhere("27SEnglishx答疑2群", &g[1], &g));
        let piece = |text: &str, x: i32, y: i32| Entry {
            text: text.into(),
            point: (f64::from(x), f64::from(y)),
            x,
            y,
        };
        let row = reading_order(vec![
            piece("English 【...", 111, 499),
            piece("value 是价值", 83, 526),
            piece("27S", 83, 500),
        ]);
        let text = row.iter().map(|e| e.text.as_str()).collect::<Vec<_>>();
        assert_eq!(text, ["27S", "English 【...", "value 是价值"]);
    }
}
