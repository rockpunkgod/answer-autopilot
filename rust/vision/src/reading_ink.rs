//! Recover printed stems and separate red strokes inside a coloured page border.
use crate::{
    detector::{PageOcr, Row},
    ink::{self, BoxRect},
    photos::PhotoResult,
};
use image::{GrayImage, RgbImage};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    sync::LazyLock,
};

static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[\(\[（]?\s*(\d{1,2})\s*[.．、)]\s*([A-Za-z].*)").unwrap());
static QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:what|how|why|which|who|where|according|when)\b").unwrap()
});
static OPTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-D][.．、]").unwrap());
static CHOICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[A-D][.．、]\s*\S").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]+").unwrap());
static LEADING_OPTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*[A-D][.．]?\s*").unwrap());
static STEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*[(（]?\s*(\d{1,2})?[).．、）\s]*((?:what|which|how|why|where|when|who|according)\b.*)").unwrap()
});

pub(crate) fn numbered_stems(readings: &[Row]) -> Vec<(i32, BoxRect, bool)> {
    let mut rows = Vec::new();
    for (b, s, score) in readings {
        if *score < 0.58 {
            continue;
        }
        let Some(m) = NUMBER.captures(s) else {
            continue;
        };
        let tail = m[2].trim();
        let direct = QUESTION.is_match(tail);
        if direct
            || WORD.find_iter(tail).take(4).count() == 4
                && !OPTION.find_iter(tail).any(|m| {
                    m.start() == 0 || !tail.as_bytes()[m.start() - 1].is_ascii_alphabetic()
                })
        {
            if let Ok(number) = m[1].parse::<i32>() {
                rows.push((number, *b, direct));
            }
        }
    }
    rows
}

pub fn locations(readings: &[Row], width: u32, wanted: &HashSet<i32>) -> BTreeMap<i32, BoxRect> {
    let rows = numbered_stems(readings);
    let mut out = BTreeMap::new();
    for n in wanted {
        let hits: Vec<_> = rows.iter().filter(|r| r.0 == *n && r.2).collect();
        if let [only] = hits.as_slice() {
            out.insert(*n, only.1);
        }
    }
    let mut missing: Vec<_> = wanted
        .iter()
        .filter(|n| !out.contains_key(n))
        .copied()
        .collect();
    missing.sort_unstable();
    for n in missing {
        if n < 10 {
            continue;
        }
        let (Some(before), Some(after)) = (out.get(&(n - 1)), out.get(&(n + 1))) else {
            continue;
        };
        let distance = f64::from(width) * 0.06;
        if f64::from((before[0] - after[0]).abs()) > distance {
            continue;
        }
        let hits: Vec<_> = rows
            .iter()
            .filter(|(k, b, _)| {
                *k == n % 10
                    && before[1] < b[1]
                    && b[1] < after[1]
                    && f64::from((b[0] - before[0]).abs()) < distance
            })
            .collect();
        if let [only] = hits.as_slice() {
            out.insert(n, only.1);
        }
    }
    out
}

pub fn printed_mark_context(readings: &[Row], boxes: &[BoxRect]) -> BTreeMap<usize, String> {
    let mut stems = Vec::new();
    for (b, text, _) in readings {
        let src = LEADING_OPTION
            .find(text)
            .map(|m| &text[m.end()..])
            .filter(|s| s.starts_with(char::is_numeric))
            .unwrap_or(text);
        let Some(m) = STEM.captures(src) else {
            continue;
        };
        if m[2].split_whitespace().count() >= 4 {
            stems.push((
                *b,
                m.get(1).and_then(|n| n.as_str().parse::<i32>().ok()),
                m[2].trim().to_string(),
            ));
        }
    }
    stems.sort_by_key(|v| v.0[1]);
    let mut context = BTreeMap::new();
    for (idx, &[x, y, right, bottom]) in boxes.iter().enumerate() {
        let mut near = Vec::new();
        for (pos, (b, n, words)) in stems.iter().enumerate() {
            let h = b[3] - b[1];
            if !(2 * (b[0] - 3 * h)..=2 * (b[0] + h)).contains(&(x + right))
                || !(2 * b[1] - h..=2 * b[3] + h).contains(&(y + bottom))
            {
                continue;
            }
            let corroborated = n.is_some_and(|n| {
                [-1i32, 1].into_iter().any(|step| {
                    let i = (pos as i32 + step) as usize;
                    stems
                        .get(i)
                        .is_some_and(|v| v.1 == Some(n + step) && (v.0[0] - b[0]).abs() <= 2 * h)
                })
            });
            near.push(if corroborated {
                format!("{}. {words}", n.unwrap())
            } else {
                words.clone()
            });
        }
        if near.len() == 1 {
            context.insert(idx + 1, near.remove(0));
        }
    }
    context
}

