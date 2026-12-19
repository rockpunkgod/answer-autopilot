//! Run the grade stage on the current and explicitly linked originals in the student's catalogue.
use super::{items, now};
use crate::{
    brain::model,
    service::probes,
    config::{Settings, truthy},
    service::log::Log,
    usage::Usage,
};
use answer_vision::{checked_papers, detector::PageOcr, grade_page::Grader};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
pub(super) mod window;

const PAGE_LIMIT: usize = 12;
fn selected<'a>(q: &'a Value, previous: &HashMap<i64, &Value>, model: &str) -> Vec<&'a Value> {
    let photos = items(&q["image_catalog"]);
    let current = photos.iter().filter(|p| p["question_id"] == q["id"]);
    let links = items(&q["parts"])
        .iter()
        .filter_map(|p| p["quoted"]["question_id"].as_i64())
        .collect::<BTreeSet<_>>();
    let only_linked = !links.is_empty() || q["intent"]["category"] == 1;
    let earlier = photos.iter().rev().filter(|p| {
        p["question_id"] != q["id"]
            && (!only_linked
                || p["question_id"]
                    .as_i64()
                    .is_some_and(|id| links.contains(&id)))
    });
    // Keep the same request quota. A previous success may still need
    // signature checks, but cannot crowd out a late current page.
    let mut pages: Vec<_> = current.collect();
    if pages.len() <= PAGE_LIMIT {
        pages.extend(earlier.take(PAGE_LIMIT - pages.len()));
        return pages;
    }

    let prior = |p: &Value| {
        p["id"]
            .as_i64()
            .and_then(|id| previous.get(&id).copied())
            .filter(|old| old["question_id"] == q["id"])
    };
    pages.sort_by_cached_key(|p| {
        let Some(old) = prior(p) else { return 0 };
        if old["source_key"].is_string() {
            let digest = checked_papers::page_digest(p);
            if !digest.is_empty()
                && old["source_key"] != answer_vision::grade_page::source_key(&digest, model)
            {
                return 0;
            }
        }
        if old["status"] == "FAILED" && truthy(&old["retryable"]) {
            1
        } else {
            2
        }
    });
    let mut offered = 0;
    pages.retain(|p| {
        offered += 1;
        offered <= PAGE_LIMIT || prior(p).is_some()
    });
    pages
}
pub fn run(
    ocr: &mut PageOcr,
    settings: &Settings,
    q: &Value,
    verified: &Value,
    cloze: &Value,
    deadline: Option<f64>,
    rt: &Path,
    models: &Path,
) -> Value {
    let log = Log::new(&settings.home);
    let warn = |text: &str| log.write("WARNING", "autopilot", text);
    let mut usage = Usage::new(&settings.home);
    if let Some(id) = q["id"].as_i64() {
        usage = usage.for_question(id);
    }
    if probes::reads_with_deepseek(settings) {
        if !truthy(&settings.values["u2_enabled"]) {
            return json!({"status":"DISABLED","note":"未开启","images":[]});
        }
        return light(ocr, settings, &settings.home, q, &usage, deadline);
    }
    let ask = model::u2_reader(settings, usage, "_ask_grade");
    let has_key = !crate::settings_view::key(&settings.home, "u2.key", "UNISOUND_API_KEY").is_empty();
    let g = Grader {
        home: &settings.home,
        model: crate::service::probes::reader_model(settings),
        timeout: Duration::from_secs_f64(
            settings.values["u2_timeout_seconds"]
                .as_f64()
                .unwrap_or(300.)
                .max(1.),
        ),
        has_key,
        max_attempts: settings.values["max_attempts"].as_u64().unwrap_or(4),
        verified,
        cloze,
        ask: &ask,
        warn: &warn,
    };
    run_with(ocr,q,truthy(&settings.values["u2_enabled"]),&g,deadline,rt,models)
}
const PAGE: &str = include_str!("../../resources/mark_page.txt");
const BLANKS: &str = include_str!("../../resources/blank_page.txt");
const WRONG: [&str; 4] = ["叉", "斜线", "划掉", "改写"];
/// Exercises whose questions are numbered blanks in a passage.
const GAPPED: [&str; 3] = ["七选五", "完形填空", "语法填空"];
/// Into how many parts a page is cut for reading (`choice_visual::page_parts`).
const PARTS: u32 = 3;

/// The printed words the reader copied from either side of a blank, which tell the answer
/// model where a blank is when handwriting hides its number (ticket 666). An option row is
/// not where the blank is: after the last blank of a passage it is merely what comes next.
/// One side alone does not place a cloze blank.
fn printed_round(kind: &str, before: String, after: String) -> (String, String) {
    static OPTION_ROW: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^(?:\d{1,3}\s*[.．、)）]?\s*)?[A-G]\s*[.．、]\s*\S").unwrap());
    let after = if OPTION_ROW.is_match(&after) { String::new() } else { after };
    if OPTION_ROW.is_match(&before) || kind == "完形填空" && (before.is_empty() || after.is_empty()) {
        return Default::default();
    }
    (before, after)
}

/// The materials of one part of a page from the reader's reply: every question it lists,
/// in the shape the grading record has always had.
fn page_materials(reply: &str) -> Option<Vec<Value>> {
    let parsed: Value = serde_json::from_str(reply.get(reply.find('{')?..=reply.rfind('}')?)?).ok()?;
    let word = |v: &Value| v.as_str().unwrap_or_default().trim().to_owned();
    let mut out = vec![];
    for m in items(&parsed["materials"]) {
        let kind = word(&m["type"]);
        if !crate::planning::is_objective(&kind) {
            continue;
        }
        let rows: Vec<Value> = items(&m["items"])
            .iter()
            .filter_map(|i| {
                // Asked to describe every mark, the reader calls far fewer answered
                // questions wrong than when asked which ones are wrong. The planner
                // also needs the questions that are not, to leave them alone.
                let mark = match i["red"].as_str().map(str::trim) {
                    Some(red) if WRONG.contains(&red) => "错",
                    Some("勾") => "对",
                    _ => "未批改",
                };
                number_of(&i["number"]).map(|number| {
                    json!({"number":number,"student":word(&i["first"]),"mark":mark,"correction":if mark == "错" { word(&i["final"]) } else { String::new() },
                        "hint":word(&i["hint"]),"before":"","after":"","evidence":"分段放大读图","ids":[]})
                })
            })
            .collect();
        if !rows.is_empty() {
            out.push(json!({"material":word(&m["title"]),"type":kind,"items":rows}));
        }
    }
    Some(out)
}

/// A printed question number as the record spells it.
fn number_of(value: &Value) -> Option<String> {
    let number = match value {
        Value::Number(n) => n.to_string(),
        other => other.as_str().unwrap_or_default().trim().to_owned(),
    };
    let number = number.trim_start_matches('0').to_owned();
    (!number.is_empty() && number.len() <= 3 && number.bytes().all(|b| b.is_ascii_digit())).then_some(number)
}

