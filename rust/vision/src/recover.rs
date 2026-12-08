//! Reread missing printed questions from the correct original and corroborate unclear locations.
use crate::{
    checked_papers::{page_digest, rows, text, truthy},
    detector::PageOcr,
    grade_inputs::{self, PROMPTS},
    grade_read::{Ask, ordered},
    grading,
    photos::{self, PhotoResult},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};
// Observed figure rereads completed within 125s including other work.
// Cap each request at 150s and allow at most two attempts.
const FIGURE_TIMEOUT: Duration = Duration::from_secs(150);
const FIGURE_ATTEMPTS: u32 = 2;
static OPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([A-G])\s*[.．、]").unwrap());
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s第题]|练习").unwrap());
static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z]+").unwrap());
static PRINTED: LazyLock<Regex> = LazyLock::new(|| Regex::new("[A-Za-z]{2,}").unwrap());
static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        "^(?:题干(?:开头|末尾)?|[A-G]选项(?:开头|末尾)?|空[前后]的词|括号里的提示词|空所在的原句)$",
    )
    .unwrap()
});
static GRID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?:答题|答案)区域内作答|超出黑色边框.{0,10}无效").unwrap());
static SECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"语法填空|单词拼写|词汇拼写|第[一二三四五六七八九十]+部分\s*写作").unwrap()
});
static CELL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([1-9]\d{0,2})[.．]").unwrap());
static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z]+(?:['’-][A-Za-z]+)*(?:\s+[A-Za-z]+(?:['’-][A-Za-z]+)*){0,2}$").unwrap()
});
fn value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v if !truthy(v) => String::new(),
        v => v.to_string(),
    }
}
fn template(raw: &str, fields: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut s = raw;
    while let Some(pos) = s.find(['{', '}']) {
        out += &s[..pos];
        s = &s[pos..];
        if s.starts_with("{{") || s.starts_with("}}") {
            out.push(s.as_bytes()[0] as char);
            s = &s[2..];
            continue;
        }
        if let Some(end) = s.find('}')
            && let Some((_, v)) = fields.iter().find(|(k, _)| *k == &s[1..end])
        {
            out += v;
            s = &s[end + 1..]
        } else {
            out.push(s.as_bytes()[0] as char);
            s = &s[1..]
        }
    }
    out += s;
    out
}
fn send(
    ask: &Ask,
    instruction: &str,
    url: &str,
    direction: &str,
    key: &str,
) -> PhotoResult<Vec<Value>> {
    let mut messages = grade_inputs::messages(instruction, url);
    messages[1]["content"][1]["text"] = direction.into();
    let raw = ask(&messages, None, Some(FIGURE_TIMEOUT), FIGURE_ATTEMPTS)?;
    let decoded = grading::response_json(&raw)?;
    Ok(rows(&decoded[key]).to_vec())
}
fn upright(ocr: &mut PageOcr, path: &Path) -> PhotoResult<image::RgbImage> {
    let original = photos::load(path)?;
    let (_, up) = ocr.upright(&original)?;
    Ok(photos::thumbnail(&up, 2048))
}
pub fn original_url(path: &Path) -> PhotoResult<String> {
    let raw = fs::read(path)?;
    let format = image::guess_format(&raw)?;
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&raw), format);
    reader.into_dimensions()?;
    let (mime, bytes) = match format {
        image::ImageFormat::Jpeg => ("image/jpeg", raw),
        image::ImageFormat::Png => ("image/png", raw),
        image::ImageFormat::WebP => ("image/webp", raw),
        _ => (
            "image/png",
            crate::clean_png::rgb_png(&photos::decode(&raw)?)?,
        ),
    };
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}
fn unique_files(paths: &[PathBuf]) -> Vec<&PathBuf> {
    let mut seen = HashSet::new();
    paths
        .iter()
        .filter(|p| p.is_file() && seen.insert(*p))
        .collect()
}
fn collect_items(
    found: &mut Map<String, Value>,
    disputed: &mut HashSet<String>,
    responses: &[Value],
    wanted: &[String],
    shared: bool,
) {
    for item in responses {
        let n = NUMBER.replace_all(&value(&item["number"]), "").into_owned();
        let tmp = value(&item["stem"]);
        let stem = tmp.trim();
        let tmp = value(&item["options"]);
        let options = tmp.trim();
        let labels = OPT
            .captures_iter(options)
            .filter(|c| {
                !options[..c.get(0).unwrap().start()]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphabetic())
            })
            .map(|m| m[1].chars().next().unwrap())
            .collect::<String>();
        if !wanted.contains(&n)
            || disputed.contains(&n)
            || stem.is_empty()
            || !(labels == "ABCDEFG" || (!shared && labels == "ABCD"))
            || item["readable"] == false
            || item["readable"] == 0
            || matches!(text(&item["readable"]), "false" | "False")
        {
            continue;
        }
        let words = |s: &str| {
            WORDS
                .find_iter(&s.to_lowercase())
                .map(|m| m.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        if found
            .get(&n)
            .is_some_and(|old| words(text(&old["options"])) != words(options))
        {
            disputed.insert(n.clone());
            found.shift_remove(&n);
        } else {
            found.insert(n, json!({"stem":stem,"options":options}));
        }
    }
}
pub fn read_items(
    ocr: &mut PageOcr,
    paths: &[PathBuf],
    numbers: &[String],
    material: &str,
    shared: bool,
    ask: &Ask,
) -> PhotoResult<Value> {
    let mut found = Map::new();
    let mut disputed = HashSet::new();
    let mut wanted = Vec::new();
    for n in numbers {
        if !wanted.contains(n) {
            wanted.push(n.clone())
        }
    }
    let name = if material.is_empty() {
        String::new()
    } else {
        format!("《{material}》这一份的")
    };
    let look = |url: &str, ns: &[String]| {
        send(
            ask,
            &template(
                text(&PROMPTS["ITEMS"]),
                &[("material", &name), ("numbers", &ns.join("、"))],
            ),
            url,
            "按要求只输出 JSON。",
            "items",
        )
    };
    let files = unique_files(paths);
    let mut halves = Vec::new();
    for path in &files {
        halves.extend(grade_inputs::halves(&upright(ocr, path)?)?)
    }
    for response in ordered(&halves, 4, |url| look(url, &wanted)) {
        collect_items(&mut found, &mut disputed, &response?, &wanted, shared)
    }
    let missing: Vec<_> = wanted
        .iter()
        .filter(|n| !found.contains_key(*n))
        .cloned()
        .collect();
    if !missing.is_empty() {
        disputed.clear();
        let mut full = Vec::new();
        for path in files {
            full.push(grade_inputs::url(&upright(ocr, path)?, 92, 1.)?)
        }
        for response in ordered(&full, 4, |url| look(url, &missing)) {
            collect_items(&mut found, &mut disputed, &response?, &missing, shared)
        }
    }
    Ok(found.into())
}
fn grid(raw: &str, kind: &str) -> HashSet<String> {
    let mut nums = HashSet::new();
    if !GRID.is_match(raw) {
        return nums;
    }
    let headings: Vec<_> = SECTION.find_iter(raw).collect();
    for (k, h) in headings.iter().enumerate() {
        if h.as_str().replace("词汇拼写", "单词拼写") != kind {
            continue;
        }
        let body = &raw[h.end()..headings.get(k + 1).map(|m| m.start()).unwrap_or(raw.len())];
        for line in body.lines() {
            let slots: Vec<_> = CELL
                .captures_iter(line)
                .filter(|m| {
                    !line[..m.get(0).unwrap().start()]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_numeric)
                })
                .collect();
            let mut run = Vec::new();
            for (i, m) in slots.iter().enumerate() {
                let cell = line[m.get(0).unwrap().end()
                    ..slots
                        .get(i + 1)
                        .map(|m| m.get(0).unwrap().start())
                        .unwrap_or(line.len())]
                    .trim();
                let Ok(n) = m[1].parse::<i64>() else {
                    run.clear();
                    continue;
                };
                if !ENTRY.is_match(cell) {
                    run.clear();
                    continue;
                }
                if run.last().is_some_and(|prev| n != prev + 1) {
                    run.clear()
                }
                run.push(n);
                if run.len() >= 3 {
                    nums.extend(run[run.len() - 3..].iter().map(i64::to_string))
                }
            }
        }
    }
    nums
}
pub fn known_print(
    verified: &Value,
    transcripts: &Value,
    page: &Value,
    wanted: &[String],
    unit: &str,
) -> Map<String, Value> {
    let digest = page_digest(page);
    let mut known = Map::new();
    if unit != "题" {
        let audited = rows(transcripts).iter().find(|e| e["photo"] == digest);
        for kind in ["单词拼写", "语法填空"] {
            let span = audited.map(|p| &p["grids"][kind]);
            let nums: HashSet<_> = match span.filter(|v| v.as_array().is_some_and(|a| a.len() == 2))
            {
                Some(v) => (v[0].as_i64().unwrap_or(0)..=v[1].as_i64().unwrap_or(-1))
                    .map(|n| n.to_string())
                    .collect(),
                None => grid(text(&page["text"]), kind),
            };
            for n in wanted.iter().filter(|n| nums.contains(*n)) {
                known.insert(n.clone(), "只有答题卡".into());
            }
        }
    }
    if let Some(map) = verified["unreadable_print"][&digest][unit].as_object() {
        for (n, reason) in map {
            if wanted.contains(n) {
                known.insert(n.clone(), reason.clone());
            }
        }
    }
    known
}
fn collect_blank(
    readings: &mut Map<String, Value>,
    visible: &mut HashSet<String>,
    mut blocked: Option<&mut Map<String, Value>>,
    responses: &[Value],
    wanted: &[String],
    reading: bool,
) {
    for blank in responses {
        let n = value(&blank["number"])
            .chars()
            .filter(|c| c.is_numeric())
            .collect::<String>();
        if !wanted.contains(&n) {
            continue;
        }
        let bracketed = !reading
            && n.parse::<i64>().is_ok_and(|i| {
                value(&blank["neighbor_before"]).trim() == (i - 1).to_string()
                    && value(&blank["neighbor_after"]).trim() == (i + 1).to_string()
            });
        if blank["number_visible"] != true && !bracketed {
            continue;
        }
        let tmp = value(&blank["sentence"]);
        let sentence = tmp.trim();
        if blank["readable"] == true {
            if blocked.is_some() {
                visible.insert(n.clone());
            }
            if !sentence.is_empty()
                && (reading || (sentence.contains("____") && PRINTED.is_match(sentence)))
            {
                readings.entry(n).or_insert_with(||json!({"sentence":if reading{sentence.into()}else{sentence.chars().take(400).collect::<String>()},"hint":value(&blank["hint"]).trim().chars().take(40).collect::<String>()}));
            }
        } else if blank["readable"] == false
            && let Some(map) = blocked.as_mut()
        {
            let location = value(&blank["location"]).replace(' ', "");
            if !LOCATION.is_match(&location) {
                continue;
            }
            let reason = match text(&blank["cause"]) {
                "只有答题卡" => "只有答题卡".into(),
                "模糊" => format!("{location}有点糊"),
                "遮挡" => format!("{location}被挡住了"),
                "反光" => format!("{location}那儿反光，看不清字"),
                "没拍全" => format!("{location}没拍全"),
                _ => continue,
            };
            map.insert(n, reason.into());
        }
    }
}
pub struct Recovery<'a> {
    pub paths: &'a [PathBuf],
    pub numbers: &'a [String],
    pub material: &'a str,
    pub unit: &'a str,
    pub full_page_only: bool,
    pub pages: &'a [Value],
    pub thumbs_dir: &'a Path,
    pub verified: &'a Value,
    pub transcripts: &'a Value,
}
pub fn recover_blanks(ocr: &mut PageOcr, job: &Recovery, ask: &Ask) -> PhotoResult<(Value, Value)> {
    recover_blanks_with(job, ask, |path| upright(ocr, path))
}

