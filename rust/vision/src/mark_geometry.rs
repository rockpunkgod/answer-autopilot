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
mod pixels;
pub(crate) use pixels::percentile;
pub use pixels::{Shape, shape};
pub(crate) const CHECK_VERSION: u32 = 4;
static OPTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-D][.．、]\s*\S").unwrap());
static OPTION_LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-D][.．、]").unwrap());
static SCORE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[+＋]\s*\d+(?:[.．]\d*)?\s*$").unwrap());
/// An option row's leading letter. A pen loop around it can hide the full stop, so the letter
/// may also run straight into the option's capitalised first word ("BValuable").
static ROW_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-D](?:[.．、,，]|\s*[A-Z])").unwrap());
static STEM_ROW: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[(（]?\s*\d{1,2}\s*[.．、)）]\s*[A-Za-z]").unwrap());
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
    // Earlier versions did not look for red loops around printed option letters. A loop
    // may have gone completely unassigned by the older reader; requiring any row's ids
    // would skip exactly those records. Independently verified original reviews stay intact.
    v["mark_geometry_checked"] != CHECK_VERSION
        && truthy(&v["red_marks"])
        && !truthy(&v["original_review"])
        && !reading_rows(v).is_empty()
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
/// Printed option letters with a red loop drawn around them, by question. The loop must hold the
/// leading letter of exactly one option row and be centred on that row; the row must sit below
/// the question's stem with no other printed stem in between in the same column. A question is
/// left out when any other red mark lies between its stem and the next stem, at any width: a
/// loop next to a cross or a written letter may only ring the student's own wrong choice.
fn circled_options(
    rings: &[(usize, BoxRect)],
    boxes: &[BoxRect],
    readings: &[Row],
    anchors: &BTreeMap<i32, BoxRect>,
) -> BTreeMap<i32, BTreeMap<char, Vec<usize>>> {
    let labels = readings
        .iter()
        .filter(|(_, t, score)| *score >= 0.6 && ROW_LABEL.is_match(t.trim_start()))
        .filter_map(|(b, t, _)| Some((t.trim_start().chars().next()?, *b)))
        .collect::<Vec<_>>();
    let stems = readings
        .iter()
        .filter(|(_, t, _)| STEM_ROW.is_match(t))
        .map(|(b, _, _)| *b)
        .collect::<Vec<_>>();
    let mut out: BTreeMap<i32, BTreeMap<char, Vec<usize>>> = BTreeMap::new();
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
        let column = |a: &BoxRect| a[0] < row[2] && row[0] < a[2];
        let Some((&n, stem)) = anchors
            .iter()
            .filter(|(_, a)| column(a) && a[1] < row[1])
            .max_by_key(|(_, a)| a[1])
        else {
            continue;
        };
        if stems
            .iter()
            .any(|s| column(s) && stem[1] < s[1] && s[1] < row[1])
        {
            continue;
        }
        out.entry(n)
            .or_default()
            .entry(letter)
            .or_default()
            .push(id);
    }
    out.retain(|n, letters| {
        let stem = anchors[n];
        let below = stems
            .iter()
            .filter(|s| s[0] < stem[2] && stem[0] < s[2] && s[1] > stem[1])
            .map(|s| s[1])
            .min()
            .unwrap_or(i32::MAX);
        let own = letters.values().flatten().collect::<HashSet<_>>();
        !boxes.iter().enumerate().any(|(i, b)| {
            let middle = (b[1] + b[3]) / 2;
            !own.contains(&(i + 1)) && stem[1] <= middle && middle < below
        })
    });
    out
}
/// A red loop around one printed option, as the only red mark of its question, marks the answer
/// the teacher expected, so a different choice by the student is wrong. Questions whose reading
/// already tied other red marks to them are left as they are. Returns the questions settled.
fn mark_circled(
    v: &mut Value,
    circled: &BTreeMap<i32, BTreeMap<char, Vec<usize>>>,
    unique: &BTreeMap<i32, Pos>,
    warnings: &mut Vec<String>,
) -> HashSet<Pos> {
    let mut settled = HashSet::new();
    for (n, letters) in circled {
        let Some(&p) = unique.get(n) else { continue };
        let [(&option, loops)] = letters.iter().collect::<Vec<_>>()[..] else {
            continue;
        };
        // One red box must not support verdicts for two different questions, including
        // across material types. Leave an already disputed assignment to other checks.
        if rows(&v["materials"]).iter().enumerate().any(|(m, g)| {
            rows(&g["items"]).iter().enumerate().any(|(i, r)| {
                (m, i) != p && ids(r).iter().any(|id| loops.contains(id))
            })
        }) {
            continue;
        }
        let chosen = option.to_string();
        let item = at_mut(v, p);
        let student = text(&item["student"]).to_owned();
        if student == chosen || letter(&item["correction"]) {
            continue;
        }
        let mut used = ids(item);
        if used.iter().any(|k| !loops.contains(k)) {
            continue;
        }
        used.extend(loops);
        used.sort_unstable();
        used.dedup();
        let who = if matches!(student.as_str(), "" | "?") {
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
    settled
}
pub fn verify(
    ocr: &mut PageOcr,
    v: &mut Value,
    image: &RgbImage,
    mask: &GrayImage,
    colour: &str,
    boxes: &[BoxRect],
) -> PhotoResult<()> {
    let all = reading_rows(v);
    if boxes.is_empty() || colour != "红" || v["red_marks"] != boxes.len() || all.is_empty() {
        return Ok(());
    }
    let rings = boxes
        .iter()
        .enumerate()
        .filter_map(|(i, b)| pixels::ring(mask, *b).map(|e| (i + 1, e)))
        .collect::<Vec<_>>();
    if rings.is_empty() && !all.iter().any(|(_, p)| truthy(&at(v, *p)["ids"])) {
        return Ok(());
    }
    let shapes = boxes.iter().map(|b| shape(mask, *b)).collect::<Vec<_>>();
    let unique: BTreeMap<_, _> = all
        .iter()
        .copied()
        .filter(|(n, _)| all.iter().filter(|(k, _)| k == n).count() == 1)
        .collect();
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
    let readings = ocr.rows(image, true, false)?;
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let anchors = locations(&readings, image.width(), &unique.keys().copied().collect());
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
    let mut warnings = move_letters(v, &letters, &unique, &anchors, &readings, mask, boxes);
    let circled = circled_options(&rings, boxes, &readings, &anchors);
    let settled = mark_circled(v, &circled, &unique, &mut warnings);
    let (scores, highlights) = if notes.is_empty() {
        Default::default()
    } else {
        annotations(boxes, &shapes, &readings, &anchors)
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
                if let Some(chosen) = pixels::option_at(&readings, mask, boxes, &id, a, below, true)
                    .filter(|l| l != student)
                    && pixels::option_at(&readings, mask, boxes, &id, a, below, false).as_ref()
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
                    pixels::option_at(&readings, mask, boxes, &id, a, below, false)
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
        let circled = circled_options(&loops, &boxes, &rows, &anchors);
        assert_eq!(
            circled,
            BTreeMap::from([
                (1, BTreeMap::from([('A', vec![1])])),
                (3, BTreeMap::from([('C', vec![3])])),
                (4, BTreeMap::from([('B', vec![4])])),
            ]),
            "the keyword loop holds no option letter; question 5 has another red mark"
        );

        let mut warnings = Vec::new();
        let settled = mark_circled(&mut v, &circled, &unique, &mut warnings);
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
        let other = BTreeMap::from([(2, BTreeMap::from([('B', vec![8])]))]);
        mark_circled(&mut both, &other, &unique, &mut Vec::new());
        assert_eq!(both["materials"][0]["items"][1]["mark"], "对");

        v["mark_geometry_checked"] = 4.into();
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
        let circled = BTreeMap::from([(1, BTreeMap::from([('A', vec![1])]))]);
        let before = v.clone();
        let mut warnings = Vec::new();
        assert!(mark_circled(&mut v, &circled, &unique, &mut warnings).is_empty());
        assert_eq!(v, before);
        assert!(warnings.is_empty());
        // Without another owner's conflicting evidence, an unassigned loop can settle its row.
        v["materials"][1]["items"][0]["ids"] = json!([]);
        assert_eq!(mark_circled(&mut v, &circled, &unique, &mut warnings).len(), 1);
        assert_eq!(v["materials"][0]["items"][0]["correction"], "A");
    }
}
