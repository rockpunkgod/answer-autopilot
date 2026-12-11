//! Extra closely spaced print from the original reading exercise.
use crate::{
    checked_papers::text,
    detector::PageOcr,
    paper::columns,
    photos::{self, PhotoResult},
};
use image::RgbImage;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::SystemTime,
};
use unicode_normalization::UnicodeNormalization;

static NUMBERED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*(\d{1,3})\s*[.．、)]\s*(?:[（(][^()（）\n]{1,12}[）)]\s*)?[A-Za-z]")
        .unwrap()
});
static OPTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([A-D])[.．、]\s*[A-Za-z]").unwrap());
static LIKELY_STEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:what|why|which|how)\b[^\n]{4,120}\?").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new("[A-Za-z]+").unwrap());

static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z0-9]+").unwrap());
static BANK_LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([A-D])[.．、]\s*").unwrap());
static STEM_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\d+[.．、]\s*").unwrap());
fn tokens(input: &str) -> Vec<String> {
    TOKEN
        .find_iter(&input.to_lowercase())
        .map(|m| m.as_str().to_owned())
        .collect()
}
fn cue(s: &str) -> String {
    format!(" {} ", tokens(s).join(" "))
}
fn locate(lines: &[&str], cue: &str) -> Option<usize> {
    let mut hits = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| format!(" {} ", tokens(line).join(" ")).contains(cue));
    let first = hits.next()?.0;
    hits.next().is_none().then_some(first)
}
fn options(lines: &[&str]) -> serde_json::Map<String, Value> {
    let mut result = serde_json::Map::new();
    for &line in lines {
        let markers: Vec<_> = BANK_LABEL
            .find_iter(line)
            .filter(|m| {
                (m.start() == 0 || !line.as_bytes()[m.start() - 1].is_ascii_alphabetic())
                    && line
                        .as_bytes()
                        .get(m.end())
                        .is_some_and(u8::is_ascii_alphabetic)
            })
            .collect();
        if markers.is_empty() {
            break;
        }
        for (i, m) in markers.iter().enumerate() {
            let label = &line[m.start()..m.start() + 1];
            if result.contains_key(label) {
                return serde_json::Map::new();
            }
            let end = markers.get(i + 1).map(|m| m.start()).unwrap_or(line.len());
            result.insert(label.into(), line[m.end()..end].trim().into());
        }
    }
    result
}

static QUESTION_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[A-D]\s*)?(\d{1,3})\s*[.．、)）]\s*").unwrap());
static NEXT_QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\s)(?:[A-D]\s*)?(\d{1,3})\s*[.．、)）](?:\s|[A-Za-z]|$)").unwrap()
});
static PAGE_FURNITURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-D]|[-— ]*\d+[-— ]*|.*第\s*\d+\s*页.*|[\p{Han}\d\s（）()A-Za-z—-]*(?:试卷|试题|考试|模拟题)[\p{Han}\d\s（）()A-Za-z—-]*)$").unwrap()
});

fn page_lines(page: &Value) -> Vec<&str> {
    text(&page["text"])
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !PAGE_FURNITURE.is_match(s))
        .collect()
}

fn graded_stem(photo: &Value, grading: &Value, n: u32, numbered_neighbor: bool) -> Option<String> {
    use crate::checked_papers::{number, rows};
    let records = rows(&grading["images"])
        .iter()
        .filter(|g| match g["message_id"].as_i64() {
            Some(id) => photo["id"] == id,
            None => !g["image"].is_null() && g["image"] == photo["image_number"],
        })
        .flat_map(|g| rows(&g["materials"]))
        .filter(|m| m["type"] == "阅读理解")
        .flat_map(|m| rows(&m["items"]));
    // Without a printed number on either side, only an unambiguous U2 item can own the bank.
    let mut candidates = records.filter(|i| !numbered_neighbor || number(i).parse() == Ok(n));
    let item = candidates.next()?;
    if candidates.next().is_some() || number(item).parse() != Ok(n) {
        return None;
    }
    let stem = [text(&item["before"]).trim(), text(&item["after"]).trim()].join(" ");
    (WORD.find_iter(&stem).count() >= 3).then(|| stem.trim().to_owned())
}