fn recover_blanks_with(
    job: &Recovery,
    ask: &Ask,
    mut load_upright: impl FnMut(&Path) -> PhotoResult<image::RgbImage>,
) -> PhotoResult<(Value, Value)> {
    let reading = job.unit == "题";
    let thumbs = job
        .thumbs_dir
        .canonicalize()
        .unwrap_or_else(|_| job.thumbs_dir.to_owned());
    let files = unique_files(job.paths)
        .into_iter()
        .filter(|p| {
            !p.canonicalize()
                .unwrap_or_else(|_| (*p).clone())
                .starts_with(&thumbs)
        })
        .collect::<Vec<_>>();
    let mut all = !files.is_empty() && job.paths.iter().all(|p| files.contains(&p));
    let mut checked = Vec::new();
    let mut ns = Vec::new();
    for p in &files {
        let default = json!({"image_path":p});
        let page = job
            .pages
            .iter()
            .find(|v| Path::new(text(&v["image_path"])) == p.as_path())
            .unwrap_or(&default);
        let known = known_print(job.verified, job.transcripts, page, job.numbers, job.unit);
        ns.push(
            job.numbers
                .iter()
                .filter(|n| !known.contains_key(*n))
                .cloned()
                .collect::<Vec<_>>(),
        );
        checked.push(known)
    }
    let mut readings = Map::new();
    let mut hidden = Map::new();
    let mut visible = HashSet::new();
    let look = |url: &str, wanted: &[String], full: bool, review: bool| {
        let name = if job.material.is_empty() {
            String::new()
        } else {
            format!("《{}》这一篇的", job.material)
        };
        let mut prompt = template(
            text(
                &PROMPTS[if reading {
                    "READING_RECOVER"
                } else {
                    "RECOVER"
                }],
            ),
            &[
                ("material", &name),
                ("numbers", &wanted.join("、")),
                ("unit", job.unit),
                ("where", "这个空所在的整句印刷文字"),
            ],
        );
        prompt += "\n只抄有印刷题号及实际印刷内容的题，不要根据答题栏手写词、常识或熟悉的原题补字。选项到纸边或画面边缘被截断，就算能猜出结尾也要写 false。只有手写答案的横排答题格里没有原题句子，不能给出 sentence。";
        if review {
            prompt += "\n请独立复查这些题。把字和照片边缘、笔迹或水印的交界看仔细：透过水印、笔画仍能读出的，照抄可见原文。确有印刷文字缺失才给出具体位置和原因，不能凭上一道题或没看到手写答案推断。"
        }
        let direction = if full {
            "这是学生发来的完整原图。只判断印刷内容，忽略学生选择或订正的笔迹。原图上确实看不清印刷字、且能指出位置时，才写 readable=false，另给出 location 和 cause。location 写题干、题干开头、题干末尾、某个选项（例如 D选项末尾）、空前的词、空后的词、括号里的提示词或空所在的原句。cause 只填 模糊、遮挡、反光 或 没拍全。若清楚看到本题在答题卡上只有答题横线，没有印刷题干，cause 单独填 只有答题卡。页上没找到题、原因不确定或看不清的只是手写字时，不填这两个字段。"
        } else {
            "按要求只输出 JSON。"
        };
        send(ask, &prompt, url, direction, "blanks")
    };
    if !reading && !job.full_page_only {
        let mut crops = Vec::new();
        for (i, p) in files.iter().enumerate() {
            if !ns[i].is_empty() {
                for u in grade_inputs::halves(&load_upright(p)?)? {
                    crops.push((i, u));
                }
            }
        }
        let obs = ordered(&crops, 4, |(i, url)| look(url, &ns[*i], false, false));
        for ((i, _), r) in crops.iter().zip(obs) {
            collect_blank(&mut readings, &mut visible, None, &r?, &ns[*i], reading)
        }
    }
    let missing = job
        .numbers
        .iter()
        .filter(|n| !readings.contains_key(*n))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let full = ns
            .iter()
            .map(|ns| {
                missing
                    .iter()
                    .filter(|n| ns.contains(n))
                    .map(|n| (*n).clone())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let page = |i: usize, wanted: &[String], review: bool| -> Option<Vec<Value>> {
            if wanted.is_empty() {
                return Some(vec![]);
            }
            original_url(files[i])
                .and_then(|url| look(&url, wanted, true, review))
                .map_err(|e| eprintln!("U2 整页复读未完成：{e}"))
                .ok()
        };
        let jobs = (0..files.len()).collect::<Vec<_>>();
        let mut candidates = Vec::new();
        for (i, r) in ordered(&jobs, 4, |&i| page(i, &full[i], false))
            .into_iter()
            .enumerate()
        {
            if let Some(r) = r {
                let mut blocked = Map::new();
                collect_blank(
                    &mut readings,
                    &mut visible,
                    Some(&mut blocked),
                    &r,
                    &full[i],
                    reading,
                );
                candidates.push((i, blocked))
            } else {
                all = false
            }
        }
        if all {
            let valid = |n: &str, spot: &Value| {
                checked
                    .iter()
                    .chain(candidates.iter().map(|(_, m)| m))
                    .filter_map(|v| v.get(n))
                    .filter(|v| *v != "只有答题卡")
                    .all(|v| v == spot)
            };
            for m in &checked {
                for (n, spot) in m {
                    if missing.contains(&n) && valid(n, spot) {
                        hidden.insert(n.clone(), spot.clone());
                    }
                }
            }
            for (i, first) in &candidates {
                let pending = first
                    .iter()
                    .filter(|(n, spot)| {
                        !readings.contains_key(*n) && !visible.contains(*n) && valid(n, spot)
                    })
                    .map(|(n, _)| n.clone())
                    .collect::<Vec<_>>();
                if pending.is_empty() {
                    continue;
                }
                let mut second = Map::new();
                let obs = page(*i, &pending, true).unwrap_or_default();
                collect_blank(
                    &mut readings,
                    &mut visible,
                    Some(&mut second),
                    &obs,
                    &pending,
                    reading,
                );
                for n in pending {
                    if second.get(&n) == first.get(&n) {
                        hidden.insert(n.clone(), first[&n].clone());
                    }
                }
            }
        }
    }
    hidden.retain(|n, _| !readings.contains_key(n) && !visible.contains(n));
    Ok((readings.into(), if all { hidden.into() } else { json!({}) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn fs_vision_038_recovery_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("page.png");
        image::RgbImage::from_pixel(40, 40, image::Rgb([255; 3]))
            .save(&path)
            .unwrap();
        let thumbs = dir.path().join("thumbs");
        let job = Recovery {
            paths: &[path],
            numbers: &["1".into()],
            material: "",
            unit: "题",
            full_page_only: true,
            pages: &[],
            thumbs_dir: &thumbs,
            verified: &Value::Null,
            transcripts: &Value::Null,
        };
        // The transport owns its retries. Failed first/second reads cannot
        // establish that the print is hidden.
        for fail_at in [1, 2] {
            let calls = Mutex::new(Vec::new());
            let ask = |_: &Value, _: Option<&str>, timeout, attempts| {
                let mut calls = calls.lock().unwrap();
                calls.push((timeout, attempts));
                if calls.len() >= fail_at {
                    return Err(
                        std::io::Error::new(std::io::ErrorKind::TimedOut, "figure timeout").into(),
                    );
                }
                Ok(json!({"blanks":[{"number":"1","number_visible":true,
                    "readable":false,"location":"题干","cause":"模糊"}]}).to_string())
            };
            let (readings, hidden) =
                recover_blanks_with(&job, &ask, |_| unreachable!()).unwrap();
            assert_eq!(readings, json!({}));
            assert_eq!(hidden, json!({}));
            assert_eq!(
                calls.into_inner().unwrap(),
                vec![(Some(Duration::from_secs(150)), 2); fail_at]
            );
        }
        // A separate page's timeout must leave successful readings intact,
        // and must not cause another request to that failed page.
        let other = dir.path().join("other.png");
        image::RgbImage::from_pixel(40, 40, image::Rgb([200; 3]))
            .save(&other)
            .unwrap();
        let paths = [job.paths[0].clone(), other];
        let job = Recovery { paths: &paths, ..job };
        let calls = Mutex::new(Vec::new());
        let ask = |_: &Value, _: Option<&str>, timeout, attempts| {
            let mut calls = calls.lock().unwrap();
            calls.push((timeout, attempts));
            if calls.len() != 1 {
                return Err(
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "figure timeout").into(),
                );
            }
            Ok(json!({"blanks":[{"number":"1","number_visible":true,
                "readable":true,"sentence":"Which way leads home?"}]}).to_string())
        };
        let (readings, hidden) = recover_blanks_with(&job, &ask, |_| unreachable!()).unwrap();
        assert_eq!(readings["1"]["sentence"], "Which way leads home?");
        assert_eq!(hidden, json!({}));
        assert_eq!(
            calls.into_inner().unwrap(),
            vec![(Some(Duration::from_secs(150)), 2); paths.len()]
        );
    }
}
