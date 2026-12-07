//! Concurrent page and close-up readings, using the worker's configured U2 transport.
use crate::{
    checked_papers::{extend, number, rows, text, truthy},
    detector::PageOcr,
    grade_inputs::{self, PROMPTS, Prepared},
    grading,
    photos::PhotoResult,
};
use image::{GrayImage, Rgb, RgbImage};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

pub type Ask<'a> =
    dyn Fn(&Value, Option<&str>, Option<Duration>, u32) -> PhotoResult<String> + Sync + 'a;
pub(crate) fn ordered<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let index = AtomicUsize::new(0);
    thread::scope(|scope| {
        let mut threads = Vec::new();
        for _ in 0..workers.min(items.len()) {
            threads.push(scope.spawn(|| {
                let mut out = Vec::new();
                loop {
                    let i = index.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = items.get(i) else { break };
                    out.push((i, work(job)));
                }
                out
            }));
        }
        let mut result: Vec<_> = threads
            .into_iter()
            .flat_map(|t| t.join().expect("image reading worker failed"))
            .collect();
        result.sort_by_key(|p| p.0);
        result.into_iter().map(|p| p.1).collect()
    })
}
pub(crate) fn ask_json(ask: &Ask, prompt: &str, url: &str) -> PhotoResult<Value> {
    let raw = ask(&grade_inputs::messages(prompt, url), None, None, 3)?;
    Ok(grading::response_json(&raw)?)
}
fn short(value: &Value) -> String {
    let raw = if value.is_string() {
        text(value).to_owned()
    } else if truthy(value) {
        value.to_string()
    } else {
        String::new()
    };
    raw.trim().chars().take(80).collect()
}
fn letters(s: &str) -> String {
    s.to_lowercase()
        .replace('ß', "ss")
        .chars()
        .filter(char::is_ascii_lowercase)
        .collect()
}
type Read = (String, String);
/// A close-up "word" with no letter or character in it (for example a lone "1" read off one
/// stroke of a large handwritten letter) is not a correction.
fn written(kind: String, answer: String) -> Read {
    if kind == "字" && !answer.chars().any(char::is_alphabetic) {
        ("其他".into(), String::new())
    } else {
        (kind, answer)
    }
}
fn mark(
    ask: &Ask,
    prep: &Prepared,
    image: &RgbImage,
    id: usize,
    paired: bool,
) -> PhotoResult<Read> {
    let (prompt, url) = prep.mark_view(image, id, paired)?;
    let value = ask_json(ask, &prompt, &url)?;
    let mut kind = short(&value["kind"]);
    let mut answer = short(&value["text"]);
    if paired && kind == "字" {
        let trimmed = answer.trim_matches([' ', '.']);
        if matches!(trimmed, "v" | "V" | "√" | "J" | "✓" | "L") {
            kind = "勾".into();
            answer.clear()
        } else if matches!(trimmed, "A" | "B" | "C" | "D" | "E" | "F" | "G") {
            answer = trimmed.into()
        } else if letters(&answer).len() == 1 && !matches!(letters(&answer).as_str(), "a" | "i") {
            kind = "其他".into();
            answer.clear()
        }
    }
    Ok(written(kind, answer))
}
struct Job {
    kind: &'static str,
    url: String,
    visible: HashSet<usize>,
}
fn red_look(ask: &Ask, prep: &Prepared, job: &Job) -> PhotoResult<Value> {
    if job.visible.is_empty() {
        return Ok(json!({"marks":[]}));
    }
    let mut prompt = text(&PROMPTS["RED"]).to_owned();
    prompt.push_str(grading::STUDENT_MARKS);
    let nearby: Vec<_> = prep
        .context
        .iter()
        .filter(|(k, _)| job.visible.contains(k))
        .map(|(k, t)| format!("R{k}：{t}"))
        .collect();
    if !nearby.is_empty() {
        prompt +=
            "\n以下为各框旁从原色图读到的题干。用题干和原图核实归属，缺失的数字不可自行补号。\n";
        prompt += &nearby.join("\n")
    }
    let mut best = None;
    for _ in 0..2 {
        let mut result = ask_json(ask, &prompt, &job.url)?;
        let filtered = grading::visible_marks(
            result["marks"].as_array().ok_or("U2_INVALID_MARKS")?,
            &job.visible,
        );
        let count = filtered
            .iter()
            .map(|m| text(&m["id"]))
            .collect::<HashSet<_>>()
            .len();
        result["marks"] = filtered.into();
        if best.as_ref().is_none_or(|(n, _)| count > *n) {
            best = Some((count, result))
        }
        if 5 * count >= 3 * job.visible.len() {
            break;
        }
    }
    Ok(best.ok_or("U2_INVALID_MARKS")?.1)
}
fn half(ask: &Ask, prep: &Prepared, job: &Job) -> PhotoResult<Value> {
    if job.kind == "RED" {
        return red_look(ask, prep, job);
    }
    let raw = ask(
        &grade_inputs::messages(&format!("{}\n{}", text(&PROMPTS[job.kind]), grading::STUDENT_MARKS), &job.url),
        None,
        None,
        3,
    )?;
    let parsed = grading::parse(&raw)?;
    Ok(if job.kind == "PLAIN" {
        grading::plain_marks(&parsed)
    } else {
        parsed
    })
}
fn settle(
    ask: &Ask,
    prep: &Prepared,
    image: &RgbImage,
    reads: &HashMap<usize, Read>,
    item: &Value,
) -> Option<Value> {
    let ids = rows(&item["ids"]);
    let mut found = Vec::new();
    for id in ids
        .iter()
        .filter_map(|v| v.as_u64().map(|n| n as usize))
        .filter(|i| (1..=prep.boxes.len()).contains(i))
    {
        if let Some(read) = reads.get(&id) {
            found.push(read.clone())
        } else {
            match mark(ask, prep, image, id, false) {
                Ok(v) => found.push(v),
                Err(e) => {
                    eprintln!("笔迹特写复读失败：{e}");
                    return None;
                }
            }
        }
    }
    let words: Vec<_> = found
        .iter()
        .filter(|(kind, t)| kind == "字" && !t.is_empty())
        .map(|(_, t)| t.as_str())
        .collect();
    if !words.is_empty() {
        let word = words.join(" ");
        let read = || -> PhotoResult<String> {
            let id = ids.first().and_then(Value::as_u64).ok_or("invalid mark")?;
            let result = ask_json(ask, text(&PROMPTS["HAND"]), &prep.hand_view(id as usize)?)?;
            Ok(short(&result["answer"]))
        };
        let answer = read().unwrap_or_else(|_| "?".into());
        if !answer.is_empty() && answer != "?" && letters(&answer) != letters(&word) {
            return Some(
                json!({"mark":"错","student":answer,"correction":word,"evidence":format!("特写：红笔写 {word}")}),
            );
        }
        return Some(
            json!({"mark":"错","student":"?","correction":word,"evidence":format!("特写：红笔写 {word}，学生原答案没看清")}),
        );
    }
    if found
        .iter()
        .any(|(k, _)| matches!(k.as_str(), "叉" | "划线"))
    {
        return Some(json!({"mark":"错","correction":"","evidence":"特写：红叉或红线划掉"}));
    }
    if !found.is_empty() && found.iter().all(|(k, _)| k == "勾") {
        return Some(json!({"mark":"对","correction":"","evidence":"特写：红勾"}));
    }
    None
}
fn words(ocr: &mut PageOcr, image: &RgbImage) -> PhotoResult<HashSet<String>> {
    let mut words = HashSet::new();
    for (_, line, _) in ocr.rows(image, true, false)? {
        let clean = plain(&line);
        let parts: Vec<_> = clean.split_whitespace().collect();
        words.extend(parts.iter().map(|s| s.to_string()));
        words.extend(parts.windows(2).map(|pair| pair.join(" ")));
    }
    Ok(words)
}
fn plain(s: &str) -> String {
    s.to_lowercase()
        .replace('ß', "ss")
        .split(|c: char| !c.is_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
// difflib's longest contiguous match, breaking ties by the first start in a, then in b.
// Both strings are ASCII words; the student correction is capped at 80 characters.
pub(crate) fn matched(a: &[u8], b: &[u8]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let mut prev = vec![0; b.len() + 1];
    let mut best = (0, 0, 0);
    for (i, &c) in a.iter().enumerate() {
        let mut next = vec![0; b.len() + 1];
        for (j, &other) in b.iter().enumerate() {
            if c == other {
                let len = prev[j] + 1;
                next[j + 1] = len;
                if len > best.2 {
                    best = (i + 1 - len, j + 1 - len, len)
                }
            }
        }
        prev = next;
    }
    let (i, j, len) = best;
    if len == 0 {
        0
    } else {
        len + matched(&a[..i], &b[..j]) + matched(&a[i + len..], &b[j + len..])
    }
}
pub fn check_corrections(
    ocr: &mut PageOcr,
    result: &mut Value,
    mask: &GrayImage,
    student: &RgbImage,
) -> PhotoResult<()> {
    let mut ink = None;
    let mut page = None;
    if let Some(groups) = result["materials"].as_array_mut() {
        for g in groups {
            let objective = matches!(text(&g["type"]), "完形填空" | "阅读理解" | "七选五");
            let Some(items) = g["items"].as_array_mut() else {
                continue;
            };
            for row in items {
                if row["mark"] != "错" {
                    continue;
                }
                let correction = text(&row["correction"]).to_owned();
                if objective
                    && correction
                        .chars()
                        .any(|c| ('\u{3400}'..='\u{9fff}').contains(&c))
                {
                    extend(
                        row,
                        &json!({"mark":"看不清","correction":"","evidence":"未读到本题的手写订正选项"}),
                    );
                    continue;
                }
                if letters(&correction).len() < 5 {
                    continue;
                }
                if ink.is_none() {
                    let only = RgbImage::from_fn(mask.width(), mask.height(), |x, y| {
                        Rgb([if mask.get_pixel(x, y)[0] != 0 {
                            30
                        } else {
                            255
                        }; 3])
                    });
                    ink = Some(words(ocr, &only)?)
                }
                let word = plain(&correction);
                if ink.as_ref().unwrap().iter().any(|s| {
                    s == &word
                        || 8 * matched(s.as_bytes(), word.as_bytes()) >= 3 * (s.len() + word.len())
                }) {
                    continue;
                }
                if page.is_none() {
                    page = Some(words(ocr, student)?)
                }
                if page.as_ref().unwrap().contains(&word) {
                    extend(
                        row,
                        &json!({"mark":"看不清","correction":"","evidence":format!("“{correction}”是印刷的字，不是红笔订正")}),
                    )
                }
            }
        }
    }
    Ok(())
}
pub fn read_looks(
    ocr: &mut PageOcr,
    image: &RgbImage,
    prep: &Prepared,
    ask: &Ask,
) -> PhotoResult<Value> {
    let mut jobs = Vec::new();
    for url in grade_inputs::halves(&prep.student)? {
        jobs.push(Job {
            kind: "STUDENT",
            url,
            visible: HashSet::new(),
        })
    }
    let has_red = !prep.boxes.is_empty();
    if has_red {
        let height = image.height() as i32;
        let overlap = (f64::from(height) * 0.08) as i32;
        for (i, url) in grade_inputs::halves(&grade_inputs::labelled(&prep.red, &prep.boxes))?
            .into_iter()
            .enumerate()
        {
            let visible = prep
                .boxes
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    if i == 0 {
                        b[1] < height / 2 + overlap
                    } else {
                        b[3] >= height / 2 - overlap
                    }
                })
                .map(|(i, _)| i + 1)
                .collect();
            jobs.push(Job {
                kind: "RED",
                url,
                visible,
            })
        }
    } else {
        for url in grade_inputs::halves(image)? {
            jobs.push(Job {
                kind: "PLAIN",
                url,
                visible: HashSet::new(),
            })
        }
    }
    let (looks, reads) = thread::scope(|scope| {
        let ids = (1..=prep.boxes.len()).collect::<Vec<_>>();
        let runs = scope.spawn(|| {
            ordered(&jobs, 4, |job| half(ask, prep, job))
                .into_iter()
                .collect::<PhotoResult<Vec<Value>>>()
        });
        let reads = ordered(&ids, 8, |&id| match mark(ask, prep, image, id, true) {
            Ok(v) => Some((id, v)),
            Err(e) => {
                eprintln!("单个彩笔特写未读到：{e}");
                None
            }
        })
        .into_iter()
        .flatten()
        .collect::<HashMap<_, _>>();
        (runs.join().expect("half-page reading worker failed"), reads)
    });
    let mut looks = looks?;
    let student_marks = grading::student_marks(&looks);
    let mut unprinted = Vec::new();
    if has_red {
        let (student, red) = looks.split_at_mut(2);
        if !prep.frame.is_empty() {
            let ns: HashSet<_> = student
                .iter()
                .flat_map(|p| rows(&p["materials"]))
                .flat_map(|g| rows(&g["items"]))
                .map(number)
                .collect();
            for v in red.iter_mut() {
                if let Some(marks) = v["marks"].as_array_mut() {
                    marks.retain(|r| ns.contains(&number(r)))
                }
            }
        }
        grading::resolve_mark_numbers(red, student, &reads);
        for r in red.iter_mut() {
            *r = grading::red_items(r);
            grading::apply_marks(r, &reads)
        }
        unprinted = grading::unprinted_numbers(red, student, &prep.boxes, &prep.lines);
    }
    let pen = if has_red {
        format!("{}笔", prep.marks.colour)
    } else {
        "铅笔或黑笔".into()
    };
    let halves = [0, 1].map(|i| grading::combine(&looks[i], &looks[i + 2], &pen));
    let mut result = grading::merge(&halves);
    result["student_marks"] = json!(student_marks);
    if has_red {
        let todo: Vec<_> = rows(&result["materials"])
            .iter()
            .enumerate()
            .flat_map(|(g, m)| {
                rows(&m["items"])
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| {
                        r["mark"] == "看不清"
                            && truthy(&r["ids"])
                            && !truthy(&r["original_uncertain"])
                    })
                    .map(move |(i, r)| (g, i, r.clone()))
            })
            .collect();
        for (g, i, v) in ordered(&todo, 6, |(g, i, r)| {
            (*g, *i, settle(ask, prep, image, &reads, r))
        }) {
            if let Some(v) = v {
                extend(&mut result["materials"][g]["items"][i], &v)
            }
        }
        check_corrections(ocr, &mut result, &prep.marks.mask, &prep.student)?;
        for w in unprinted {
            crate::grade_page::add_warning(&mut result, &w);
        }
    }
    result["looks"] = looks.into();
    result["red_marks"] = prep.boxes.len().into();
    result["reading_frame_checked"] = true.into();
    if let Some(desk) = &prep.desk {
        result["desk_ink"] = desk.to_record()
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::written;

    #[test]
    fn fs_vision_014_a_lone_digit_off_one_stroke_is_not_a_correction() {
        let read = |k: &str, t: &str| written(k.into(), t.into());
        assert_eq!(read("字", "1"), ("其他".into(), String::new()));
        assert_eq!(read("字", "|"), ("其他".into(), String::new()));
        assert_eq!(read("字", "D"), ("字".into(), "D".into()));
        assert_eq!(read("字", "where"), ("字".into(), "where".into()));
        assert_eq!(read("字", "释义"), ("字".into(), "释义".into()));
        assert_eq!(read("勾", ""), ("勾".into(), String::new()));
    }
}