/// The last option bank on the first photo may continue only above the next numbered stem.
pub fn split_question(first: &Value, next: &Value, grading: &Value, n: u32) -> Option<String> {
    if first["question_id"] != next["question_id"] {
        return None;
    }
    let left = page_lines(first);
    let mut top = Vec::new();
    let mut next_n = None;
    for line in page_lines(next) {
        if let Some(c) = NEXT_QUESTION.captures(line) {
            let prefix = line[..c.get(0)?.start()].trim_end();
            if !prefix.is_empty() {
                top.push(prefix);
            }
            next_n = c[1].parse::<u32>().ok();
            break;
        }
        top.push(line);
    }
    let start = left.iter().rposition(|line| {
        BANK_LABEL.find(line).is_some_and(|m| {
            m.as_str().starts_with('A') && (m.start() == 0 || QUESTION_LINE.is_match(line))
        })
    })?;
    let a = BANK_LABEL.find(left[start])?.start();
    let mut bottom = vec![&left[start][a..]];
    bottom.extend_from_slice(&left[start + 1..]);
    if !bottom
        .iter()
        .chain(&top)
        .all(|s| BANK_LABEL.find(s).is_some_and(|m| m.start() == 0))
    {
        return None;
    }
    let head = options(&bottom);
    let tail = options(&top);
    let labels = |map: &serde_json::Map<String, Value>| map.keys().cloned().collect::<String>();
    if head.is_empty() || tail.is_empty() || labels(&head) + &labels(&tail) != "ABCD" {
        return None;
    }
    let mut prefix = left[..start].to_vec();
    if a > 0 {
        prefix.push(left[start][..a].trim());
    }
    let numbered = prefix.iter().rposition(|s| QUESTION_LINE.is_match(s));
    let previous = numbered.and_then(|i| QUESTION_LINE.captures(prefix[i]));
    let previous_n = previous.as_ref().and_then(|c| c[1].parse::<u32>().ok());
    let mut printed_stem = None;
    if let Some(i) = numbered {
        let mut lines = vec![&prefix[i][previous?.get(0)?.end()..]];
        lines.extend_from_slice(&prefix[i + 1..]);
        let prior_bank = lines
            .iter()
            .any(|s| BANK_LABEL.is_match(s) || s.starts_with("D "));
        if !prior_bank {
            if previous_n != Some(n) {
                return None;
            }
            let printed = lines.join(" ");
            if WORD.find_iter(&printed).count() >= 3 {
                printed_stem = Some(printed);
            }
        } else if previous_n == Some(n) {
            return None;
        }
    }
    if previous_n != Some(n) {
        // The next printed number still identifies the bank when more than one earlier
        // stem was lost to OCR. An earlier numbered bank must already have ended.
        let fits = match next_n {
            Some(next) => next == n + 1 && previous_n.is_none_or(|p| p < n),
            None => previous_n.is_none_or(|p| p + 1 == n),
        };
        if !fits {
            return None;
        }
    }
    let mut sentence = printed_stem
        .or_else(|| graded_stem(first, grading, n, next_n.is_some() || previous_n.is_some()))?;
    for (label, choice) in head.iter().chain(&tail) {
        sentence.push_str(&format!("\n{label}. {}", text(choice)));
    }
    Some(sentence)
}