/// The blanks of one part of a page from the print-only reading: where each numbered blank
/// stands. They join the record as questions nobody has marked.
fn blank_materials(reply: &str) -> Option<Vec<Value>> {
    let parsed: Value = serde_json::from_str(reply.get(reply.find('{')?..=reply.rfind('}')?)?).ok()?;
    let word = |v: &Value| v.as_str().unwrap_or_default().trim().to_owned();
    let mut out = vec![];
    for m in items(&parsed["materials"]) {
        let kind = word(&m["type"]);
        if !GAPPED.contains(&kind.as_str()) {
            continue;
        }
        let rows: Vec<Value> = items(&m["items"])
            .iter()
            .filter_map(|i| {
                let number = number_of(&i["number"])?;
                // The reader may copy the blank's own printed number as the word next to it.
                let edge = |c: char| c.is_whitespace() || ".．)）(（_".contains(c);
                let (before, after) = (word(&i["before"]), word(&i["after"]));
                let before = match before.trim_end_matches(edge).strip_suffix(number.as_str()) {
                    Some(rest) if !rest.ends_with(|c: char| c.is_ascii_digit()) => rest.trim_end_matches(edge).to_owned(),
                    _ => before,
                };
                let after = match after.trim_start_matches(edge).strip_prefix(number.as_str()) {
                    Some(rest) if !rest.starts_with(|c: char| c.is_ascii_digit()) => rest.trim_start_matches(edge).to_owned(),
                    _ => after,
                };
                let (before, after) = printed_round(&kind, before, after);
                (!before.is_empty() || !after.is_empty()).then(|| {
                    json!({"number":number,"student":"","mark":"未批改","correction":"","hint":word(&i["hint"]),"before":before,"after":after,"evidence":"分段放大读图","ids":[]})
                })
            })
            .collect();
        if !rows.is_empty() {
            out.push(json!({"material":word(&m["title"]),"type":kind,"items":rows}));
        }
    }
    Some(out)
}

/// Bumped whenever the same page would be read differently: the prompts and the number of
/// parts are in the cache key already, how the parts are cut and joined is not.
const READER: &str = "parts-7";

/// An exercise on a page, put together from the parts it was read in.
struct Exercise {
    kind: Value,
    title: Value,
    rows: BTreeMap<u32, Value>,
    /// The last part that added to it. An exercise takes one material from a part: two of
    /// one type in the same reply are two exercises.
    part: usize,
    /// Every part whose marks reading added to it.
    parts: BTreeSet<usize>,
}

fn title_of(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_lowercase)
}

/// Whether a material read from a later part belongs to this exercise. Pages number their
/// exercises afresh often enough (two passages, each 1 to 4) that type and number are not enough.
fn continues(exercise: &Exercise, material: &Value) -> bool {
    if let (Some(a), Some(b)) = (title_of(&exercise.title), title_of(&material["material"]))
        && a == b
    {
        return true;
    }
    let rows: Vec<(u32, &Value)> = items(&material["items"])
        .iter()
        .filter_map(|i| Some((i["number"].as_str()?.parse().ok()?, i)))
        .collect();
    let shared: Vec<_> = rows.iter().filter(|(n, _)| exercise.rows.contains_key(n)).collect();
    let (Some(first), Some(began)) = (rows.iter().map(|(n, _)| *n).min(), exercise.rows.keys().next()) else {
        return false;
    };
    if shared.is_empty() {
        // Numbering that goes on from where the earlier parts stopped.
        return exercise.rows.keys().next_back().is_some_and(|last| first > *last);
    }
    // A later part that begins further down the same numbering carries on the exercise across
    // the cut, even where the two parts read a scribbled answer differently.
    if first > *began {
        return true;
    }
    // Numbering that starts over is another exercise, unless it is the same few questions
    // seen whole in both parts: then the student's answers agree wherever both saw one.
    shared.iter().all(|(n, item)| {
        let (a, b) = (exercise.rows[n]["student"].as_str().unwrap_or_default(), item["student"].as_str().unwrap_or_default());
        a.is_empty() || b.is_empty() || a.eq_ignore_ascii_case(b)
    })
}

/// Adds one reading of a question to an exercise that may already hold another.
fn absorb(rows: &mut BTreeMap<u32, Value>, number: u32, item: Value) {
    let rank = |item: &Value| match item["mark"].as_str() {
        Some("错") => 2,
        Some("对") => 1,
        _ => 0,
    };
    let Some(old) = rows.remove(&number) else {
        rows.insert(number, item);
        return;
    };
    let (mut keep, other) = if rank(&item) > rank(&old) { (item, old) } else { (old, item) };
    // What one part could not see of the answer, the other may have.
    for field in ["student", "correction", "hint"] {
        if keep[field].as_str().is_none_or(str::is_empty) {
            keep[field] = other[field].clone();
        }
    }
    rows.insert(number, keep);
}

/// Where the recognised text of a page has the words an exercise was named by: the first run
/// of 14 letters of the name it contains, so that a word cut or misread at either end of the
/// name does not matter.
fn printed_at(text: &str, title: &Value) -> Option<std::ops::Range<usize>> {
    let letters = |s: &str| s.char_indices().filter(|(_, c)| c.is_alphabetic()).map(|(i, c)| (i + c.len_utf8(), c.to_ascii_lowercase())).collect::<Vec<_>>();
    let (page, name) = (letters(text), letters(title.as_str()?));
    name.windows(14).find_map(|run| {
        let at = page.windows(14).position(|w| w.iter().zip(run).all(|(a, b)| a.1 == b.1))?;
        Some(page[at].0..page[at + 13].0)
    })
}

/// A seven-choice passage has five gaps, numbered in a row: two readings with none in common
/// that fit into one such row are halves of it. Columns set side by side are recognised line by
/// line across both, so there the page text cannot say what comes first (ticket 880).
fn one_of_five(a: &Exercise, b: &Exercise) -> bool {
    let all: BTreeSet<_> = a.rows.keys().chain(b.rows.keys()).collect();
    a.kind == "七选五" && b.kind == a.kind && all.len() == a.rows.len() + b.rows.len() && all.first().zip(all.last()).is_some_and(|(x, y)| *y - *x < 5)
}

/// Two exercises of one type on a page that are one in print. Each part names an exercise by
/// the first words it can see, so the part that begins halfway down a passage names it by the
/// middle of a sentence; where the two parts also disagree on a number under handwriting,
/// `continues` takes them for two. The planner then added a task for the second, and the
/// student was told about the same questions twice (tickets 875 and 877). The page text
/// settles it: between the beginnings of two exercises stand the questions of the first, its
/// last one among them, and as a rule a Chinese heading; between two places in one passage
/// neither does. Two exercises that share several numbers also differ in their answers. Only
/// numbered blanks: reading passages set side by side have no question between their
/// beginnings either. Gaps that lie among another exercise's and repeat none of them are its
/// own, unless the text shows that other one to have ended before they begin; five gaps in a
/// row are always those of one seven-choice passage.
fn one_in_print(text: &str, a: &Exercise, b: &Exercise) -> bool {
    static NUMBER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\d+").unwrap());
    if a.kind != b.kind || !a.kind.as_str().is_some_and(|kind| GAPPED.contains(&kind)) {
        return false;
    }
    let ends = |e: &Exercise| e.rows.keys().next().copied().zip(e.rows.keys().next_back().copied());
    let (Some((a0, a1)), Some((b0, b1))) = (ends(a), ends(b)) else { return false };
    let disjoint = !a.rows.keys().any(|n| b.rows.contains_key(n));
    if one_of_five(a, b) {
        return true;
    }
    let nested = disjoint && (a0 < b0 && b1 < a1 || b0 < a0 && a1 < b1);
    let (Some(at), Some(bt)) = (printed_at(text, &a.title), printed_at(text, &b.title)) else { return nested };
    let (first, last, between) = if at.start <= bt.start { (a, a1, text.get(at.end..bt.start)) } else { (b, b1, text.get(bt.end..at.start)) };
    let between = between.unwrap_or_default();
    let passed: BTreeSet<u32> = NUMBER.find_iter(between).filter_map(|m| m.as_str().parse().ok()).filter(|n| first.rows.contains_key(n)).collect();
    if passed.contains(&last) {
        return false;
    }
    let (shared, apart) = compared(&a.rows, &b.rows, 0);
    (nested || (shared < 2 || apart * 2 <= shared) && passed.len() * 2 <= first.rows.len()) && between.chars().filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c)).count() <= 8
}

