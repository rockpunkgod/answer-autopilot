//! Reconcile a photographed reading correction with its own printed stem and option.
use crate::{
    checked_papers::{extend, number, remove, rows, text, truthy},
    detector::{PageOcr, Row},
    ink::BoxRect,
    photos::PhotoResult,
    reading_ink::locations,
};
use image::{GrayImage, RgbImage};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::LazyLock,
};
mod correction_marks;
mod grammar_rows;
mod pixels;
pub mod review;
mod row_marks;
pub(crate) use pixels::percentile;
pub(crate) use row_marks::cloze::review_source as cloze_margin;
pub use pixels::{Shape, shape};
pub(crate) const CHECK_VERSION: u32 = 11;
static OPTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-D][.．、]\s*\S").unwrap());
static OPTION_LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-D][.．、]").unwrap());
static SCORE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[+＋]\s*\d+(?:[.．]\d*)?\s*$").unwrap());
/// An option row's leading letter. A pen loop around it can hide the full stop, so the letter
/// may also run straight into the option's capitalised first word ("BValuable").
static ROW_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[(（\[【]\s*)?([A-D])(?:[.．、,，]|\s*[A-Z])").unwrap());
static STEM_ROW: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[(（]?\s*\d{1,2}\s*[.．、)）]\s*[A-Za-z]").unwrap());
static QUESTION_START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:what|which|how|why|where|when|who|according)\b").unwrap());
type Pos = (usize, usize);
fn at(v: &Value, (m, i): Pos) -> &Value {
    &v["materials"][m]["items"][i]
}
fn at_mut(v: &mut Value, (m, i): Pos) -> &mut Value {
    &mut v["materials"][m]["items"][i]
}
pub(crate) fn reading_rows(v: &Value) -> Vec<(i32, Pos)> {
    let mut out = Vec::new();
    for (m, g) in rows(&v["materials"])
        .iter()
        .enumerate()
        .filter(|(_, v)| matches!(text(&v["type"]), "阅读理解" | "其他"))
    {
        for (i, r) in rows(&g["items"]).iter().enumerate() {
            if let Ok(n) = number(r).parse::<u16>() {
                out.push((i32::from(n), (m, i)));
            }
        }
    }
    out
}
fn geometry_rows(v: &Value) -> Vec<(i32, Pos)> {
    let all = reading_rows(v);
    // A clipped second passage can repeat the numbering with no readings of its own.
    // Keep the old unassigned-loop check for a standalone passage.
    let mut skipped = HashSet::new();
    for &(n, (m, _)) in &all {
        if all.iter().any(|&(k, (other, _))| k == n && other != m)
            && rows(&v["materials"][m]["items"]).iter().all(|r| {
                !truthy(&r["ids"])
                    && matches!(text(&r["correction"]).trim(), "" | "?" | "？")
                    && matches!(text(&r["student"]).trim(), "" | "?" | "？")
            })
        {
            skipped.insert(m);
        }
    }
    all.into_iter().filter(|(_, (m, _))| !skipped.contains(m)).collect()
}
fn unique_rows(all: &[(i32, Pos)]) -> BTreeMap<i32, Pos> {
    all.iter().copied()
        .filter(|(n, _)| all.iter().filter(|(k, _)| k == n).count() == 1)
        .collect()
}
fn upgrading_circles(v: &Value) -> bool {
    matches!(v["mark_geometry_checked"].as_u64(), Some(4..=7))
}
fn ids(row: &Value) -> Vec<usize> {
    rows(&row["ids"])
        .iter()
        .filter_map(|v| v.as_u64().and_then(|i| i.try_into().ok()))
        .collect()
}
fn letter(v: &Value) -> bool {
    matches!(text(v), "A" | "B" | "C" | "D")
}
fn annotated(r: &Value) -> bool {
    truthy(&r["ids"])
        && matches!(text(&r["mark"]), "对" | "错")
        && !truthy(&r["paired_mark_verified"])
        && !letter(&r["correction"])
}
fn stem_letters(v: &Value, all: &[(i32, Pos)]) -> Vec<(i32, Pos)> {
    all.iter()
        .copied()
        .filter(|&(n, p)| {
            let r = at(v, p);
            r["mark"] == "错"
                && !truthy(&r["paired_mark_verified"])
                && rows(&r["ids"]).len() == 1
                && letter(&r["correction"])
                && all
                    .iter()
                    .any(|&(k, other)| p.0 == other.0 && (n - k).abs() == 1)
        })
        .collect()
}
fn independent_ticks(v: &Value) -> BTreeMap<(String, usize), String> {
    let looks = rows(&v["looks"]);
    if looks.len() != 4 {
        return BTreeMap::new();
    }
    let mut choices: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut seen: BTreeMap<usize, BTreeSet<(String, String)>> = BTreeMap::new();
    for (i, look) in looks.iter().enumerate() {
        for row in rows(&look["materials"])
            .iter()
            .flat_map(|g| rows(&g["items"]))
        {
            let n = number(row);
            if i < 2 {
                choices
                    .entry(n)
                    .or_default()
                    .insert(text(&row["student"]).into());
            } else {
                for id in ids(row) {
                    seen.entry(id)
                        .or_default()
                        .insert((n.clone(), text(&row["red"]).into()));
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    for (id, views) in seen {
        if views.len() != 1 {
            continue;
        }
        let (n, symbol) = views.into_iter().next().unwrap();
        let Some(c) = choices.get(&n).filter(|c| c.len() == 1) else {
            continue;
        };
        let l = c.first().unwrap();
        if symbol == "勾" && matches!(l.as_str(), "A" | "B" | "C" | "D") {
            out.insert((n, id), l.clone());
        }
    }
    out
}
pub fn needs_saved_check(v: &Value) -> bool {
    // Pre-v4 readings can have unassigned loops; v4 could mistake an assigned loop for
    // the student's own choice; v5 skipped repeated numbers on facing pages.
    v["mark_geometry_checked"] != CHECK_VERSION
        && truthy(&v["red_marks"])
        && (row_marks::eligible(v) || grammar_rows::eligible(v))
}
fn annotations(
    boxes: &[BoxRect],
    shapes: &[Shape],
    readings: &[Row],
    anchors: &BTreeMap<i32, BoxRect>,
) -> (BTreeSet<usize>, BTreeSet<usize>) {
    let mut scores = BTreeSet::new();
    let mut words = BTreeSet::new();
    let mut prose = false;
    let top = anchors.values().map(|b| b[1]).min().unwrap_or(0);
    for (&[x, y, r, b], t, _) in readings.iter().map(|(b, t, s)| (b, t, s)) {
        let score = SCORE.is_match(t);
        let option = OPTION_LABEL.is_match(t.trim_start());
        for (i, &[ax, ay, ar, ab]) in boxes.iter().enumerate() {
            if score && x <= ax && y <= ay && ar <= r && ab <= b {
                scores.insert(i + 1);
            }
            if shapes[i] != Shape::Patch
                || 2 * x > ax + ar
                || ax + ar >= 2 * r
                || 2 * y > ay + ab
                || ay + ab >= 2 * b
            {
                continue;
            }
            if option && ax > x && ax + ar > 2 * (x + b - y) {
                words.insert(i + 1);
            } else if b < top && t.split_whitespace().count() >= 4 {
                prose = true;
            }
        }
    }
    if !prose {
        words.clear();
    }
    (scores, words)
}
fn move_letters(
    v: &mut Value,
    letters: &[(i32, Pos)],
    unique: &BTreeMap<i32, Pos>,
    anchors: &BTreeMap<i32, BoxRect>,
    readings: &[Row],
    mask: &GrayImage,
    boxes: &[BoxRect],
) -> Vec<String> {
    let options = readings
        .iter()
        .filter(|(_, t, _)| OPTION.is_match(t.trim_start()))
        .map(|(b, _, _)| b)
        .collect::<Vec<_>>();
    let mut warnings = Vec::new();
    for &(n, p) in letters {
        let Some(loc) = anchors.get(&n).filter(|_| unique.get(&n) == Some(&p)) else {
            continue;
        };
        let source = at(v, p);
        let ids = ids(source);
        let [id] = ids.as_slice() else { continue };
        let Some(b) = id.checked_sub(1).and_then(|i| boxes.get(i)) else {
            continue;
        };
        if rows(&v["materials"]).iter().enumerate().any(|(g, m)| {
            rows(&m["items"])
                .iter()
                .enumerate()
                .any(|(i, r)| (g, i) != p && rows(&r["ids"]).contains(&json!(id)))
        }) {
            continue;
        }
        let Some([l, t, r, b]) = pixels::extent(mask, *b) else {
            continue;
        };
        let (cx, cy) = (l + r, t + b);
        let owners = anchors
            .iter()
            .filter(|(_, a)| a[0] <= l && a[1] <= t && r <= a[2] && b <= a[3])
            .collect::<Vec<_>>();
        let [(&owner, dest)] = owners[..] else {
            continue;
        };
        if (n - owner).abs() != 1
            || options
                .iter()
                .any(|a| 2 * a[0] <= cx && cx <= 2 * a[2] && 2 * a[1] <= cy && cy <= 2 * a[3])
        {
            continue;
        }
        let Some(&target) = unique.get(&owner).filter(|q| q.0 == p.0) else {
            continue;
        };
        let tr = at(v, target);
        if truthy(&tr["ids"])
            || truthy(&tr["correction"])
            || truthy(&tr["paired_mark_verified"])
            || !matches!(text(&tr["mark"]), "未批改" | "未作答" | "看不清")
            || loc[0].max(dest[0]) >= loc[2].min(dest[2])
            || 2 * loc[1] <= cy && cy <= 2 * loc[3]
        {
            continue;
        }
        let l = text(&source["correction"]).to_string();
        extend(
            at_mut(v, p),
            &json!({"mark":"看不清","correction":"","ids":[],"paired_mark_verified":false,"evidence":format!("原判所用红笔在第{owner}题题干内，这一题的对错待核。")}),
        );
        let to = at_mut(v, target);
        if text(&to["student"]).is_empty() || to["student"] == l {
            extend(to, &json!({"student":"?","original_uncertain":true}));
        }
        extend(
            to,
            &json!({"mark":"错","correction":l,"ids":[id],"paired_mark_verified":false,"evidence":format!("印刷第{owner}题题干行内另写红笔 {l}。")}),
        );
        remove(to, "correction_unclear");
        warnings.push(format!(
            "原图的红笔 {l} 在第{owner}题题干内，已从第{n}题移回第{owner}题。"
        ));
    }
    warnings
}
type CircledOptions = BTreeMap<i32, BTreeMap<char, Vec<(usize, BoxRect)>>>;

fn page_circles(
    v: &Value,
    all: &[(i32, Pos)],
    readings: &[Row],
    rings: &[(usize, BoxRect)],
    boxes: &[BoxRect],
    anchors: &BTreeMap<i32, BoxRect>,
) -> Vec<(CircledOptions, BTreeMap<i32, Pos>)> {
    let mut printed: BTreeMap<i32, Vec<BoxRect>> = BTreeMap::new();
    for (n, stem, _) in crate::reading_ink::numbered_stems(readings) {
        if all.iter().any(|(k, _)| *k == n) {
            printed.entry(n).or_default().push(stem);
        }
    }
    // Repeated numbers must give the same left/right ordering. A difference of two
    // line heights distinguishes page columns from indentation within a passage.
    let (mut left_edge, mut split) = (0, i32::MAX);
    for hits in printed.values() {
        let &[a, b] = hits.as_slice() else { continue };
        let (a, b) = if a[0] <= b[0] { (a, b) } else { (b, a) };
        let h = (a[3] - a[1]).max(b[3] - b[1]);
        if a[2] <= b[0] && b[0] - a[0] > 2 * h {
            left_edge = left_edge.max(a[0] + h);
            split = split.min(b[0] - h / 2);
        }
    }
    if split == i32::MAX || left_edge >= split {
        return vec![(circled_options(rings, boxes, readings, anchors, None), unique_rows(all))];
    }

    let mut groups = Vec::new();
    for bounds @ (l, r) in [(0, split), (split, i32::MAX)] {
        // Prefer the item's ink IDs. An unassigned item can inherit a column only
        // when its material's ink all lies there or its printed number is unambiguous.
        let mut local = Vec::new();
        let here = |id: &usize| {
            if let Some((_, ring)) = rings.iter().find(|(k, _)| k == id) {
                // A loop can protrude into the gutter. Its held label must still
                // pass the independent same-column check in circled_options.
                return (l..r).contains(&(ring[0] + (ring[2] - ring[0]) / 2));
            }
            id.checked_sub(1).and_then(|i| boxes.get(i))
                .is_some_and(|b| l <= b[0] && b[2] <= r)
        };
        for (m, material) in rows(&v["materials"]).iter().enumerate() {
            let material_ids: Vec<_> = rows(&material["items"]).iter().flat_map(ids).collect();
            for &(n, p) in all.iter().filter(|(_, (owner, _))| *owner == m) {
                let own = ids(at(v, p));
                let evidence = if own.is_empty() { &material_ids } else { &own };
                let in_column = if evidence.is_empty() {
                    printed.get(&n).is_some_and(|hits| {
                        matches!(hits.as_slice(), [stem] if (l..r).contains(&stem[0]))
                    })
                } else {
                    evidence.iter().all(here)
                };
                if in_column {
                    local.push((n, p));
                }
            }
        }
        let owners = unique_rows(&local);
        let mut stems = BTreeMap::new();
        for n in owners.keys() {
            if let Some(hits) = printed.get(n).filter(|hits| hits.len() > 1) {
                let mut same = hits.iter().filter(|b| (l..r).contains(&b[0]));
                if let (Some(&stem), None) = (same.next(), same.next()) {
                    stems.insert(*n, stem);
                }
            } else if let Some(&stem) = anchors.get(n).filter(|b| (l..r).contains(&b[0])) {
                stems.insert(*n, stem);
            }
        }
        groups.push((circled_options(rings, boxes, readings, &stems, Some(bounds)), owners));
    }
    groups
}

/// Printed option letters with a red loop drawn around them, by question. The loop must hold the
/// leading letter of exactly one option row and be centred on that row; the row must sit below
/// the question's stem with no other printed stem in between in the same column. A question is
/// left out when any other red mark lies between its stem and the next stem in its column: a
/// loop next to a cross or a written letter may only ring the student's own wrong choice.
fn circled_options(
    rings: &[(usize, BoxRect)],
    boxes: &[BoxRect],
    readings: &[Row],
    anchors: &BTreeMap<i32, BoxRect>,
    bounds: Option<(i32, i32)>,
) -> CircledOptions {
    let hidden = readings
        .iter()
        .filter(|(b, t, _)| {
            // The question word itself must start the row (no option prefix).
            // A missing number may end a question, but never owns a red mark.
            if !QUESTION_START.is_match(t.trim_start())
                || bounds.is_some_and(|(l, r)| !(l..r).contains(&b[0]))
            {
                return false;
            }
            let aligned = || anchors.values().filter(|a| {
                (a[0] - b[0]).abs() <= b[3] - b[1]
                    && bounds.is_none_or(|(l, r)| (l..r).contains(&a[0]))
            });
            aligned().any(|a| a[1] < b[1]) && aligned().any(|a| b[1] < a[1])
        })
        .map(|(b, _, _)| *b)
        .collect::<Vec<_>>();
    let stems = readings.iter().filter(|(_, t, _)| STEM_ROW.is_match(t))
        .map(|(b, _, _)| *b).chain(hidden.iter().copied()).collect::<Vec<_>>();
    // A short unnumbered stem can end before the right-hand option label.
    let aligned_boundary = |s: &BoxRect, owner: &BoxRect| {
        bounds.is_none() && hidden.contains(s) && (s[0] - owner[0]).abs() <= s[3] - s[1]
    };
    let labels = readings
        .iter()
        .filter(|(b, _, score)| *score >= 0.6 && !hidden.contains(b))
        .filter_map(|(b, t, _)| {
            let label = ROW_LABEL.captures(t.trim_start())?.get(1)?;
            Some((label.as_str().chars().next()?, *b))
        })
        .collect::<Vec<_>>();
    // A margin mark in the unprinted gutter could belong to either page. Only
    // exclude other-page ink beyond a known printed column edge.
    let ink_bounds = bounds.map(|(l, r)| {
        let left = readings.iter().map(|(b, _, _)| b[2]).filter(|&x| x <= l).max().unwrap_or(0);
        let right = readings.iter().map(|(b, _, _)| b[0]).filter(|&x| x >= r).min().unwrap_or(i32::MAX);
        (left, right)
    });
    let mut out = CircledOptions::new();
    for &(id, [l, t, r, b]) in rings {
        let middle = (t + b) / 2;
        let held = labels
            .iter()
            .filter(|(_, row)| {
                let h = row[3] - row[1];
                let (x, y) = (row[0] + 3 * h / 10, (row[1] + row[3]) / 2);
                l <= x && x <= r && t <= y && y <= b && 20 * (middle - y).abs() <= 7 * h
            })
            .collect::<Vec<_>>();
        let [&(letter, row)] = held[..] else {
            continue;
        };
        if bounds.is_some_and(|(l, r)| !(l..r).contains(&row[0])) {
            continue;
        }
        let column = |a: &BoxRect| match bounds {
            Some((l, r)) => (l..r).contains(&a[0]),
            None => a[0] < row[2] && row[0] < a[2],
        };
        let Some((&n, stem)) = anchors
            .iter()
            .filter(|(_, a)| column(a) && a[1] < row[1]
                && (bounds.is_none() || a[0] <= row[0] + 3 * (row[3] - row[1]) / 10))
            .max_by_key(|(_, a)| a[1])
        else {
            continue;
        };
        if stems.iter().any(|s| (column(s) || aligned_boundary(s, stem)) && s[1] < row[1]
            && (stem[1] < s[1] || bounds.is_some() && s[1] == stem[1] && s != stem))
        {
            continue;
        }
        out.entry(n)
            .or_default()
            .entry(letter)
            .or_default()
            .push((id, row));
    }
    out.retain(|n, letters| {
        let stem = anchors[n];
        let below = stems
            .iter()
            .filter(|s| s[1] > stem[1] && match bounds {
                Some((l, r)) => (l..r).contains(&s[0]),
                None => s[0] < stem[2] && stem[0] < s[2] || aligned_boundary(s, &stem),
            })
            .map(|s| s[1])
            .min()
            .unwrap_or(i32::MAX);
        let own = letters.values().flatten()
            .map(|&(id, _)| id)
            .collect::<HashSet<_>>();
        !boxes.iter().enumerate().any(|(i, b)| {
            let middle = (b[1] + b[3]) / 2;
            !own.contains(&(i + 1)) && stem[1] <= middle && middle < below
                && ink_bounds.is_none_or(|(l, r)| b[0] < r && l < b[2])
        })
    });
    out
}
/// Look immediately around the OCR row's leading letter. Printed strokes belong inside the
/// row. A separate stroke in its margin, or a loop enclosing the printed glyph even inside
/// the OCR box, is independent evidence for the selection. Ignore isolated paper speckles.
fn has_choice_ink(image: &RgbImage, red: &GrayImage, row: BoxRect, readings: &[Row]) -> PhotoResult<bool> {
    let [x, y, r, b] = row;
    let h = b - y;
    let left = (x - h / 2).max(0);
    let top = (y - h / 3).max(0);
    let right = r.min(x + h).min(image.width() as i32);
    let bottom = (b + h / 3).min(image.height() as i32);
    if right <= left || bottom <= top {
        return Ok(true);
    }
    let gray = GrayImage::from_fn((right - left) as u32, (bottom - top) as u32, |i, j| {
        let pixel = image.get_pixel(left as u32 + i, top as u32 + j);
        image::Luma([crate::ink::grayscale(pixel)])
    });
    let mut levels = gray.as_raw().clone();
    let mid = levels.len() / 2;
    let paper = *levels.select_nth_unstable(mid).1;
    let ink = GrayImage::from_fn(gray.width(), gray.height(), |i, j| {
        let contrast = paper.saturating_sub(gray.get_pixel(i, j)[0]);
        let is_red = red.get_pixel(left as u32 + i, top as u32 + j)[0] != 0;
        image::Luma([u8::from(!is_red && contrast >= 30)])
    });
    let (_, parts) = crate::ink::components(&ink)?;
    let strokes = &parts[1..];
    let tolerance = (h / 16).max(1);
    Ok(strokes.iter().any(|stroke| {
        let [l, t, end, base] = stroke.bbox;
        if stroke.area < (h / 5).max(4) as usize || (end - l).max(base - t) < h / 5 {
            return false;
        }
        // Component boxes are half-open. A clipped stroke or ink belonging to a
        // neighbouring OCR row cannot establish a local selection of this label.
        if l == 0 || t == 0 || end == right - left || base == bottom - top {
            return false;
        }
        if readings.iter().any(|(other, _, _)| {
            *other != row && l + left < other[2] && other[0] < end + left
                && t + top < other[3] && other[1] < base + top
        }) {
            return false;
        }
        let in_margin = l + left < x - tolerance && t + top < b && base + top > y
            || t + top < y - tolerance && base + top >= y
            || base + top > b + tolerance && t + top <= b;
        let underlined = (b - tolerance..=b + tolerance).contains(&(t + top))
            && end - l >= h / 3
            && end - l > 3 * (base - t)
            && l + left < x + h / 2;
        in_margin || underlined || strokes.iter().any(|glyph| {
            let [a, c, d, e] = glyph.bbox;
            l < a && d < end && t < c && e < base && e - c >= h / 4
                && a + left < x + h / 2 && y <= c + top && e + top <= b
        })
    }))
}
/// A red loop around one printed option, as the only red mark of its question, marks the answer
/// the teacher expected, so a different choice by the student is wrong. Questions whose reading
/// already tied other red marks to them are left as they are. Returns the questions settled.
fn mark_circled(
    v: &mut Value,
    circled: &CircledOptions,
    unique: &BTreeMap<i32, Pos>,
    image: &RgbImage,
    red: &GrayImage,
    readings: &[Row],
    warnings: &mut Vec<String>,
) -> PhotoResult<HashSet<Pos>> {
    let mut settled = HashSet::new();
    let upgrading_circles = upgrading_circles(v);
    for (n, letters) in circled {
        let Some(&p) = unique.get(n) else { continue };
        let [(&option, loops)] = letters.iter().collect::<Vec<_>>()[..] else {
            continue;
        };
        let is_loop = |id: &usize| loops.iter().any(|(k, _)| k == id);
        // One red box must not support verdicts for two different questions, including
        // across material types. Leave an already disputed assignment to other checks.
        if rows(&v["materials"]).iter().enumerate().any(|(m, g)| {
            rows(&g["items"]).iter().enumerate().any(|(i, r)| {
                (m, i) != p && ids(r).iter().any(&is_loop)
            })
        }) {
            continue;
        }
        let chosen = option.to_string();
        let item = at_mut(v, p);
        let student = text(&item["student"]).to_owned();
        if letter(&item["correction"]) || upgrading_circles && student != chosen {
            continue;
        }
        let mut used = ids(item);
        if !used.iter().all(is_loop) {
            continue;
        }
        if student == chosen {
            let &[(id, row)] = loops.as_slice() else {
                continue;
            };
            let assigned = rows(&item["ids"]);
            if assigned.is_empty()
                || !assigned.iter().all(|v| v.as_u64() == Some(id as u64))
                || truthy(&item["margin_original_verified"])
                || has_choice_ink(image, red, row, readings)?
            {
                continue;
            }
        }
        used.extend(loops.iter().map(|(id, _)| id));
        used.sort_unstable();
        used.dedup();
        let who = if student == chosen || matches!(student.as_str(), "" | "?") {
            extend(item, &json!({"student":"?","original_uncertain":true}));
            "学生原选没读清".to_owned()
        } else {
            format!("学生选 {student}")
        };
        extend(
            item,
            &json!({"mark":"错","correction":chosen,"ids":used,"paired_mark_verified":true,"evidence":format!("红笔圈出本题印刷 {chosen} 选项，{who}。")}),
        );
        remove(item, "correction_unclear");
        warnings.push(format!(
            "第{n}题的红圈圈在印刷 {chosen} 选项上，按订正为 {chosen} 处理。"
        ));
        settled.insert(p);
    }
    Ok(settled)
}
fn check_page_circles(
    v: &mut Value,
    readings: &[Row],
    image: &RgbImage,
    mask: &GrayImage,
    boxes: &[BoxRect],
    rings: &[(usize, BoxRect)],
    warnings: &mut Vec<String>,
) -> PhotoResult<HashSet<Pos>> {
    let mut settled = HashSet::new();
    if !rings.is_empty() {
        let all = geometry_rows(v);
        let numbers = all.iter().map(|(n, _)| *n).collect();
        let anchors = locations(readings, image.width(), &numbers);
        for (circled, owners) in page_circles(v, &all, readings, rings, boxes, &anchors) {
            settled.extend(mark_circled(v, &circled, &owners, image, mask, readings, warnings)?);
        }
    }
    Ok(settled)
}
pub fn verify(
    ocr: &mut PageOcr,
    v: &mut Value,
    image: &RgbImage,
    mask: &GrayImage,
    colour: &str,
    boxes: &[BoxRect],
) -> PhotoResult<()> {
    if boxes.is_empty() || colour != "红" || v["red_marks"] != boxes.len() {
        return Ok(());
    }
    let grammar = if grammar_rows::eligible(v) {
        grammar_rows::verify(ocr, v, image, boxes)
    } else { Ok(()) };
    if !row_marks::eligible(v) {
        // No listed choice question to check; a failed reading here must not
        // undo the grammar check above.
        if let Ok(readings) = ocr.rows(image, true, false) {
            let shapes: Vec<_> = boxes.iter().map(|&b| shape(mask, b)).collect();
            row_marks::omitted::apply(v, &readings, boxes, &shapes);
        }
        return grammar;
    }
    let readings = ocr.rows(image, true, false)?;
    if v["mark_geometry_checked"].as_u64() == Some(9) {
        let shapes: Vec<_> = boxes.iter().map(|&b| shape(mask, b)).collect();
        row_marks::spans::apply(v, &readings, boxes, &shapes, mask);
        row_marks::omitted::apply(v, &readings, boxes, &shapes);
        correction_marks::apply(v, image, mask, boxes, &readings);
        return grammar;
    }
    let shapes: Vec<_> = boxes.iter().map(|&b| shape(mask, b)).collect();
    if v["mark_geometry_checked"].as_u64() == Some(10) {
        row_marks::spans::apply(v, &readings, boxes, &shapes, mask);
        row_marks::omitted::apply(v, &readings, boxes, &shapes);
        return grammar;
    }
    let assignments = row_marks::assignments(v, &readings, boxes, &shapes);
    if v["mark_geometry_checked"].as_u64().unwrap_or(0) < 8 {
        verify_reading(ocr, v, image, mask, boxes, &readings, &shapes)?;
    }
    row_marks::apply(v, assignments);
    row_marks::spans::apply(v, &readings, boxes, &shapes, mask);
    row_marks::omitted::apply(v, &readings, boxes, &shapes);
    correction_marks::apply(v, image, mask, boxes, &readings);
    grammar
}

fn verify_reading(
    ocr: &mut PageOcr,
    v: &mut Value,
    image: &RgbImage,
    mask: &GrayImage,
    boxes: &[BoxRect],
    readings: &[Row],
    shapes: &[Shape],
) -> PhotoResult<()> {
    let all = geometry_rows(v);
    if all.is_empty() {
        return Ok(());
    }
    let rings = boxes
        .iter()
        .enumerate()
        .filter_map(|(i, b)| pixels::ring(mask, *b).map(|e| (i + 1, e)))
        .collect::<Vec<_>>();
    if upgrading_circles(v) {
        if !rings.is_empty() {
            let mut warnings = Vec::new();
            check_page_circles(v, readings, image, mask, boxes, &rings, &mut warnings)?;
            for warning in warnings {
                crate::grade_page::add_warning(v, &warning);
            }
        }
        return Ok(());
    }
    if rings.is_empty() && !all.iter().any(|(_, p)| truthy(&at(v, *p)["ids"])) {
        return Ok(());
    }
    let unique = unique_rows(&all);
    let letters = stem_letters(v, &all);
    let independent = independent_ticks(v);
    let notes = all
        .iter()
        .filter(|(_, p)| annotated(at(v, *p)))
        .map(|(_, p)| *p)
        .collect::<HashSet<_>>();
    if letters.is_empty()
        && independent.is_empty()
        && notes.is_empty()
        && rings.is_empty()
        && !shapes
            .iter()
            .any(|s| matches!(s, Shape::Tick(_, _) | Shape::Patch))
        && !unique
            .values()
            .any(|p| rows(&at(v, *p)["ids"]).len() >= 2 && !truthy(&at(v, *p)["correction"]))
    {
        return Ok(());
    }
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let anchors = locations(readings, image.width(), &unique.keys().copied().collect());
    let mut warnings = move_letters(v, &letters, &unique, &anchors, readings, mask, boxes);
    let settled = check_page_circles(v, readings, image, mask, boxes, &rings, &mut warnings)?;
    let mut ticks: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    for (&n, loc) in &anchors {
        let center = f64::from(loc[1] + loc[3]) / 2.;
        let x = f64::from(loc[0]);
        let below = anchors
            .iter()
            .filter(|(k, b)| {
                **k > n && f64::from(b[1]) > center && f64::from((b[0] - loc[0]).abs()) <= 0.07 * w
            })
            .map(|(_, b)| f64::from(b[1]))
            .reduce(f64::min)
            .unwrap_or(center + 0.15 * h);
        for (i, s) in shapes.iter().enumerate() {
            if let Shape::Tick(bx, by) = *s {
                if x - 0.13 * w <= bx
                    && bx <= x + 0.035 * w
                    && center - 0.015 * h <= by
                    && by < below.min(center + 0.095 * h)
                {
                    ticks.entry(n).or_default().push(i + 1);
                }
            }
        }
    }
    let (scores, highlights) = if notes.is_empty() {
        Default::default()
    } else {
        annotations(boxes, shapes, readings, &anchors)
    };
    for &(n, p) in &all {
        if unique.get(&n) != Some(&p) || settled.contains(&p) {
            continue;
        }
        let source = at(v, p).clone();
        let id = ids(&source);
        let mark = text(&source["mark"]);
        let student = text(&source["student"]);
        let gets = |k: &usize| {
            k.checked_sub(1)
                .and_then(|i| shapes.get(i))
                .copied()
                .unwrap_or(Shape::Other)
        };
        let shared: BTreeSet<_> = all
            .iter()
            .filter(|(_, other)| *other != p)
            .flat_map(|(_, other)| ids(at(v, *other)))
            .collect();
        let item = at_mut(v, p);
        let loc = anchors.get(&n);
        if notes.contains(&p) && !id.is_empty() {
            let score = id.iter().all(|k| scores.contains(k));
            if score
                || id.iter().all(|k| highlights.contains(k))
                    && matches!(student, "" | "?")
                    && !truthy(&item["correction"])
            {
                let d = if score {
                    "加分数字"
                } else {
                    "印刷单词上的荧光标记"
                };
                extend(
                    item,
                    &json!({"mark":"看不清","correction":"","ids":[],"evidence":format!("原判所用色块是{d}，本题对错待核。")}),
                );
                warnings.push(format!("第{n}题的{d}曾被当成批改，已撤销这项判定。"));
                continue;
            }
        }
        if let Some(&a) = loc {
            let below = anchors
                .values()
                .filter(|b| b[1] > a[3] && f64::from((b[0] - a[0]).abs()) < w * 0.07)
                .map(|b| b[1])
                .min()
                .unwrap_or(h as i32);
            if mark == "对"
                && !truthy(&source["paired_mark_verified"])
                && letter(&source["student"])
                && id.len() == 1
                && independent
                    .get(&(n.to_string(), id[0]))
                    .is_some_and(|l| l == student)
            {
                if let Some(chosen) = pixels::option_at(readings, mask, boxes, &id, a, below, true)
                    .filter(|l| l != student)
                    && pixels::option_at(readings, mask, boxes, &id, a, below, false).as_ref()
                        == Some(&chosen)
                {
                    extend(
                        item,
                        &json!({"mark":"错","correction":chosen,"paired_mark_verified":true,"evidence":format!("分色后读到学生选 {student}，红勾落在本题印刷 {chosen} 选项上。")}),
                    );
                    warnings.push(format!(
                        "第{n}题的红勾指向 {chosen} 选项，已核对学生原选 {student}。"
                    ));
                    continue;
                }
            }
            if id.len() >= 2
                && !truthy(&source["correction"])
                && matches!(mark, "对" | "错" | "看不清")
                && !truthy(&source["original_uncertain"])
            {
                let unshared = id
                    .iter()
                    .copied()
                    .filter(|i| !shared.contains(i))
                    .collect::<Vec<_>>();
                if let Some((orig, c)) =
                    pixels::crossed_choice(ocr, image, mask, boxes, &unshared, a, below)?
                        .filter(|(o, _)| matches!(student, "" | "?") || student == o)
                {
                    extend(
                        item,
                        &json!({"student":orig,"mark":"错","correction":c,"paired_mark_verified":true,"evidence":format!("题号旁的 {orig} 被红笔划掉，旁边另写红笔 {c}")}),
                    );
                    warnings.push(format!("第{n}题已按题号和两种笔迹核实原选及订正"));
                    continue;
                }
            }
            if mark == "对"
                && letter(&source["student"])
                && !id.is_empty()
                && id.iter().all(|k| matches!(gets(k), Shape::Tick(_, _)))
            {
                let below = anchors
                    .iter()
                    .filter(|(k, b)| **k > n && b[1] > a[3])
                    .map(|(_, b)| b[1])
                    .min()
                    .unwrap_or(h as i32);
                if let Some(chosen) =
                    pixels::option_at(readings, mask, boxes, &id, a, below, false)
                        .filter(|l| l != student)
                {
                    if let Some([x, y]) = pixels::margin_cross(mask, a)? {
                        let mut both: BTreeSet<_> = id.iter().copied().collect();
                        both.extend(
                            boxes
                                .iter()
                                .enumerate()
                                .filter(|(_, b)| b[0] <= x && x < b[2] && b[1] <= y && y < b[3])
                                .map(|(i, _)| i + 1),
                        );
                        extend(
                            item,
                            &json!({"mark":"错","correction":chosen,"paired_mark_verified":true,"ids":both,"evidence":format!("题号旁有红叉，另在本题印刷{chosen}项处打勾")}),
                        );
                        warnings.push(format!(
                            "第{n}题选项旁的勾原被当成整题正确；已核对学生作答和题旁红叉"
                        ));
                    } else {
                        extend(
                            item,
                            &json!({"mark":"看不清","correction":"","evidence":format!("红勾落在{chosen}项，与读到的学生选项不一致")}),
                        );
                        warnings.push(format!("第{n}题红勾位于其他选项，本题对错待核"));
                    }
                    continue;
                }
            }
        }
        if matches!(mark, "错" | "对")
            && !id.is_empty()
            && id.iter().all(|k| gets(k) == Shape::Patch)
            && let Some(a) = loc.or_else(|| anchors.get(&(n + 1)))
            && id
                .iter()
                .all(|k| f64::from(boxes[k - 1][3]) < (0.14 * h).min(f64::from(a[1]) - 0.22 * h))
        {
            extend(
                item,
                &json!({"mark":"看不清","correction":"","ids":[],"student":"?","evidence":"原编号色块位于试卷上沿，题旁批改与作答未核实"}),
            );
            warnings.push(format!("第{n}题原判记号是照片上沿色块，已撤销判定"));
            continue;
        }
        let Some(local) = ticks.get(&n).filter(|v| v.len() == 1) else {
            continue;
        };
        if truthy(&source["correction"])
            || ![n - 1, n + 1]
                .iter()
                .any(|k| ticks.get(k).is_some_and(|v| v.len() == 1))
        {
            continue;
        }
        if mark == "错" {
            if id.is_empty()
                || !id.iter().all(|k| {
                    gets(k) == Shape::Stroke
                        && f64::from(boxes[k - 1][0]) > f64::from(anchors[&n][0]) + 0.06 * w
                })
            {
                continue;
            }
            warnings.push(format!(
                "第{n}题原判叉来自远处单斜线，本题题号旁有与邻题同式的红勾"
            ));
        }
        if mark != "对" {
            extend(
                item,
                &json!({"mark":"对","correction":"","ids":local,"evidence":"题号旁的红勾与邻题同式，已按原图位置核对"}),
            );
        }
    }
    if !warnings.is_empty() {
        let mut existing = rows(&v["mark_warnings"]).to_vec();
        for w in warnings {
            if !existing.contains(&json!(w)) {
                existing.push(w.into());
            }
        }
        v["mark_warnings"] = existing.into();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    fn paint(mask: &mut GrayImage, inside: impl Fn(f64, f64) -> bool) -> BoxRect {
        let mut found = [i32::MAX, i32::MAX, 0, 0];
        for y in 0..mask.height() {
            for x in 0..mask.width() {
                if inside(f64::from(x), f64::from(y)) {
                    mask.put_pixel(x, y, Luma([255]));
                    let (x, y) = (x as i32, y as i32);
                    found = [
                        found[0].min(x),
                        found[1].min(y),
                        found[2].max(x + 1),
                        found[3].max(y + 1),
                    ];
                }
            }
        }
        [found[0] - 4, found[1] - 4, found[2] + 4, found[3] + 4]
    }
    fn ellipse(mask: &mut GrayImage, (cx, cy): (f64, f64), (rx, ry): (f64, f64)) -> BoxRect {
        paint(mask, |x, y| {
            let d = ((x - cx) / rx).hypot((y - cy) / ry);
            ((d - 1.) * rx.min(ry)).abs() <= 2.5
        })
    }
    fn strokes(mask: &mut GrayImage, points: &[(f64, f64)]) -> BoxRect {
        let near = |x: f64, y: f64, (ax, ay): (f64, f64), (bx, by): (f64, f64)| {
            let (dx, dy) = (bx - ax, by - ay);
            let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
            (x - ax - t * dx).hypot(y - ay - t * dy) <= 3.
        };
        paint(mask, |x, y| {
            points.windows(2).any(|p| near(x, y, p[0], p[1]))
        })
    }
    fn row(b: BoxRect, s: &str) -> Row {
        (b, s.into(), 0.97)
    }
    fn paper(red: &GrayImage, pencil: &GrayImage) -> RgbImage {
        RgbImage::from_fn(red.width(), red.height(), |x, y| {
            if red.get_pixel(x, y)[0] != 0 {
                image::Rgb([205, 36, 51])
            } else if pencil.get_pixel(x, y)[0] != 0 {
                image::Rgb([125; 3])
            } else {
                image::Rgb([245; 3])
            }
        })
    }
    fn page() -> Vec<Row> {
        let mut rows = Vec::new();
        let stems = [
            "1. What does paragraph 2 mainly talk about concerning the circuit?",
            "2. Why did researchers conduct the data comparison in paragraph 3?",
            "3. What effect might decreased activity in the frontal pole have?",
            "4. Which best describes the study's findings in the last paragraph?",
            "5. What did the class think of the woman's waiting in line?",
        ];
        let options = [
            [
                "A. How it is identified.",
                "B. How it influences tasks.",
                "C. What it consists of.",
                "D. What methods are used.",
            ],
            [
                "A. To map the damage.",
                "B. To track the process.",
                "C. To develop treatments.",
                "D. To confirm its role.",
            ],
            [
                "A. Increasing criticism.",
                "B. Improving logic.",
                "C. Facilitating ideas.",
                "D. Strengthening control.",
            ],
            [
                "A. Innovative and conclusive.",
                "BValuable but incomplete.",
                "C. Definitive and applicable.",
                "D. Technical but insignificant.",
            ],
            [
                "A. They considered it fun.",
                "B. They saw it as pointless.",
                "C. They regarded it as controversial.",
                "D. They found it eye-opening.",
            ],
        ];
        for (i, (stem, choices)) in stems.iter().zip(options).enumerate() {
            let top = 100 + 180 * i as i32;
            rows.push(row([40, top, 1100, top + 50], stem));
            for (k, choice) in choices.iter().enumerate() {
                let (x, y) = (
                    if k % 2 == 0 { 62 } else { 720 },
                    top + 55 * (1 + k as i32 / 2),
                );
                rows.push(row([x, y, x + 400, y + 50], choice));
            }
        }
        rows
    }

    /// Reading page 3 of ticket #417 (synthetic layout): the teacher ticked right answers in the
    /// margin and drew red loops around the printed letter of the right option for wrong ones.
    /// The loops were read as a tick (question 1) and as no mark (question 4). Question 5 follows
    /// ticket #369, where the red loop rings the student's own choice C beside a red cross and a
    /// written B, so the loop alone says nothing about the answer.
    #[test]
    fn fs_vision_024_red_loops_around_printed_options_mark_the_expected_answer() {
        let mut mask = GrayImage::new(1200, 1060);
        let boxes = [
            // Around option A of question 1, on its row centre (y = 180).
            ellipse(&mut mask, (80., 180.), (30., 36.)),
            // A margin tick for question 2.
            strokes(&mut mask, &[(1120., 330.), (1135., 352.), (1170., 300.)]),
            // Around option C of question 3, the student's own choice.
            ellipse(&mut mask, (80., 595.), (30., 36.)),
            // Around option B of question 4 (right column, OCR lost its full stop).
            ellipse(&mut mask, (738., 720.), (34., 36.)),
            // Around a keyword inside option A of question 2, not its letter.
            ellipse(&mut mask, (330., 360.), (60., 26.)),
            // Around option C of question 5, with a margin cross in the same question.
            ellipse(&mut mask, (80., 955.), (30., 36.)),
            strokes(&mut mask, &[(1120., 830.), (1160., 880.)]),
        ];
        strokes(&mut mask, &[(1160., 830.), (1120., 880.)]);
        let loops = boxes
            .iter()
            .enumerate()
            .filter_map(|(i, b)| pixels::ring(&mask, *b).map(|e| (i + 1, e)))
            .collect::<Vec<_>>();
        assert_eq!(
            loops.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [1, 3, 4, 5, 6],
            "ticks and crosses run through their middle"
        );

        let rows = page();
        let mut v = json!({"materials":[{"material":"阅读理解","type":"阅读理解","items":[
            {"number":"1","student":"D","mark":"对","correction":"","evidence":"红笔打勾","ids":[1]},
            {"number":"2","student":"D","mark":"对","correction":"","evidence":"红笔打勾","ids":[2]},
            {"number":"3","student":"C","mark":"未批改","correction":"","evidence":"附近没有红笔批改","ids":[3]},
            {"number":"4","student":"A","mark":"未批改","correction":"","evidence":"附近没有红笔批改","ids":[4]},
            {"number":"5","student":"A","mark":"看不清","correction":"","evidence":"未读到本题的手写订正选项","ids":[6,7]}]}],
            "red_marks":7,"mark_geometry_checked":3});
        assert!(needs_saved_check(&v), "version 3 never looked for loops");
        let unique = reading_rows(&v).into_iter().collect::<BTreeMap<_, _>>();
        let anchors = locations(&rows, 1200, &unique.keys().copied().collect());
        assert_eq!(anchors.len(), 5);
        let circled = circled_options(&loops, &boxes, &rows, &anchors, None);
        assert_eq!(
            circled,
            BTreeMap::from([
                (1, BTreeMap::from([('A', vec![(1, rows[1].0)])])),
                (3, BTreeMap::from([('C', vec![(3, rows[13].0)])])),
                (4, BTreeMap::from([('B', vec![(4, rows[17].0)])])),
            ]),
            "the keyword loop holds no option letter; question 5 has another red mark"
        );

        let mut warnings = Vec::new();
        let mut pencil = GrayImage::new(mask.width(), mask.height());
        ellipse(&mut pencil, (80., 595.), (24., 28.));
        let image = paper(&mask, &pencil);
        let settled = mark_circled(&mut v, &circled, &unique, &image, &mask, &rows, &mut warnings).unwrap();
        let item = |n: usize| &v["materials"][0]["items"][n - 1];
        assert_eq!(
            (item(1)["mark"].as_str(), item(1)["correction"].as_str()),
            (Some("错"), Some("A"))
        );
        assert_eq!(item(1)["student"], "D");
        assert_eq!(
            (item(4)["mark"].as_str(), item(4)["correction"].as_str()),
            (Some("错"), Some("B"))
        );
        assert_eq!(item(2)["mark"], "对", "a margin tick stays a tick");
        assert_eq!(
            item(3)["mark"],
            "未批改",
            "a loop around the student's own choice says nothing"
        );
        assert_eq!(item(5)["mark"], "看不清");
        assert_eq!(settled.len(), 2);
        assert_eq!(warnings.len(), 2);

        // A reading that also ties another red mark to the question keeps its verdict.
        let mut both = v.clone();
        let other = BTreeMap::from([(2, BTreeMap::from([('B', vec![(8, rows[7].0)])]))]);
        mark_circled(&mut both, &other, &unique, &image, &mask, &rows, &mut Vec::new()).unwrap();
        assert_eq!(both["materials"][0]["items"][1]["mark"], "对");

        v["mark_geometry_checked"] = CHECK_VERSION.into();
        assert!(!needs_saved_check(&v));
    }

    #[test]
    fn fs_vision_025_saved_unassigned_red_loops_are_eligible_for_upgrade() {
        let mut v = json!({"materials":[{"material":"Reading","type":"阅读理解","items":[
            {"number":"1","student":"B","mark":"未批改","correction":"","ids":[]}
        ]}],"red_marks":1,"mark_geometry_checked":3});
        for old_version in [Value::Null, json!(2), json!(3)] {
            v["mark_geometry_checked"] = old_version;
            assert!(needs_saved_check(&v));
        }
        v["original_review"] = true.into();
        assert!(!needs_saved_check(&v));
        remove(&mut v, "original_review");
        v["mark_geometry_checked"] = CHECK_VERSION.into();
        assert!(!needs_saved_check(&v));
        v["mark_geometry_checked"] = 3.into();
        v["red_marks"] = 0.into();
        assert!(!needs_saved_check(&v));
    }

    #[test]
    fn fs_vision_035_repeated_numbers_on_facing_pages() {
        for marked_right in [false, true] {
            let mut readings = Vec::new();
            let mut red = GrayImage::new(720, 640);
            for i in 0..4 {
                let left_y = 110 + 124 * i;
                let right_y = left_y - 70; // Opposite page's next stem can be closer vertically.
                let n = i + 1;
                readings.push(row([20, left_y, 232, left_y + 22],
                    &format!("{n}. Why did the clock stop?")));
                readings.push(row([620, right_y, 718, right_y + 22],
                    &format!("{n}. How di")));
                for (k, label) in ["A. Tin", "B. Wood", "C. Clay", "D. Glass"].iter().enumerate() {
                    let x = if k % 2 == 0 { 40 } else { 312 };
                    let y = left_y + 28 + 32 * (k as i32 / 2);
                    readings.push(row([x, y, x + 125, y + 24], label));
                }
                let (x, y) = if marked_right {
                    readings.push(row([620, right_y + 60, 718, right_y + 84], "D. Gla"));
                    (627, right_y + 72)
                } else {
                    (319, left_y + 72)
                };
                if i < 2 {
                    ellipse(&mut red, (f64::from(x), f64::from(y)), (19., 17.));
                } else if i == 2 {
                    strokes(&mut red, &[(x.into(), y.into()), ((x+16).into(), (y+6).into())]);
                }
            }
            let boxes = crate::ink::red_marks(&red).unwrap();
            let rings: Vec<_> = boxes.iter().enumerate()
                .filter_map(|(i, &b)| pixels::ring(&red, b).map(|ring| (i + 1, ring)))
                .collect();
            assert_eq!((boxes.len(), rings.len()), (3, 2));
            let image = paper(&red, &GrayImage::new(red.width(), red.height()));
            let items: Vec<_> = (1..=4).map(|n| json!({
                "number":n, "mark":"未批改", "student":"?", "ids":[], "correction":""
            })).collect();
            let blank = json!({"type":"阅读理解", "items":items});
            let mut active = blank.clone();
            for i in 0..2 {
                active["items"][i]["student"] = json!("D");
                active["items"][i]["ids"] = json!([i + 1]);
            }
            active["items"][0]["mark"] = json!("未作答");
            active["items"][2] = json!({"number":3,"mark":"错","student":"?","ids":[3],"correction":"A"});
            for (version, owner) in [(4, usize::from(marked_right)), (5, usize::from(!marked_right))] {
                let mut v = json!({"materials":[blank, blank], "mark_geometry_checked":version, "red_marks":3});
                v["materials"][owner] = active.clone();
                assert!(needs_saved_check(&v));
                assert_eq!(geometry_rows(&v), vec![
                    (1, (owner, 0)), (2, (owner, 1)), (3, (owner, 2)), (4, (owner, 3))
                ]);
                let mut warnings = Vec::new();
                let settled = check_page_circles(&mut v, &readings, &image, &red, &boxes, &rings, &mut warnings).unwrap();
                assert_eq!(settled, HashSet::from([(owner, 0), (owner, 1)]));
                for i in 0..2 {
                    assert_eq!(at(&v, (owner, i)), &json!({
                        "number":i+1,"mark":"错","student":"?","original_uncertain":true,
                        "ids":[i+1],"correction":"D","paired_mark_verified":true,
                        "evidence":"红笔圈出本题印刷 D 选项，学生原选没读清。"
                    }));
                }
                assert_eq!(v["materials"][1-owner], blank);
                for i in [2, 3] {
                    assert_eq!(at(&v, (owner, i)), &active["items"][i]);
                }
                assert_eq!(warnings.len(), 2);
            }
            if marked_right {
                // The right rings are unassigned; the only known mark for the left
                // passage is on question 3. Matching numbers alone must not transfer them.
                let mut unclaimed = active.clone();
                for i in 0..2 {
                    unclaimed["items"][i]["student"] = json!("B");
                    unclaimed["items"][i]["ids"] = json!([]);
                }
                let mut extra = red.clone();
                let mut extra_boxes = boxes.clone();
                extra_boxes.push(strokes(&mut extra, &[(280., 400.), (302., 407.)]));
                unclaimed["items"][2]["ids"] = json!([4]);
                let original = json!({"materials":[unclaimed, blank], "red_marks":4});
                let mut v = original.clone();
                let extra_image = paper(&extra, &GrayImage::new(extra.width(), extra.height()));
                assert!(check_page_circles(&mut v, &readings, &extra_image, &extra,
                    &extra_boxes, &rings, &mut Vec::new()).unwrap().is_empty());
                assert_eq!(v, original);

                // A second red mark just left of the right stem may be in its margin.
                let mut extra_boxes = boxes.clone();
                extra_boxes.push(strokes(&mut red, &[(582., 100.), (597., 109.)]));
                let image = paper(&red, &GrayImage::new(red.width(), red.height()));
                let mut v = json!({"materials":[blank, active], "red_marks":4, "mark_geometry_checked":4});
                let settled = check_page_circles(&mut v, &readings, &image, &red,
                    &extra_boxes, &rings, &mut Vec::new()).unwrap();
                assert_eq!(settled, HashSet::from([(1, 1)]));
                assert_eq!(at(&v, (1, 0)), &active["items"][0]);
            }
        }
        obscured_option_and_stem();
    }

    fn obscured_option_and_stem() {
        let mut readings = vec![
            row([103, 902, 630, 937], "1. Why was the bridge closed?"),
            row([578, 970, 1064, 1013], "(D. Wind damaged the rail."),
            row([98, 1011, 619, 1044], "2. Where did the team meet?"),
            row([582, 1043, 887, 1092], "B Outside the station"),
            row([578, 1079, 875, 1132], "D.Inside the hall"),
            row([97, 1119, 510, 1154], "WHICH tool did they borrow?"),
            row([145, 1156, 578, 1192], "Steel pins from a workshop"),
            row([85, 1226, 595, 1273], "4. Who repaired the railing?"),
        ];
        for (i, y) in [902, 1011, 1119, 1226].into_iter().enumerate() {
            readings.push(row([1170, y, 1260, y + 30], &format!("{}. Why d", i + 1)));
        }
        readings.push(row([125, 973, 573, 1009], "C. Rain covered the road."));
        let mut red = GrayImage::new(1280, 1420);
        let mut boxes = Vec::new();
        for i in 0..5 {
            let y = 400. + 60. * f64::from(i);
            boxes.push(strokes(&mut red, &[(120., y), (140., y + 9.)]));
        }
        ellipse(&mut red, (602., 993.), (30., 33.));
        ellipse(&mut red, (600., 1101.), (27., 36.));
        strokes(&mut red, &[(101., 1143.), (154., 1210.)]);
        boxes.extend([[568, 957, 636, 1030], [570, 1061, 631, 1141], [97, 1139, 158, 1215]]);
        let rings: Vec<_> = boxes.iter().enumerate()
            .filter_map(|(i, &b)| pixels::ring(&red, b).map(|ring| (i + 1, ring)))
            .collect();
        assert_eq!(rings.iter().map(|p| p.0).collect::<Vec<_>>(), [6, 7]);
        let mut pencil = GrayImage::new(red.width(), red.height());
        // Question 1: a clipped line and a separate, fully visible stroke on C's text.
        strokes(&mut pencil, &[(547., 1005.), (565., 1008.), (596., 1034.)]);
        strokes(&mut pencil, &[(563., 982.), (565., 995.)]);
        // Question 2: this stroke crosses the bottom edge, clear of every other OCR row.
        strokes(&mut pencil, &[(626., 1127.), (625., 1158.)]);
        // The printed D on question 2, inside both the OCR row and the red circle.
        for dy in -7_i32..=7 {
            let arc = (6. * (1. - (f64::from(dy) / 7.).powi(2)).sqrt()).round() as u32;
            for x in [592, 592 + arc] {
                pencil.put_pixel(x, (1110 + dy) as u32, Luma([255]));
            }
        }
        let image = paper(&red, &pencil);
        assert!(has_choice_ink(&image, &red, readings[1].0, &[]).unwrap(),
            "the fully visible pencil stroke needs C's OCR box to exclude it");
        let blank = json!({"type":"阅读理解","items":(1..=4).map(|n|
            json!({"number":n,"mark":"未批改","student":"?","ids":[],"correction":""})
        ).collect::<Vec<_>>()});
        let mut old = json!({"materials":[blank, blank],"mark_geometry_checked":7,"red_marks":8});
        for (i, mark) in ["未作答", "未批改"].iter().enumerate() {
            extend(at_mut(&mut old, (0, i)), &json!({"student":"D","ids":[6+i],"mark":mark}));
        }
        extend(at_mut(&mut old, (0, 2)), &json!({"ids":[8],"mark":"错","correction":"A"}));
        assert!(needs_saved_check(&old));
        for prefix in ["(", "（ ", "[", "【  "] {
            readings[1].1 = format!("{prefix}D. Wind damaged the rail.");
            let mut v = old.clone();
            let settled = check_page_circles(&mut v, &readings, &image, &red, &boxes, &rings, &mut Vec::new()).unwrap();
            assert_eq!(settled, HashSet::from([(0, 0), (0, 1)]));
            for i in 0..2 {
                let item = at(&v, (0, i));
                assert_eq!(item["mark"], "错");
                assert_eq!(item["correction"], "D");
                assert_eq!(item["student"], "?");
                assert_eq!(item["paired_mark_verified"], true);
            }
            for i in [2, 3] {
                assert_eq!(at(&v, (0, i)), at(&old, (0, i)));
            }
            assert_eq!(v["materials"][1], blank);
        }

        for circle in [false, true] {
            let mut local = pencil.clone();
            if circle {
                ellipse(&mut local, (595., 1110.), (14., 15.));
            } else {
                strokes(&mut local, &[(558., 1100.), (562., 1105.), (568., 1094.)]);
            }
            let image = paper(&red, &local);
            let mut v = old.clone();
            let settled = check_page_circles(&mut v, &readings, &image, &red, &boxes, &rings, &mut Vec::new()).unwrap();
            assert_eq!(settled, HashSet::from([(0, 0)]), "local pencil circle: {circle}");
            assert_eq!(at(&v, (0, 1)), at(&old, (0, 1)));
        }

        let anchors = BTreeMap::from([(2, readings[2].0), (4, readings[7].0)]);
        readings[6].1 = "A. The spare pins".into();
        let third = [133, 1150, 180, 1198];
        assert!(circled_options(&[(1, third)], &[third], &readings, &anchors, Some((0, 1142))).is_empty());
        // The same boundary also blocks a right-hand option beyond the short stem's width.
        readings[6].0 = [578, 1156, 875, 1192];
        let third = [569, 1150, 619, 1198];
        assert!(circled_options(&[(1, third)], &[third], &readings, &anchors, None).is_empty());
        for (x, words) in [(210, "Which tool was missing?"), (97, "A. Which tool to use")] {
            let mut prose = readings.clone();
            prose[5] = row([x, 1119, 510, 1154], words);
            let found = circled_options(&rings, &boxes, &prose, &anchors, Some((0, 1142)));
            assert!(!found.contains_key(&2), "the third mark still vetoes question 2");
        }

        // After the last numbered stem, aligned prose must not separate its option
        // from its owner. Test the same geometry rule with only this final ring.
        readings.push(row([87, 1280, 505, 1314], "What followed was a long wait."));
        readings.push(row([100, 1320, 530, 1356], "B. A day later"));
        let last = [86, 1317, 135, 1360];
        let found = circled_options(&[(1, last)], &[last], &readings, &anchors, Some((0, 1142)));
        assert_eq!(found[&4][&'B'][0].0, 1);
    }

    #[test]
    fn fs_vision_026_red_loop_does_not_duplicate_another_items_evidence() {
        let mut v = json!({"materials":[
            {"material":"Reading","type":"阅读理解","items":[
                {"number":"1","student":"B","mark":"未批改","correction":"","ids":[]}
            ]},
            {"material":"Another passage","type":"完形填空","items":[
                {"number":"2","student":"D","mark":"错","correction":"C","ids":[1]}
            ]}
        ],"red_marks":1});
        let unique = reading_rows(&v).into_iter().collect::<BTreeMap<_, _>>();
        let circled = BTreeMap::from([(1, BTreeMap::from([('A', vec![(1, [0, 0, 30, 20])])]))]);
        let mask = GrayImage::new(40, 30);
        let image = paper(&mask, &mask);
        let before = v.clone();
        let mut warnings = Vec::new();
        assert!(mark_circled(&mut v, &circled, &unique, &image, &mask, &[], &mut warnings).unwrap().is_empty());
        assert_eq!(v, before);
        assert!(warnings.is_empty());
        // Without another owner's conflicting evidence, an unassigned loop can settle its row.
        v["materials"][1]["items"][0]["ids"] = json!([]);
        assert_eq!(mark_circled(&mut v, &circled, &unique, &image, &mask, &[], &mut warnings).unwrap().len(), 1);
        assert_eq!(v["materials"][0]["items"][0]["correction"], "A");
    }

    #[test]
    fn fs_vision_034_only_red_evidence_for_a_student_choice() {
        let readings = page();
        let mut red = GrayImage::new(1200, 1060);
        for centre in [(738., 235.), (738., 415.), (80., 595.), (738., 720.)] {
            ellipse(&mut red, centre, (32., 34.));
        }
        strokes(&mut red, &[(930., 755.), (951., 770.)]); // Another mark in question 4.
        let boxes = crate::ink::red_marks(&red).unwrap();
        assert_eq!(boxes.len(), 5);
        let rings: Vec<_> = boxes.iter().enumerate()
            .filter_map(|(i, &rect)| pixels::ring(&red, rect).map(|ring| (i + 1, ring)))
            .collect();
        let mut pencil = GrayImage::new(red.width(), red.height());
        ellipse(&mut pencil, (80., 595.), (23., 25.)); // Same option in question 3.
        strokes(&mut pencil, &[(75., 219.), (91., 246.)]); // Other option in question 1.
        let mut image = paper(&red, &pencil);
        for cy in [235, 415] {
            // A printed D and its full stop within the OCR row are not a pencil selection.
            for dy in -12_i32..=12 {
                let curve = (11. * (1. - (f64::from(dy) / 12.).powi(2)).sqrt()) as u32;
                for x in [727, 728, 728 + curve, 729 + curve] {
                    image.put_pixel(x, (cy + dy) as u32, image::Rgb([30; 3]));
                }
            }
            image.put_pixel(744, (cy + 11) as u32, image::Rgb([30; 3]));
        }
        let old = json!({"materials":[{"type":"阅读理解","items":[
            {"number":"1","student":"D","mark":"未作答","correction":"","ids":[1]},
            {"number":"2","student":"D","mark":"未批改","correction":"","ids":[2]},
            {"number":"3","student":"C","mark":"未批改","correction":"","ids":[3]},
            {"number":"4","student":"B","mark":"未批改","correction":"","ids":[4]},
            {"number":"5","student":"A","mark":"未批改","correction":"","ids":[]}
        ]}],"red_marks":5,"mark_geometry_checked":4});
        assert!(needs_saved_check(&old));
        let unique = reading_rows(&old).into_iter().collect::<BTreeMap<_, _>>();
        let anchors = locations(&readings, red.width(), &unique.keys().copied().collect());
        let circled = circled_options(&rings, &boxes, &readings, &anchors, None);
        for version in [Value::Null, json!(4)] {
            let mut v = old.clone();
            v["mark_geometry_checked"] = version;
            let mut warnings = Vec::new();
            let settled = mark_circled(&mut v, &circled, &unique, &image, &red, &readings, &mut warnings).unwrap();
            assert_eq!(settled, HashSet::from([(0, 0), (0, 1)]));
            for (i, id) in [(0, 1), (1, 2)] {
                let item = at(&v, (0, i));
                assert_eq!(item["student"], "?");
                assert_eq!(item["original_uncertain"], true);
                assert_eq!(item["mark"], "错");
                assert_eq!(item["correction"], "D");
                assert_eq!(item["paired_mark_verified"], true);
                assert_eq!(item["ids"], json!([id]));
                assert_eq!(item["evidence"], "红笔圈出本题印刷 D 选项，学生原选没读清。");
            }
            for i in 2..5 {
                assert_eq!(at(&v, (0, i)), at(&old, (0, i)));
            }
            assert_eq!(warnings.len(), 2);
            v["mark_geometry_checked"] = CHECK_VERSION.into();
            assert!(!needs_saved_check(&v));
        }

        // A close pencil circle can fit entirely inside the OCR bounds around a printed D.
        let mut close = image.clone();
        for y in 214..=256 {
            for x in 720..=750 {
                let radius = ((f64::from(x) - 735.) / 14.).hypot((f64::from(y) - 235.) / 19.);
                if (radius - 1.).abs() < 0.07 {
                    close.put_pixel(x, y, image::Rgb([144; 3]));
                }
            }
        }
        assert!(has_choice_ink(&close, &red, readings[4].0, &readings).unwrap());
        let mut underlined = image.clone();
        for x in 720..745 {
            underlined.put_pixel(x, 261, image::Rgb([144; 3]));
        }
        assert!(has_choice_ink(&underlined, &red, readings[4].0, &readings).unwrap());

        // Even a correctly located ring cannot explain the read if its ID is missing or disputed.
        for ids in [json!([]), json!([1, 5]), json!([1, "unknown"])] {
            let mut v = old.clone();
            at_mut(&mut v, (0, 0))["ids"] = ids;
            let original = at(&v, (0, 0)).clone();
            mark_circled(&mut v, &circled, &unique, &image, &red, &readings, &mut Vec::new()).unwrap();
            assert_eq!(at(&v, (0, 0)), &original);
        }
    }
}