pub fn anchored_options(
    photo: &Value,
    catalog: &[Value],
    grading: &Value,
    wanted: &HashSet<String>,
) -> Value {
    use crate::checked_papers::{number, rows, truthy};
    use serde_json::json;
    let groups: Vec<_> = rows(&grading["images"])
        .iter()
        .filter(|r| r["message_id"] == photo["id"])
        .flat_map(|r| rows(&r["materials"]))
        .filter(|g| g["type"] == "阅读理解")
        .collect();
    let [group] = groups.as_slice() else {
        return json!({});
    };
    let lines: Vec<_> = text(&photo["text"]).lines().collect();
    let records = rows(&group["items"]);
    let mut output = json!({});
    for row in records {
        let n = number(row);
        let wording = tokens(&format!("{} {}", text(&row["before"]), text(&row["after"])));
        if !wanted.contains(&n)
            || records.iter().filter(|r| number(r) == n).count() != 1
            || wording.len() < 4
        {
            continue;
        }
        let needle = format!(" {} ", wording.join(" "));
        let Some(i) = locate(&lines, &needle) else {
            continue;
        };
        let stem = STEM_NUMBER.replace(lines[i], "");
        let stem = stem.trim();
        if tokens(stem).len() > wording.len() + 4 {
            continue;
        }
        let mut opts = options(&lines[i + 1..]);
        let mut source = Value::Null;
        if opts.len() == 3 {
            let mut alternatives = std::collections::HashMap::new();
            for previous in catalog
                .iter()
                .filter(|p| p["question_id"] != photo["question_id"] && truthy(&p["image_path"]))
            {
                let older: Vec<_> = text(&previous["text"]).lines().collect();
                let Some(prior) = locate(&older, &needle) else {
                    continue;
                };
                let candidate = options(&older[prior + 1..]);
                if candidate.len() != 4
                    || opts.iter().any(|(k, v)| {
                        candidate
                            .get(k)
                            .is_none_or(|c| tokens(text(c)) != tokens(text(v)))
                    })
                {
                    continue;
                }
                let prior_text = cue(&older[..prior].join(" "));
                if !lines[..i].iter().any(|s| {
                    let t = tokens(s);
                    t.len() >= 10 && prior_text.contains(&format!(" {} ", t[..10].join(" ")))
                }) {
                    continue;
                }
                if let Some((k, v)) = candidate.into_iter().find(|(k, _)| !opts.contains_key(k)) {
                    alternatives.entry(tokens(text(&v))).or_insert((
                        k,
                        v,
                        previous["image_number"].clone(),
                    ));
                }
            }
            if alternatives.len() == 1 {
                let (k, v, p) = alternatives.into_values().next().unwrap();
                opts.insert(k, v);
                source = p;
            }
        }
        if opts.len() == 4 {
            output[n] = json!({"stem":stem,"options":opts,"repeat_photo":source});
        }
    }
    output
}

fn key(input: &str) -> String {
    input
        .nfkc()
        .collect::<String>()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}
fn printed_numbers(s: &str) -> HashSet<i32> {
    NUMBERED
        .captures_iter(s)
        .filter_map(|c| c[1].parse().ok())
        .collect()
}
fn read(ocr: &mut PageOcr, page: &RgbImage) -> PhotoResult<Vec<String>> {
    let small = photos::thumbnail(page, 2200);
    let found = ocr.rows(&small, true, true)?;
    let rows: Vec<_> = found
        .iter()
        .filter(|(_, _, score)| *score >= 0.88)
        .collect();
    Ok(columns(&rows, 0, small.width() as i32, 2))
}

fn lines(ocr: &mut PageOcr, path: &Path, original: &str) -> PhotoResult<Vec<String>> {
    type Key = (PathBuf, u64, SystemTime, String);
    static CACHE: LazyLock<Mutex<VecDeque<(Key, Vec<String>)>>> = LazyLock::new(Mutex::default);
    let meta = std::fs::metadata(path)?;
    let id = (
        path.to_owned(),
        meta.len(),
        meta.modified()?,
        original.chars().take(4000).collect(),
    );
    if let Ok(cache) = CACHE.lock()
        && let Some((_, lines)) = cache.iter().rev().find(|(k, _)| *k == id)
    {
        return Ok(lines.clone());
    }
    let page = photos::load(path)?;
    let baseline = key(&id.3);
    let mut lines = read(ocr, &page)?;
    let upright = lines
        .iter()
        .map(|line| key(line))
        .filter(|k| {
            k.chars().count() >= 24 && baseline.contains(&k.chars().take(24).collect::<String>())
        })
        .take(2)
        .count()
        == 2;
    if !upright {
        let (_, turned) = ocr.upright(&page)?;
        lines = read(ocr, &turned)?;
    }
    if let Ok(mut cache) = CACHE.lock() {
        cache.push_back((id, lines.clone()));
        if cache.len() > 64 {
            cache.pop_front();
        }
    }
    Ok(lines)
}