/// Of the questions both readings have an answer for, how many there are and how many of the
/// answers differ; the numbers of `low` are `up` too small.
fn compared(low: &BTreeMap<u32, Value>, high: &BTreeMap<u32, Value>, up: u32) -> (usize, usize) {
    let answer = |item: &Value| item["student"].as_str().map(str::trim).unwrap_or_default().to_lowercase();
    let both: Vec<_> = low
        .iter()
        .filter_map(|(n, item)| Some((answer(item), answer(high.get(&(n + up))?))))
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .collect();
    (both.len(), both.iter().filter(|(a, b)| a != b).count())
}

/// The exercises of a page, those that are one in print put together. A column of answers in
/// the margin carries no printed numbers, and the reader counts them from 1: they are the
/// answers of the passage beside it, whose own numbering starts after a multiple of five.
fn printed_once(mut exercises: Vec<Exercise>, text: &str) -> Vec<Exercise> {
    let mut i = 0;
    while i < exercises.len() {
        let Some(j) = (i + 1..exercises.len()).find(|&j| one_in_print(text, &exercises[i], &exercises[j])) else {
            i += 1;
            continue;
        };
        let mut other = exercises.remove(j);
        let at = |e: &Exercise| printed_at(text, &e.title);
        let inner = other.rows.keys().next() < exercises[i].rows.keys().next();
        // Columns recognised across each other put the halves in no order; the numbers do.
        let mixed = |gap: Option<&str>| one_of_five(&exercises[i], &other) && gap.is_some_and(|g| g.contains(|c: char| c.is_ascii_digit()));
        if match (at(&exercises[i]), at(&other)) {
            (Some(a), Some(b)) if !mixed(text.get(a.end.min(b.end)..a.start.max(b.start))) => b.start < a.start,
            _ => inner,
        } {
            std::mem::swap(&mut exercises[i].title, &mut other.title);
        }
        if inner {
            std::mem::swap(&mut exercises[i].rows, &mut other.rows);
        }
        // `one` has the lower numbers now, `other` the higher ones.
        let one = &mut exercises[i];
        let (low, high) = (one.rows.keys().copied().collect::<Vec<_>>(), other.rows.keys().copied().collect::<Vec<_>>());
        if let (Some(&1), Some(&top), Some(&from), Some(&to)) = (low.first(), low.last(), high.first(), high.last())
            && one.kind.as_str().is_some_and(|kind| GAPPED.contains(&kind))
            && low.len() >= 3
            && top < from
        {
            let skipped = (from - 1) / 5 * 5;
            let column = std::mem::take(&mut one.rows);
            let (shared, apart) = compared(&column, &other.rows, skipped);
            // More answers than the passage has questions, or others than it shows beside the
            // same questions: which belongs to which is lost, and the page has no question 1
            // for the record to list.
            if skipped + top <= to.div_ceil(5) * 5 && apart * 2 <= shared {
                one.rows = column
                    .into_iter()
                    .map(|(n, mut item)| {
                        item["number"] = (n + skipped).to_string().into();
                        (n + skipped, item)
                    })
                    .collect();
            }
        }
        for (number, item) in other.rows {
            absorb(&mut one.rows, number, item);
        }
        one.part = one.part.max(other.part);
        one.parts.extend(other.parts);
    }
    exercises
}
/// The exercises of a page from the marks readings of its parts. A question on a cut is read
/// in two parts: it is wrong if either reading says so, and right if one saw a tick.
fn joined(parts: Vec<Vec<Value>>) -> Vec<Exercise> {
    let mut exercises: Vec<Exercise> = Vec::new();
    for (part, materials) in parts.into_iter().enumerate() {
        for material in materials {
            let found = exercises.iter().position(|e| e.kind == material["type"] && e.part < part && continues(e, &material));
            let slot = match found {
                Some(i) => &mut exercises[i],
                None => {
                    exercises.push(Exercise { kind: material["type"].clone(), title: material["material"].clone(), rows: BTreeMap::new(), part, parts: BTreeSet::new() });
                    exercises.last_mut().unwrap()
                }
            };
            slot.part = part;
            slot.parts.insert(part);
            if slot.title.as_str().is_none_or(|t| t.trim().is_empty()) {
                slot.title = material["material"].clone();
            }
            for item in items(&material["items"]) {
                let Some(number) = item["number"].as_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
                absorb(&mut slot.rows, number, item.clone());
            }
        }
    }
    exercises
}

/// Puts where each blank stands, from the print-only readings of the same parts, onto the
/// exercises the marks readings found. A passage those never listed gets no entry of its own:
/// nobody wrote on it, so its numbers can be read from the text, and one material more on the
/// page would change what the planner and the search take for the only exercise there.
fn located(mut exercises: Vec<Exercise>, blanks: Vec<Vec<Value>>) -> Vec<Exercise> {
    let sides = |item: &Value| ["before", "after"].iter().filter(|side| item[**side].as_str().is_some_and(|w| !w.is_empty())).count();
    for (part, materials) in blanks.iter().enumerate() {
        for (place, material) in materials.iter().enumerate() {
            let numbers: BTreeSet<u32> = items(&material["items"]).iter().filter_map(|i| i["number"].as_str()?.parse().ok()).collect();
            let shares = |e: &Exercise| e.rows.keys().any(|n| numbers.contains(n));
            let kindred: Vec<usize> = (0..exercises.len()).filter(|&i| exercises[i].kind == material["type"]).collect();
            let named: Vec<usize> = kindred.iter().copied().filter(|&i| title_of(&material["material"]).is_some_and(|t| title_of(&exercises[i].title) == Some(t))).collect();
            let same: Vec<usize> = kindred.iter().copied().filter(|&i| shares(&exercises[i])).collect();
            // Two exercises of one type numbered alike: the marks reading of this very part
            // listed them in the order this reading does.
            let here: Vec<usize> = same.iter().copied().filter(|&i| exercises[i].parts.contains(&part)).collect();
            let alike = |m: &Value| m["type"] == material["type"];
            let target = match (named.as_slice(), same.as_slice()) {
                ([one], _) | (_, [one]) => Some(*one),
                (_, []) => {
                    // A part that shows only the passage cannot always tell a cloze from a
                    // grammar exercise. The reading that saw the answers decides, unless this
                    // reading lists an exercise of that type as well.
                    let mut others = exercises.iter().enumerate().filter(|(_, e)| {
                        e.kind.as_str().is_some_and(|kind| GAPPED.contains(&kind)) && shares(e) && !materials.iter().any(|m| m["type"] == e.kind)
                    });
                    others.next().filter(|_| others.next().is_none()).map(|(i, _)| i)
                }
                _ if here.len() == materials.iter().filter(|m| alike(m)).count() => {
                    here.get(materials[..place].iter().filter(|m| alike(m)).count()).copied()
                }
                _ => None,
            };
            let Some(target) = target else { continue };
            for item in items(&material["items"]) {
                let Some(number) = item["number"].as_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
                match exercises[target].rows.get_mut(&number) {
                    // A blank the student left empty, in an exercise they did write on.
                    None => {
                        exercises[target].rows.insert(number, item.clone());
                    }
                    Some(row) => {
                        // The words round a blank come from one reading, never one side from
                        // each: the reading that saw more of them. Its hint comes with them.
                        if sides(item) > sides(row) {
                            row["before"] = item["before"].clone();
                            row["after"] = item["after"].clone();
                        }
                        if row["hint"].as_str().is_none_or(str::is_empty) && row["before"] == item["before"] && row["after"] == item["after"] {
                            row["hint"] = item["hint"].clone();
                        }
                    }
                }
            }
        }
    }
    exercises
}