pub fn detached_marks(mask: &GrayImage, known: &[BoxRect]) -> PhotoResult<Vec<BoxRect>> {
    let joined = ink::morph(mask, 15, 9, false)?;
    let (labels, stats) = ink::components(&joined)?;
    let (w, h) = (mask.width() as usize, mask.height() as usize);
    let edge_pixels: Vec<_> = (0..w)
        .flat_map(|x| [x, (h - 1) * w + x])
        .chain((0..h).flat_map(|y| [y * w, y * w + w - 1]))
        .collect();
    let edge: HashSet<_> = edge_pixels
        .iter()
        .map(|&i| labels[i])
        .filter(|k| *k != 0)
        .collect();
    if edge.is_empty() {
        return Ok(Vec::new());
    }
    let boundary: Vec<_> = edge.iter().map(|&k| stats[k as usize].bbox).collect();
    let mut counts = vec![0; stats.len()];
    for (i, &p) in mask.as_raw().iter().enumerate() {
        if p != 0 {
            counts[labels[i] as usize] += 1;
        }
    }
    let last = known.iter().map(|b| b[3]).max().unwrap_or_default();
    let mut enclosed = HashSet::new();
    let mut areas = Vec::new();
    for (k, s) in stats.iter().enumerate().skip(1) {
        let [x, y, r, b] = s.bbox;
        if edge.contains(&(k as i32))
            || y < last
            || counts[k] < 30
            || (r - x).max(b - y) < 12
            || known.contains(&s.bbox)
        {
            continue;
        }
        if boundary
            .iter()
            .any(|&[l, t, rr, bb]| l <= x && t <= y && r <= rr && b <= bb)
        {
            enclosed.insert(k);
        }
        if boundary
            .iter()
            .any(|&[l, t, rr, bb]| x < rr && l < r && y < bb && t < b)
        {
            areas.push((k, s.bbox));
        }
    }
    if enclosed.is_empty() {
        return Ok(Vec::new());
    }
    let (groups, _) = ink::components(&ink::morph(&joined, 5, 5, false)?)?;
    let outside: HashSet<_> = edge_pixels
        .iter()
        .filter(|&&i| labels[i] > 0)
        .map(|&i| groups[i])
        .collect();
    let detached: Vec<_> = areas
        .into_iter()
        .filter(|(k, [x, y, r, b])| {
            let sample = (*y..*b)
                .flat_map(|yy| (*x..*r).map(move |xx| yy as usize * w + xx as usize))
                .find(|&i| labels[i] == *k as i32);
            sample.is_some_and(|i| !outside.contains(&groups[i]))
        })
        .collect();
    Ok(if detached.iter().any(|(k, _)| enclosed.contains(k)) {
        detached.into_iter().map(|v| v.1).collect()
    } else {
        Vec::new()
    })
}

pub struct Frame {
    pub top: i32,
    pub bottom: i32,
    pub boxes: Vec<BoxRect>,
}
pub fn framed_rows(
    ocr: &mut PageOcr,
    image: &RgbImage,
    ink: &ink::Ink,
    boxes: &[BoxRect],
) -> PhotoResult<BTreeMap<i32, Frame>> {
    let mut rows = BTreeMap::<i32, Frame>::new();
    if ink.colour != "红" || boxes.is_empty() {
        return Ok(rows);
    }
    let marks = detached_marks(&ink.mask, boxes)?;
    if marks.is_empty() {
        return Ok(rows);
    }
    let readings = ocr.rows(image, true, false)?;
    let mut stems: Vec<_> = locations(&readings, image.width(), &(1..100).collect())
        .into_iter()
        .collect();
    stems.sort_by_key(|s| s.1[1]);
    if stems.len() < 2
        || boxes.iter().any(|b| b[3] > stems[0].1[1])
        || stems.iter().map(|s| s.1[0]).max() >= stems.iter().map(|s| s.1[2]).min()
    {
        return Ok(rows);
    }
    let last = readings
        .iter()
        .filter(|(_, text, _)| CHOICE.is_match(text))
        .map(|(b, _, _)| b[3])
        .max()
        .unwrap_or_default();
    for mark in marks {
        let [x, y, r, b] = mark;
        for (i, &(n, [left, top, _, end])) in stems.iter().enumerate() {
            let below = stems.get(i + 1).map(|s| s.1[1]).unwrap_or(last);
            if 2 * top <= y + b && y + b < 2 * below && x + r > 2 * (left + end - top) {
                let row = rows.entry(n).or_insert_with(|| Frame {
                    top,
                    bottom: below,
                    boxes: Vec::new(),
                });
                row.top = row.top.min(y);
                row.bottom = row.bottom.max(b);
                row.boxes.push(mark);
                break;
            }
        }
    }
    Ok(rows)
}

pub fn unread_reading(record: &Value) -> bool {
    use crate::checked_papers::{rows, text, truthy};
    if truthy(&record["frame_read_pending"]) {
        return true;
    }
    truthy(&record["red_marks"])
        && !truthy(&record["reading_frame_checked"])
        && rows(&record["materials"])
            .iter()
            .filter(|m| matches!(text(&m["type"]), "阅读理解" | "其他"))
            .flat_map(|m| rows(&m["items"]))
            .any(|r| !truthy(&r["ids"]) && !truthy(&r["correction"]))
}