pub fn supplement(
    ocr: &mut PageOcr,
    photos: &[Value],
    wanted: &HashSet<i32>,
    cleaned: &[Value],
    missing_stems_only: bool,
) -> String {
    let known = |photo: &Value| {
        let mut parts = vec![text(&photo["text"]).to_owned()];
        parts.extend(
            cleaned
                .iter()
                .filter(|c| c["image"] == photo["image_number"])
                .map(|c| text(&c["text"]).to_owned()),
        );
        parts.join("\n")
    };
    let mut missing = wanted.clone();
    let mut candidates: Vec<(usize, &Value, String)> = Vec::new();
    for photo in photos {
        let original = known(photo);
        if missing_stems_only {
            for n in printed_numbers(&original) {
                missing.remove(&n);
            }
            let labels: Vec<_> = OPTION
                .captures_iter(&original)
                .map(|m| m[1].as_bytes()[0])
                .collect();
            if labels.iter().collect::<HashSet<_>>().len() >= 2
                || original.trim().is_empty()
                || LIKELY_STEM.is_match(&original)
            {
                candidates.push((labels.len(), photo, original));
            }
        } else {
            candidates.push((0, photo, original));
        }
    }
    if missing_stems_only {
        if missing.is_empty() {
            return String::new();
        }
        candidates.sort_by_key(|(n, _, _)| std::cmp::Reverse(*n));
    }
    let mut sections = Vec::new();
    for (_, photo, original) in candidates {
        let path = text(&photo["image_path"]);
        if path.is_empty() {
            continue;
        }
        let found = match lines(ocr, Path::new(path), text(&photo["text"])) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("原图逐行补读暂不可用：{e}");
                continue;
            }
        };
        let baseline = key(&original);
        let numbers = printed_numbers(&original);
        let mut material = Vec::new();
        let mut previous = None;
        for (i, line) in found
            .iter()
            .enumerate()
            .filter(|(_, s)| WORD.find_iter(s).take(4).count() == 4)
        {
            let k = key(line);
            let stem = NUMBERED
                .captures(line)
                .filter(|m| m.get(0).is_some_and(|s| s.start() == 0))
                .and_then(|m| m[1].parse::<i32>().ok());
            let new_stem = stem.is_some_and(|n| wanted.contains(&n) && !numbers.contains(&n));
            let chars: Vec<_> = k.chars().collect();
            let spans = chars
                .windows(12)
                .step_by(4)
                .map(|v| v.iter().collect::<String>())
                .collect::<Vec<_>>();
            if !new_stem
                && (baseline.contains(&k)
                    || spans.is_empty()
                    || spans
                        .iter()
                        .filter(|s| baseline.contains(s.as_str()))
                        .count() as f64
                        >= 0.7 * spans.len() as f64)
            {
                continue;
            }
            if previous.is_some_and(|last| i != last + 1) {
                material.push("〔中间行见原图识别文字〕".to_string());
            }
            material.push(line.clone());
            previous = Some(i);
        }
        if material.is_empty() {
            continue;
        }
        let excerpt = material.join("\n");
        if missing_stems_only {
            let numbers = printed_numbers(&excerpt);
            if missing.is_disjoint(&numbers) {
                continue;
            }
            missing.retain(|n| !numbers.contains(n));
        }
        sections.push(format!(
            "【图片{}同一原图逐行补读】\n{excerpt}",
            photo["image_number"]
        ));
        if missing_stems_only && missing.is_empty() {
            break;
        }
    }
    sections.join("\n\n")
}