fn record(exercises: Vec<Exercise>) -> Vec<Value> {
    exercises
        .into_iter()
        .map(|e| json!({"material":e.title,"type":e.kind,"items":e.rows.into_values().collect::<Vec<_>>()}))
        .collect()
}

#[cfg(test)]
fn merged(parts: Vec<Vec<Value>>) -> Vec<Value> {
    record(joined(parts))
}

/// Rows of a marks reply that carry an answer or a mark but no question number: on a wide page
/// cut across its lines, the answers written at the end of each line land in another part
/// than the numbers at its start (ticket 871, a reading page photographed sideways).
fn stray_answers(reply: &str) -> usize {
    let parsed = reply
        .find('{')
        .zip(reply.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str::<Value>(reply.get(a..=b)?).ok())
        .unwrap_or_default();
    let written = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
    items(&parsed["materials"])
        .iter()
        .flat_map(|m| items(&m["items"]))
        .filter(|i| number_of(&i["number"]).is_none() && (written(&i["first"]) || written(&i["final"]) || i["red"].as_str().is_some_and(|red| red.trim() != "无" && !red.trim().is_empty())))
        .count()
}

/// The materials read from each part, and how many rows had an answer without a number.
type PartsRead = (Vec<Vec<Value>>, usize);

/// Whether a reading of a page cut across its lines has to be made again in bands that keep
/// the lines whole: it found answers without their numbers, or no question with an answer
/// or a mark at all.
fn lines_cut(strays: usize, readings: &[Vec<Value>]) -> bool {
    strays >= 2
        || !readings.iter().flatten().flat_map(|m| items(&m["items"])).any(|i| i["mark"] != "未批改" || i["student"].as_str().is_some_and(|s| !s.is_empty()))
}

/// One page: cut into enlarged parts, which are read at the same time. Marks first; where
/// the page has numbered blanks, the parts are read once more for the print round each blank
/// alone, so that asking for it does not change how the marks are read. With the materials
/// comes whether the reading is whole; the flag of a failure says whether trying again later
/// could help.
fn read_page(ocr: &mut PageOcr, settings: &Settings, usage: &Usage, page: &Value) -> Result<(Vec<Value>, bool), (String, bool)> {
    let path = Path::new(page["image_path"].as_str().unwrap_or_default());
    let cut = |ocr: &mut PageOcr, whole_lines| answer_vision::choice_visual::page_parts(ocr, path, PARTS, whole_lines).map_err(|e| (e.to_string(), false));
    let all = |parts: &[Value], system: &str, purpose: &str| -> Result<Vec<String>, String> {
        let one = |part: &Value| -> Result<String, String> {
            let content = json!([{"type":"text","text":"读这一部分。"}, part]);
            let messages = [json!({"role":"system","content":system}), json!({"role":"user","content":content})];
            probes::steady_look(settings, usage, &messages, Duration::from_secs(90), 2, purpose)
        };
        thread::scope(|scope| {
            let waiting: Vec<_> = parts.iter().map(|part| scope.spawn(|| one(part))).collect();
            waiting.into_iter().map(|w| w.join().unwrap_or_else(|_| Err("看图线程异常退出".to_owned()))).collect()
        })
    };
    let parsed = |replies: &[String], parse: fn(&str) -> Option<Vec<Value>>| {
        replies.iter().map(|reply| parse(reply).ok_or_else(|| "回复不是 JSON".to_owned())).collect::<Result<Vec<_>, _>>()
    };
    // A page with a part missing would pass its unread questions off as not wrong.
    let marks = |parts: &[Value]| -> Result<PartsRead, (String, bool)> {
        let replies = all(parts, PAGE, "mark_page").map_err(|e| (e, true))?;
        Ok((parsed(&replies, page_materials).map_err(|e| (e, true))?, replies.iter().map(|reply| stray_answers(reply.as_str())).sum()))
    };
    let (mut parts, across) = cut(ocr, false)?;
    let (mut readings, strays) = marks(&parts)?;
    if across && lines_cut(strays, &readings) {
        // The bands are kept only if they found what the first cut lost.
        let (bands, _) = cut(ocr, true)?;
        let (again, _) = marks(&bands)?;
        if !lines_cut(0, &again) {
            (parts, readings) = (bands, again);
        }
    }
    let mut exercises = printed_once(joined(readings), page["text"].as_str().unwrap_or_default());
    let mut whole = true;
    if exercises.iter().any(|e| e.kind.as_str().is_some_and(|kind| GAPPED.contains(&kind))) {
        // Without the blanks the marks still stand; the page is read again next time.
        match all(&parts, BLANKS, "blank_page").and_then(|replies| parsed(&replies, blank_materials)) {
            Ok(blanks) => exercises = located(exercises, blanks),
            Err(_) => whole = false,
        }
    }
    Ok((record(exercises), whole))
}

/// Each page read by the answer model's vision in place of the U2-Flash grading pass, which
/// read every page in a dozen pieces (AA-195). The page is cut into enlarged parts and each
/// is read once, with thinking off and the sampling temperature at 0: at the service default
/// two readings of one page differed on 6 pages in 8, and of a whole page the model keeps too
/// few pixels to tell a tick from a slash. A correction reported here is read twice more from
/// the photo before it counts (`brain::marks`). A page with numbered blanks is read a second
/// time for the printed words round each blank. A page that could not be read is tried again
/// within the time the grading stage has for it (`window`).
pub fn light(ocr: &mut PageOcr, settings: &Settings, home: &Path, q: &Value, usage: &Usage, deadline: Option<f64>) -> Value {
    use sha2::{Digest, Sha256};
    let model = probes::vision_model(settings);
    let photos = selected(q, &HashMap::new(), model);
    if photos.is_empty() {
        return json!({"status":"NO_IMAGE","note":"没有可看的图片","images":[]});
    }
    let mut images = vec![];
    let mut found = vec![];
    let mut failed = vec![];
    let mut again = false;
    for p in &photos {
        let Some(n) = p["image_number"].as_i64() else { continue };
        let digest = checked_papers::page_digest(p);
        let file = home.join("u2-grade").join(format!("page-{:x}.json", Sha256::digest(format!("{READER}:{PAGE}:{BLANKS}:{PARTS}:{model}:{digest}"))));
        let cached = (!digest.is_empty())
            .then(|| std::fs::read(&file).ok())
            .flatten()
            .and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok());
        let read = match cached {
            Some(materials) => Ok(materials),
            None if deadline.is_some_and(|stop| now() >= window::for_page(p, stop)) => Err(("看图时段已过".to_owned(), false)),
            None => read_page(ocr, settings, usage, p).map(|(materials, whole)| {
                if whole && !digest.is_empty() && std::fs::create_dir_all(file.parent().unwrap()).is_ok() {
                    let _ = std::fs::write(&file, serde_json::to_vec(&materials).unwrap_or_default());
                }
                materials
            }),
        };
        match read {
            Ok(materials) => {
                let wrong: Vec<_> = materials.iter().flat_map(|m| items(&m["items"])).filter(|i| i["mark"] == "错").map(|i| i["number"].as_str().unwrap_or_default().to_owned()).collect();
                if !wrong.is_empty() {
                    found.push(format!("图{n} {}", wrong.join("、")));
                }
                images.push(json!({"image":n,"message_id":p["id"],"question_id":p["question_id"],"status":"GRADED","reader":"page","model":model,"materials":materials}));
            }
            Err((e, retry)) => {
                again |= retry;
                failed.push(format!("图{n}（{e}）"));
                images.push(json!({"image":n,"message_id":p["id"],"question_id":p["question_id"],"status":"FAILED","reader":"page","error":e,"retryable":retry,"materials":[]}));
            }
        }
    }
    let read = images.len() - failed.len();
    let mut note = format!("看了 {read}/{} 张图，", images.len());
    note.push_str(&if found.is_empty() { "没有发现判错或改过的题".to_owned() } else { format!("判错或改过的题：{}", found.join("；")) });
    if !failed.is_empty() {
        note.push_str(&format!("；没看成：{}", failed.join("、")));
    }
    let status = if failed.is_empty() { "GRADED" } else if read == 0 { "FAILED" } else { "PARTIAL" };
    let mut result = json!({"status":status,"note":note,"images":images});
    if again {
        // The worker comes back for the pages that failed; the ones read are in the cache.
        result["retry_seconds"] = 60.into();
    }
    result
}

#[cfg(test)]
mod page_tests {
    use super::*;

    // AA-195: a reading must yield the record the planner and the correction check
    // already consume.
    #[test]
    fn fs_ticket_114_a_page_reading_becomes_a_grading_record() {
        let reply = r#"好的 {"materials":[
            {"type":"阅读理解","title":"Now, new research","items":[{"number":"32","first":"D","red":"改写","final":"C"},{"number":33,"first":"B","red":"叉","final":""},
                {"number":"34","first":"A","red":"勾"},{"number":"35","first":"C","red":"无"},{"number":"36","first":"C"},{"number":"第5题","first":"A","red":"叉"}]},
            {"type":"语法填空","title":"My life","items":[{"number":"063","first":"which","red":"划掉","final":"and","hint":""},{"number":"60","first":"permit","red":"斜线","final":"permission","hint":"permit"}]},
            {"type":"其他","title":"作文","items":[{"number":"1","first":"x","red":"叉"}]},
            {"type":"完形填空","title":"空表","items":[]}]}"#;
        let materials = page_materials(reply).unwrap();
        assert_eq!(materials.len(), 2);
        assert_eq!(materials[0]["type"], "阅读理解");
        let marks = |m: &Value| items(&m["items"]).iter().map(|i| format!("{}{}{}", i["number"].as_str().unwrap(), i["mark"].as_str().unwrap(), i["correction"].as_str().unwrap())).collect::<Vec<_>>();
        assert_eq!(marks(&materials[0]), ["32错C", "33错", "34对", "35未批改", "36未批改"]);
        assert_eq!(materials[0]["items"][0], json!({"number":"32","student":"D","mark":"错","correction":"C","hint":"","before":"","after":"","evidence":"分段放大读图","ids":[]}));
        assert_eq!(materials[1]["items"][0]["number"], "63");
        assert_eq!(materials[1]["items"][1]["hint"], "permit");
        assert!(page_materials("没有 JSON").is_none());
        assert_eq!(page_materials("{}").unwrap().len(), 0);
        assert!(PAGE.contains("不做题") && PAGE.contains("红色墨水") && PAGE.contains("一部分"));
    }

    // AA-195, ticket 666: handwriting hid the printed numbers of two gaps, the record no
    // longer said which sentences stand round each gap, and both were answered the wrong
    // way round on every run.
    #[test]
    fn fs_ticket_116_a_page_reading_says_where_each_blank_is() {
        let place = |marks: Vec<Vec<Value>>, blanks: Vec<Vec<Value>>| record(located(joined(marks), blanks));
        let blank = |reply: &str| blank_materials(reply).unwrap();
        let rows = |m: &Value| items(&m["items"]).iter().map(|i| ["number", "mark", "correction", "hint", "before", "after"].map(|k| i[k].as_str().unwrap()).join("|")).collect::<Vec<_>>();
        // One reading saw the answers and marks, the print-only reading of the same parts saw the blanks.
        let marks = page_materials(r#"{"materials":[{"type":"七选五","title":"Helping at the library","items":[
            {"number":"18","first":"B","red":"改写","final":"E"},{"number":"19","first":"C","red":"勾"}]}]}"#).unwrap();
        let gap = |rows: &str| blank(&format!(r#"{{"materials":[{{"type":"七选五","title":"at the library teaches","items":[{rows}]}}]}}"#));
        let upper = gap(r#"{"number":"18","before":"patience and care.","after":"Join a Reading Club"},{"number":"19","before":"Join a Reading Club","after":""}"#);
        let lower = gap(r#"{"number":"19","before":"a Reading Club","after":"Whether you read alone"},{"number":20,"before":"in these meetings.","after":"E. Reading aloud helps."},
            {"number":"","before":"no number","after":"is no blank to name"},{"number":"21","before":"","after":""}"#);
        let found = place(vec![marks.clone()], vec![upper, lower]);
        assert_eq!(found.len(), 1);
        assert_eq!(rows(&found[0]), [
            "18|错|E||patience and care.|Join a Reading Club",
            // Both sides come from the part that saw both, not one side from each; the tick stays.
            "19|对|||a Reading Club|Whether you read alone",
            // A blank nobody answered is in the record all the same. After the last blank of
            // a passage comes the option list, which is not where the blank is.
            "20|未批改|||in these meetings.|",
        ]);
        // The recognised text lost the numbers 18 and 19 under the student's writing.
        let text = "Helping at the library teaches patience and care.\nJoin a Reading Club Whether you read alone or with friends, sharing ideas is a skill you will practise in these meetings. 20 It also helps you speak up.";
        let q = json!({"image_catalog":[{"id":7,"image_number":6,"text":text}],
            "grading":{"images":[{"image":6,"message_id":7,"status":"GRADED","reader":"page","materials":found}]}});
        let task = json!({"type":"七选五","targets":"18,19,20","images":[6]});
        let map = crate::brain::marking::blank_map(&q, &task, "七选五");
        assert!(map.contains("18：…patience and care. ____ Join a Reading Club…"), "{map}");
        assert!(map.contains("19：…a Reading Club ____ Whether you read alone…"), "{map}");

        // An option row is not where a blank is, nor is one side alone of a cloze blank; a
        // reading question is no blank at all.
        let cloze = blank(r#"{"materials":[{"type":"完形填空","title":"A walk","items":[
            {"number":"41","before":"","after":"A. dread"},{"number":"42","before":"","after":"A swung"},{"number":"43","before":"find a small","after":"of calm in"},
            {"number":"55","before":"have stressful","after":"41. A. dread B. relief"}]},
            {"type":"阅读理解","title":"Now","items":[{"number":"1","before":"","after":"What does the writer"}]}]}"#);
        assert_eq!(cloze.len(), 1);
        assert_eq!(items(&cloze[0]["items"]).iter().map(|i| i["number"].as_str().unwrap()).collect::<Vec<_>>(), ["43"]);
        assert!(blank_materials("没有 JSON").is_none());
        // The blank's own printed number is not one of the words beside it; a year is.
        let numbered = blank(r#"{"materials":[{"type":"语法填空","title":"My job","items":[{"number":"63","before":"Slow down a bit, 63.","after":"63 the cakes would pile"},
            {"number":"56","before":"born in 1956","after":"1956 was a year"}]}]}"#);
        assert_eq!(rows(&numbered[0]), ["63|未批改|||Slow down a bit,|the cakes would pile", "56|未批改|||born in 1956|1956 was a year"]);

        // The answers of a cloze stand in its option table. The part with only the passage
        // took it for a grammar exercise; the reading that saw the answers decides. A passage
        // nobody wrote on adds no exercise to the page.
        let table = page_materials(r#"{"materials":[{"type":"完形填空","title":"41. A. dread","items":[{"number":"41","first":"A","red":"勾"},{"number":"42","first":"B","red":"叉"}]},
            {"type":"阅读理解","title":"Now","items":[{"number":"1","first":"C","red":"勾"}]}]}"#).unwrap();
        let passage = blank(r#"{"materials":[{"type":"语法填空","title":"A walk","items":[{"number":"41","before":"my laptop with","after":"For me this"}]},
            {"type":"七选五","title":"Tips","items":[{"number":"36","before":"a quiet place.","after":"You may also"}]}]}"#);
        let whole = place(vec![vec![], table], vec![passage, vec![]]);
        assert_eq!(whole.iter().map(|m| m["type"].as_str().unwrap()).collect::<Vec<_>>(), ["完形填空", "阅读理解"]);
        assert_eq!(rows(&whole[0]), ["41|对|||my laptop with|For me this", "42|错||||"]);

        // Two passages of one type, each numbered from 1: the blanks of the second do not land
        // in the first, by name or, where the names differ, by the order both readings list them.
        let pair = page_materials(r#"{"materials":[{"type":"语法填空","title":"My trip","items":[{"number":"1","first":"went","red":"勾"},{"number":"2","first":"an","red":"叉"}]},
            {"type":"语法填空","title":"The lake","items":[{"number":"1","first":"saw","red":"叉"},{"number":"2","first":"the","red":"勾"}]}]}"#).unwrap();
        let both = blank(r#"{"materials":[{"type":"语法填空","title":"My trip","items":[{"number":"1","before":"Last year I","after":"to the sea","hint":"go"},{"number":"2","before":"It was","after":"exciting trip"}]},
            {"type":"语法填空","title":"lake was calm","items":[{"number":"1","before":"At dawn we","after":"the lake","hint":"see"},{"number":"2","before":"across","after":"water"},{"number":"3","before":"we felt","after":"and free","hint":"calm"}]}]}"#);
        let two = place(vec![pair.clone()], vec![both.clone()]);
        assert_eq!(rows(&two[0]), ["1|对||go|Last year I|to the sea", "2|错|||It was|exciting trip"]);
        assert_eq!(rows(&two[1]), ["1|错||see|At dawn we|the lake", "2|对|||across|water", "3|未批改||calm|we felt|and free"]);
        // In a part whose marks reading saw neither, nothing tells the two apart: no guess.
        let apart = place(vec![pair, vec![]], vec![vec![], vec![both[1].clone()]]);
        assert_eq!(rows(&apart[0]), ["1|对||||", "2|错||||"]);
        assert_eq!(rows(&apart[1]), ["1|错||||", "2|对||||"]);
        // A hint goes with the words it was read with, not onto another reading's.
        let other = blank(r#"{"materials":[{"type":"七选五","title":"Helping at the library","items":[{"number":"18","before":"care.","after":"","hint":"wrong"}]}]}"#);
        let kept = place(vec![marks], vec![gap(r#"{"number":"18","before":"patience and care.","after":"Join a Reading Club"}"#), other]);
        assert_eq!(rows(&kept[0])[0], "18|错|E||patience and care.|Join a Reading Club");
        assert!(BLANKS.contains("不做题") && BLANKS.contains("只抄") && BLANKS.contains("不要猜") && !PAGE.contains("before"));
    }

    // Tickets 875 and 877: the lower part of a page named the passage by the middle of a
    // sentence, the record listed one cloze as two exercises, and the planner gave the second
    // one a task of its own: the student was told about the same blanks twice.
    #[test]
    fn fs_ticket_118_one_printed_passage_read_in_parts_is_one_exercise() {
        let part = |rows: &str| page_materials(&format!(r#"{{"materials":[{rows}]}}"#)).unwrap();
        let exercise = |kind: &str, title: &str, rows: &[(u32, &str, &str, &str)]| {
            let rows: Vec<_> = rows.iter().map(|(n, first, red, last)| format!(r#"{{"number":"{n}","first":"{first}","red":"{red}","final":"{last}"}}"#)).collect();
            format!(r#"{{"type":"{kind}","title":"{title}","items":[{}]}}"#, rows.join(","))
        };
        let page = |parts: Vec<Vec<Value>>, text: &str| record(printed_once(joined(parts), text));
        let marks = |m: &Value| items(&m["items"]).iter().map(|i| format!("{}{}{}{}", i["number"].as_str().unwrap(), i["student"].as_str().unwrap(), i["mark"].as_str().unwrap(), i["correction"].as_str().unwrap())).collect::<Vec<_>>();

        // The two parts read the number under the student's writing differently.
        let gaps = "阅读下面短文，选出最佳选项。\nRainy days are not always dull. We often meet people who complain about every cloud, while others go outside. 36 Being ready matters.\nWhy is this hard? 37 Instead of waiting we may walk. 38\n39 When it pours we can read. 40 After all, rain stops.";
        let upper = part(&exercise("七选五", "Rainy days are not always", &[(37, "E", "无", ""), (39, "C", "无", ""), (40, "G", "划掉", "A")]));
        let lower = part(&exercise("七选五", "eople who complain about every", &[(36, "A", "改写", "D"), (37, "F", "改写", "G")]));
        let one = page(vec![upper.clone(), lower.clone()], gaps);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0]["material"], "Rainy days are not always");
        assert_eq!(marks(&one[0]), ["36A错D", "37F错G", "39C未批改", "40G错A"]);
        // The beginning of the passage names it, whichever of the two is listed first.
        let listed = part(&[exercise("七选五", "eople who complain about every", &[(36, "A", "改写", "D")]), exercise("七选五", "Rainy days are not always", &[(37, "", "无", ""), (39, "C", "无", "")])].join(","));
        assert_eq!(page(vec![listed], gaps)[0]["material"], "Rainy days are not always");
        // Without the page text nothing says that the two are one.
        assert_eq!(page(vec![upper, lower], "").len(), 2);

        // A column of answers in the margin has no numbers in print; counted from 1 they are
        // the answers of the cloze beside it.
        let cloze = "Like most quiet children, I loved the attic as a boy. Dark and dusty, it made me feel as if all the noise of the world had 41 at the door. 42 43 44 45";
        let table = part(&exercise("完形填空", "Like most quiet children", &[(41, "", "无", ""), (42, "A", "勾", ""), (43, "B", "叉", ""), (44, "", "无", ""), (45, "A", "勾", "")]));
        let column = part(&exercise("完形填空", "ark and dusty, it made me feel", &[(1, "C", "划掉", "B"), (2, "A", "无", ""), (3, "D", "无", ""), (4, "D", "斜线", "A"), (5, "A", "无", "")]));
        let one = page(vec![table.clone(), column.clone()], cloze);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0]["material"], "Like most quiet children");
        assert_eq!(marks(&one[0]), ["41C错B", "42A对", "43B错", "44D错A", "45A对"]);

        // Read as more answers than the passage has questions, the column says nothing.
        let long: Vec<_> = (1..=7).map(|n| (n, "C", "划掉", "B")).collect();
        let one = page(vec![table.clone(), part(&exercise("完形填空", "ark and dusty, it made me feel", &long))], cloze);
        assert_eq!((one.len(), marks(&one[0])), (1, vec!["41未批改".into(), "42A对".into(), "43B错".into(), "44未批改".into(), "45A对".into()]));

        // So does one whose answers are not those beside the questions: the lower half of a column
        // that began above the cut.
        let lower = part(&exercise("完形填空", "ark and dusty, it made me feel", &[(1, "C", "划掉", "B"), (2, "D", "无", ""), (3, "A", "无", ""), (5, "C", "无", "")]));
        assert_eq!(marks(&page(vec![table.clone(), lower], cloze)[0]), ["41未批改", "42A对", "43B错", "44未批改", "45A对"]);

        // The gaps of one passage named by three of its paragraphs.
        let three = part(&[exercise("七选五", "Perhaps the hardest piece of advice", &[(39, "B", "叉", "")]), exercise("七选五", "It is a familiar evening", &[(36, "A", "勾", ""), (37, "C", "叉", ""), (40, "D", "无", "")]),
            exercise("七选五", "Why does this happen", &[(38, "E", "勾", "")])].join(","));
        let one = page(vec![three.clone()], "");
        assert_eq!(page(vec![three.clone()], "It is a familiar evening. 36 We wait. 37 Why does this happen so often? 38 Perhaps the hardest piece of advice is this. 39 So 40 we go."), one);
        assert_eq!(page(vec![three], "Perhaps the hardest piece of advice is this. 39 It is a familiar evening. 36 We wait. 40 So 37 we go. Why does this happen so often? 38"), one);
        // Blanks of a cloze among another's: one passage, unless the text shows that one ended.
        let inner = part(&[exercise("完形填空", "It is a familiar evening", &[(41, "A", "勾", ""), (43, "B", "叉", "")]), exercise("完形填空", "Why does this happen so often", &[(42, "C", "勾", "")])].join(","));
        assert_eq!(page(vec![inner.clone()], "It is a familiar evening. 41 We wait. Why does this happen so often? 42 So 43 we go.").len(), 1);
        assert_eq!(page(vec![inner], "It is a familiar evening. 41 We wait. 43 So we go. Why does this happen so often? 42").len(), 2);
        assert_eq!(one.len(), 1);
        assert_eq!((one[0]["material"].as_str().unwrap(), marks(&one[0])), ("It is a familiar evening", vec!["36A对".into(), "37C错".into(), "38E对".into(), "39B错".into(), "40D未批改".into()]));

        // Two exercises in print stay two: the questions of the first, or a heading, stand
        // between their beginnings.
        let drills = |middle: &str| format!("My brother repairs old radios at home. {middle} The village market opens early on Sundays. 1 2 3");
        let first = exercise("语法填空", "My brother repairs old radios", &[(1, "is", "勾", ""), (2, "an", "叉", ""), (3, "to go", "勾", "")]);
        let second = exercise("语法填空", "The village market opens", &[(1, "was", "叉", ""), (2, "which", "勾", ""), (3, "made", "叉", "")]);
        // The last one: two columns read across, where nothing of the first stands between, but
        // the answers under the same numbers differ.
        for middle in ["He 1 (be) busy. It is 2 hour away. I want 3 (go).", "请用括号内单词的适当形式填空，每空一词。", ""] {
            assert_eq!(page(vec![part(&first), part(&second)], &drills(middle)).len(), 2, "{middle}");
        }
        // Reading passages whose numbers follow one another, and exercises of another type.
        let reading = part(&[exercise("阅读理解", "My brother repairs old radios", &[(21, "A", "勾", ""), (22, "B", "叉", "")]), exercise("阅读理解", "The village market opens", &[(24, "A", "勾", ""), (25, "B", "叉", "")])].join(","));
        assert_eq!(page(vec![reading.clone()], &drills("21. What does he do? 22. Why?")).len(), 2);
        assert_eq!(page(vec![reading], &drills("")).len(), 2);
        assert_eq!(page(vec![table, part(&exercise("语法填空", "ark and dusty, it made me feel", &[(1, "C", "划掉", "B")]))], cloze).len(), 2);
    }

    // Ticket 871: a reading page photographed sideways, the answers written at the ends of the
    // lines. Cut left to right, one part held the question numbers and the next the answers;
    // the page gave no question at all and only the other passage was explained.
    #[test]
    fn fs_ticket_117_a_wide_page_cut_across_its_lines_is_read_again_in_bands() {
        let numbers = r#"{"materials":[{"type":"阅读理解","title":"The little girl","items":[{"number":"24","first":"","red":"无"},{"number":"25","first":"","red":"无"}]}]}"#;
        let answers = r#"好的 {"materials":[{"type":"阅读理解","title":"was standing","items":[{"number":"","first":"B","red":"斜线","final":"C"},{"number":null,"first":"C","red":"斜线","final":"A"},{"number":"","first":"","red":"无"}]}]}"#;
        assert_eq!((stray_answers(numbers), stray_answers(answers), stray_answers("没有 JSON")), (0, 2, 0));
        let read = |reply: &str| page_materials(reply).unwrap();
        assert!(lines_cut(2, &[read(numbers), read(answers)]));
        // No question with an answer or a mark anywhere is reason enough, strays or not.
        assert!(lines_cut(0, &[read(numbers), vec![]]));
        assert!(lines_cut(0, &[]));
        // One question that has its answer, or its mark, is not; nor is a single stray row.
        let one = |row: &str| read(&format!(r#"{{"materials":[{{"type":"完形填空","title":"A walk","items":[{row}]}}]}}"#));
        assert!(!lines_cut(1, &[one(r#"{"number":"41","first":"A","red":"无"}"#)]));
        assert!(!lines_cut(0, &[one(r#"{"number":"41","first":"","red":"勾"}"#)]));
    }

    // AA-195: read whole and at the service's default sampling, the same page gave a different
    // list of wrong questions on most runs, and large ticks were read as slashes.
    #[test]
    fn fs_ticket_115_a_page_is_read_in_enlarged_parts_at_a_steady_temperature() {
        let part = |rows: &str| page_materials(&format!(r#"{{"materials":[{rows}]}}"#)).unwrap();
        let cloze = |title: &str, rows: &str| format!(r#"{{"type":"完形填空","title":"{title}","items":[{rows}]}}"#);
        // Questions 43 and 44 lie on the cut between the first two parts.
        let top = part(&cloze("At some point", r#"{"number":"41","first":"A","red":"勾"},{"number":"42","first":"D","red":"叉","final":""},{"number":"43","first":"","red":"无"},{"number":"44","first":"C","red":"勾"}"#));
        let middle = part(&format!("{},{}",
            cloze("", r#"{"number":"43","first":"C","red":"改写","final":"D"},{"number":"44","first":"C","red":"无"},{"number":"45","first":"B","red":"斜线"},{"number":"42","first":"D","red":"无","final":""}"#),
            r#"{"type":"阅读理解","title":"Now","items":[{"number":"1","first":"B","red":"勾"}]}"#));
        let bottom = part(r#"{"type":"阅读理解","title":"","items":[{"number":"2","first":"A","red":"划掉","final":"C"},{"number":"1","first":"","red":"叉"}]}"#);
        let record = merged(vec![top, middle, bottom]);
        let marks = |m: &Value| items(&m["items"]).iter().map(|i| format!("{}{}{}{}", i["number"].as_str().unwrap(), i["student"].as_str().unwrap(), i["mark"].as_str().unwrap(), i["correction"].as_str().unwrap())).collect::<Vec<_>>();
        assert_eq!(record.len(), 2);
        assert_eq!((&record[0]["type"], &record[0]["material"]), (&json!("完形填空"), &json!("At some point")));
        // Wrong in either part counts; a tick outweighs a part that saw no mark.
        assert_eq!(marks(&record[0]), ["41A对", "42D错", "43C错D", "44C对", "45B错"]);
        // The answer one part could not see comes from the other.
        assert_eq!(marks(&record[1]), ["1B错", "2A错C"]);
        assert!(merged(vec![vec![], vec![]]).is_empty());

        // Two passages numbered alike stay two exercises: in one reply, or met in different
        // parts with different answers under the same numbers.
        let reading = |title: &str, rows: &str| format!(r#"{{"type":"阅读理解","title":"{title}","items":[{rows}]}}"#);
        let first = reading("Passage one", r#"{"number":"1","first":"B","red":"勾"},{"number":"2","first":"C","red":"叉"}"#);
        let second = reading("Passage two", r#"{"number":"1","first":"D","red":"叉"},{"number":"2","first":"A","red":"勾"}"#);
        let apart = merged(vec![part(&first), part(&second)]);
        assert_eq!(apart.len(), 2);
        assert_eq!((marks(&apart[0]), marks(&apart[1])), (vec!["1B对".to_owned(), "2C错".to_owned()], vec!["1D错".to_owned(), "2A对".to_owned()]));
        assert_eq!(merged(vec![part(&format!("{first},{second}"))]).len(), 2);
        // The lower part cannot see where the passage starts and names it otherwise; the
        // numbers go on, so it is the same exercise.
        let rest = reading("41. A. distant", r#"{"number":"3","first":"A","red":"叉"}"#);
        let whole = merged(vec![part(&first), part(&rest)]);
        assert_eq!((whole.len(), marks(&whole[0])), (1, vec!["1B对".to_owned(), "2C错".to_owned(), "3A错".to_owned()]));
        // So is a part that begins one question further down and reads a scribbled answer
        // otherwise: question 2 is the same question, wrong in either reading.
        let lower = reading("", r#"{"number":"2","first":"D","red":"改写","final":"A"},{"number":"3","first":"A","red":"勾"}"#);
        let joined = merged(vec![part(&first), part(&lower)]);
        assert_eq!((joined.len(), marks(&joined[0])), (1, vec!["1B对".to_owned(), "2C错A".to_owned(), "3A对".to_owned()]));

        // The reading asks for the most likely answer, with thinking off.
        let settings = Settings { home: Default::default(), values: serde_json::from_str(include_str!("../settings_defaults.json")).unwrap() };
        let request = |effort, temperature| {
            let opts = probes::look_options(&settings, (Duration::ZERO, 1, "mark_page"), effort, temperature);
            serde_json::from_slice::<Value>(&crate::completion::prepare(&opts, &[]).unwrap().body).unwrap()
        };
        let steady = request(probes::STEADY.0, probes::STEADY.1);
        assert_eq!((&steady["temperature"], &steady["thinking"]["type"]), (&json!(0.0), &json!("disabled")));
        assert!(request("low", None).get("temperature").is_none());
        // The default reader is the answer model; a stored "u2" is one release's default, not a choice.
        let mut chosen = settings.values.clone();
        let reads = |values: &serde_json::Map<String, Value>| probes::reads_with_deepseek(&Settings { home: Default::default(), values: values.clone() });
        assert!(reads(&chosen));
        chosen.insert("mark_reader".into(), json!("u2"));
        assert!(reads(&chosen));
        chosen.insert("mark_reader".into(), json!("u2-flash"));
        assert!(!reads(&chosen));
        // Pictures only go to the official address; elsewhere U2-Flash stays in use.
        chosen.insert("mark_reader".into(), json!("deepseek"));
        chosen.insert("deepseek_base_url".into(), json!("https://example.invalid/v1"));
        assert!(!reads(&chosen));
    }
}

pub fn run_with(ocr:&mut PageOcr,q:&Value,enabled:bool,g:&Grader,deadline:Option<f64>,rt:&Path,models:&Path)->Value{
    let has_key=g.has_key;let warn=g.warn;
    let mut result = json!({"status":"DISABLED","note":"未开启","images":[]});
    if !enabled {
        return result;
    }
    let previous: HashMap<_, _> = items(&q["grading"]["images"])
        .iter()
        .filter_map(|r| Some((r["message_id"].as_i64()?, r)))
        .collect();
    let photos = selected(q, &previous, g.model);
    if photos.is_empty() {
        result["status"] = "NO_IMAGE".into();
        result["note"] = if items(&q["image_catalog"]).is_empty() {
            "没有图片"
        } else {
            "本题没有关联图片"
        }
        .into();
        return result;
    }
    let cache_only = Grader { has_key: false, ..*g };
    let (started, wall) = (Instant::now(), now());
    let index = AtomicUsize::new(0);
    let collect = |ocr: &mut PageOcr| {
        let mut out = Vec::new();
        loop {
            let idx = index.fetch_add(1, Ordering::Relaxed);
            let Some(&photo) = photos.get(idx) else { break };
            let old = photo["id"]
                .as_i64()
                .and_then(|id| previous.get(&id).copied())
                .unwrap_or(&Value::Null);
            let end = deadline.map(|stop| {
                started + Duration::from_secs_f64((window::for_page(photo, stop) - wall).max(0.))
            });
            if let Some(saved) = window::deferred(old, photo, now(), g.model) {
                out.push(saved);
                continue;
            }
            let grader = if idx < PAGE_LIMIT { g } else { &cache_only };
            let mut row = grader.one(ocr, photo, old, end);
            window::mark_retry(&mut row, now());
            out.push(row);
        }
        out
    };
    let mut records = thread::scope(|scope| {
        let threads = (1..photos.len().min(4))
            .map(|_| {
                scope.spawn(|| match PageOcr::open(rt, models) {
                    Ok(mut local) => collect(&mut local),
                    Err(e) => {
                        warn(&format!(
                            "额外看图线程初始化失败，由本轮其他线程继续读取原图：{e}"
                        ));
                        vec![]
                    }
                })
            })
            .collect::<Vec<_>>();
        let mut out = collect(ocr);
        for t in threads {
            out.extend(t.join().expect("看图线程异常退出"));
        }
        out
    });
    records.sort_by_key(|r| r["image"].as_i64().unwrap_or(0));
    let graded = records.iter().filter(|r| r["status"] == "GRADED").count();
    result["status"] = if graded == records.len() {
        "GRADED"
    } else if graded == 0 {
        "FAILED"
    } else {
        "PARTIAL"
    }
    .into();
    if records.iter().any(|r| truthy(&r["retry_budget_expired"])) {
        result["retry_budget_expired"] = true.into();
    }
    let (retry, expired) = window::fit(&mut records, &photos, deadline, now());
    if has_key && expired {
        result["retry_budget_expired"] = true.into();
    }
    result["images"] = records.into();
    if !has_key && graded == 0 {
        result["status"] = "MISSING_KEY".into();
        result["note"] = "没有配置看图模型的 Key，已保留各图已有记录".into();
        return result;
    }
    if has_key && let Some(delay) = retry {
        result["retry_seconds"] = delay.into();
    }
    result["note"] = checked_papers::headline(&result).into();
    result
}

#[test]
fn fs_ticket_100_late_photo_does_not_lose_its_place_to_completed_pages() {
    let photos = (1..=14)
        .map(|id| json!({"id":id,"question_id":41,"image_number":id}))
        .collect::<Vec<_>>();
    let q = json!({"id":41,"image_catalog":photos});
    let first = selected(&q, &HashMap::new(), "old-model");
    assert_eq!(first.len(), PAGE_LIMIT);
    let saved = json!({"status":"GRADED","question_id":41});
    let prev = (1..=12).map(|id| (id, &saved)).collect();
    let batch = selected(&q, &prev, "old-model");
    assert_eq!(batch.len(), 14);
    assert_eq!(batch[0]["id"], 13);
    assert_eq!(batch[1]["id"], 14);
    assert!(
        batch[PAGE_LIMIT..]
            .iter()
            .all(|p| p["id"].as_i64().unwrap() <= 12)
    );
    let exhausted = json!({"status":"FAILED","retryable":false,"question_id":41});
    let failures = (1..=12).map(|id| (id, &exhausted)).collect();
    let retry = selected(&q, &failures, "old-model");
    assert_eq!(retry[0]["id"], 13);
    assert_eq!(retry[1]["id"], 14);
}
