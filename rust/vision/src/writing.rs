//! Resolve each writing task to the corresponding region of the photographed sheet.
use crate::{
    checked_papers::{rows, text, truthy},
    detector::{PageOcr, Row},
    paper, photo_url,
    photos::{self, PhotoResult},
};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::Path,
    sync::LazyLock,
};
pub const KINDS: [&str; 3] = ["应用文", "读后续写", "作文其他"];
pub mod binding;
pub mod followup;
pub mod content;
pub mod genre;
pub mod same;
static PROMPT: LazyLock<String> =
    LazyLock::new(|| include_str!("../native/writing-inventory.txt").replace("\r\n", "\n"));
static FIRST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"第\s*[一1]\s*节").unwrap());
static SECOND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"第\s*[二2]\s*节").unwrap());
static APP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"假[定设如]|应用文|投稿|写一封|征文|你校|发言稿").unwrap());
static CONT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"续\s*写|所给.{0,8}段落开头").unwrap());
static INTERLEAVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\u4e00-\u9fff][^\n]{0,12}?\s+(?:[A-Za-z’'-]+[ ,]+){3}[A-Za-z]+").unwrap()
});
static ENGLISH: LazyLock<Regex> = LazyLock::new(|| Regex::new("[A-Za-z]+").unwrap());
static CONT_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)续写词数|续写.{0,5}150|Paragraph\s*1").unwrap());
static START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:第[一二三四五六1-6]+部分\s*)?写作\s*[（(]").unwrap());
static SECOND_HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new("第[二2]节").unwrap());
static ADDRESSEE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?i:Dear)\s+(?:(?:Mr|Ms|Mrs|Dr|Miss)\.?\s+)?([A-Z][a-zA-Z'’-]{1,20}(?:\s+[A-Z][a-zA-Z'’-]{1,20}){0,2})").unwrap()
});
pub fn spaced_json(value: &Value) -> String {
    match value {
        Value::Array(v) => format!(
            "[{}]",
            v.iter().map(spaced_json).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(v) => format!(
            "{{{}}}",
            v.iter()
                .map(|(k, v)| format!("{}: {}", serde_json::to_string(k).unwrap(), spaced_json(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}
pub fn shared_sections(raw: &str) -> Option<[usize; 2]> {
    let (a, b) = (FIRST.find(raw)?.start(), SECOND.find(raw)?.start());
    (a < b && APP.is_match(&raw[a..b]) && CONT.is_match(&raw[b..])).then_some([a, b])
}
fn interleaved(raw: &str) -> bool {
    shared_sections(raw).is_some_and(|[a, b]| INTERLEAVE.find_iter(&raw[a..b]).nth(1).is_some())
}
fn columns_ocr(lines: &[Row], width: i32) -> Option<[String; 2]> {
    let rows: Vec<_> = lines.iter().filter(|(_, _, s)| *s >= 0.7).collect();
    let head = |regex: &Regex| {
        rows.iter()
            .find(|(_, s, _)| regex.find(s.trim()).is_some_and(|m| m.start() == 0))
            .map(|r| r.0)
    };
    let (a, b) = (head(&FIRST)?, head(&SECOND)?);
    if a[1] >= b[1] {
        return None;
    }
    let cross = |x: i32| rows.iter().filter(|(b, _, _)| b[0] < x && x < b[2]).count();
    let split = ((a[2].max(b[2]) + 1).max(width / 3)..2 * width / 3)
        .min_by_key(|&x| (cross(x), (2 * x - width).abs()))?;
    if cross(split) > 1 {
        return None;
    }
    let (left, right): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(|(p, _, _)| p[0] + p[2] < 2 * split);
    if right
        .iter()
        .filter(|(p, t, _)| p[1] < b[1] && ENGLISH.find_iter(t).count() >= 4)
        .count()
        < 4
    {
        return None;
    }
    let render = |lines: &[&Row]| {
        paper::lines(lines)
            .into_iter()
            .map(|(_, s)| s)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let (left, right) = (render(&left), render(&right));
    let [start, middle] = shared_sections(&left)?;
    CONT_LINE.is_match(&right).then(|| {
        [
            left[start..middle].to_owned(),
            format!("{}\n{right}", &left[middle..]),
        ]
    })
}
pub fn column_sections(ocr:&mut PageOcr,page:&Value)->PhotoResult<Option<[String;2]>> {
    if !interleaved(text(&page["text"])) || text(&page["image_path"]).is_empty(){return Ok(None)}
    let image =
        photos::thumbnail(&photos::load(Path::new(text(&page["image_path"])))?, 2200);
    if let Some(cols) = columns_ocr(&ocr.rows(&image, true, false)?, image.width() as i32) {
        return Ok(Some(cols));
    }
    let (_, up) = ocr.upright(&image)?;
    Ok(columns_ocr(&ocr.rows(&up, true, false)?, up.width() as i32))
}

/// A photographed answer sheet can place the application essay and the
/// continuation side by side. Read the physical continuation column, including
/// both paragraphs, so an OCR line from the other essay cannot be marked wrong.
pub fn continuation_draft(ocr: &mut PageOcr, page: &Value) -> PhotoResult<Option<String>> {
    let raw = text(&page["text"]);
    let path = text(&page["image_path"]);
    if path.is_empty() || !raw.contains("应用文写作") || !raw.contains("读后续写") {
        return Ok(None);
    }
    let image = photos::thumbnail(&photos::load(Path::new(path))?, 2200);
    let rows = ocr.rows(&image, true, false)?;
    let w = image.width() as i32;
    let heading = |label: &str| rows.iter()
        .find(|(_, t, score)| *score >= 0.7 && t.trim_start().starts_with(label))
        .map(|r| r.0);
    let (Some(left), Some(right)) = (heading("应用文写作"), heading("读后续写")) else {
        return Ok(None);
    };
    let split = ((left[2] + 1).max(w / 3)..right[0].min(2 * w / 3))
        .min_by_key(|&x| {
            let crossing = rows.iter().filter(|(b, _, _)| b[0] < x && x < b[2]).count();
            (crossing, (2 * x - w).abs())
        });
    let Some(split) = split else { return Ok(None) };
    let start = right[1].max(0) as u32;
    if start >= image.height() {
        return Ok(None);
    }
    let section = image::imageops::crop_imm(&image, split as u32, start,
        image.width() - split as u32, image.height() - start).to_image();
    let lines = ocr.rows(&section, true, false)?;
    let lines: Vec<_> = lines.iter().collect();
    let draft = paper::lines(&lines).into_iter().map(|(_, s)| s).collect::<Vec<_>>().join("\n");
    static P1: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^\s*paragraph\s*1\b").unwrap());
    static P2: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^\s*paragraph\s*2\b").unwrap());
    Ok((P1.find(&draft).zip(P2.find(&draft)).is_some_and(|(a,b)| a.start()<b.start())
        && ENGLISH.find_iter(&draft).count() >= 40).then_some(draft))
}
pub fn page_hint(ocr: &mut PageOcr, page: &Value, kind: Option<&str>) -> String {
    let mut raw = text(&page["text"]).trim();
    if matches!(kind, Some("应用文" | "读后续写")) && interleaved(raw) {
        match column_sections(ocr,page) {
            Ok(Some(parts)) => {
                return format!(
                    "\n本页原图已按两栏阅读顺序重新识别，本题所在部分（识别可能有错，以原图为准）：\n{}",
                    parts[usize::from(kind == Some("读后续写"))]
                );
            }
            Err(e) => eprintln!("作文题面分栏复读失败，沿用原图：{e}"),
            _ => {}
        }
        return "\n本页的两栏文字被识别成同一行，须按原图所在栏核对题面、人物和事件顺序。".into();
    }
    if let Some(start) = START.find(raw) {
        raw = &raw[start.start()..];
        if let Some(m) = SECOND_HINT.find(raw) {
            match kind {
                Some("应用文") => raw = &raw[..m.start()],
                Some("读后续写") => raw = &raw[m.start()..],
                _ => {}
            }
        }
    }
    if raw.is_empty() {
        return String::new();
    }
    let len = raw.chars().count();
    let excerpt = if len <= 1800 {
        raw.to_owned()
    } else {
        format!(
            "{}\n…\n{}",
            raw.chars().take(900).collect::<String>(),
            raw.chars().skip(len - 900).collect::<String>()
        )
    };
    format!(
        "\n本页本地文字识别片段（有错漏，仅用于定位题面、称呼和段落；学生原句以原图为准）：\n{excerpt}"
    )
}
pub fn normalize(raw: &Value, numbers: &[i64]) -> PhotoResult<Vec<Value>> {
    let ns: HashSet<_> = numbers.iter().copied().collect();
    let mut blocks = HashMap::new();
    let mut seen = HashSet::new();
    let mut used = HashSet::new();
    for photo in raw["images"].as_array().ok_or("清点缺图")? {
        let n = photo["image"].as_i64().ok_or("清点图号不符")?;
        if !ns.contains(&n) || !seen.insert(n) {
            return Err("清点图号不符".into());
        }
        for block in photo["blocks"].as_array().ok_or("清点位置不明")? {
            let role = text(&block["kind"]).replace("读后续写", "续写");
            if role == "其他" {
                continue;
            }
            let (genre, role) = KINDS
                .iter()
                .find_map(|&g| {
                    let short = g.replace("读后续写", "续写");
                    ["题面", "习作"]
                        .into_iter()
                        .find(|r| role == format!("{short}{r}"))
                        .map(|r| (g, r))
                })
                .ok_or("清点位置不明")?;
            let place = text(&block["where"]).trim();
            let key = (n, place, role, genre);
            if place.is_empty() || blocks.contains_key(&key) {
                return Err("清点位置不明".into());
            }
            if role == "习作"
                && ["first", "last"]
                    .iter()
                    .any(|k| text(&block[k]).trim().is_empty())
            {
                return Err("习作缺少首尾".into());
            }
            blocks.insert(key, block);
        }
    }
    if seen != ns {
        return Err("清点缺图".into());
    }
    let mut units = Vec::new();
    for essay in raw["essays"].as_array().ok_or("作文内容为空")? {
        let mut genre = text(&essay["kind"]);
        if genre == "续写" {
            genre = "读后续写"
        }
        // Its blocks were left out above; an essay among them is still reported below.
        if genre == "其他" {
            continue;
        }
        if !KINDS.contains(&genre) {
            return Err("作文类型不明".into());
        }
        let mut unit = json!({"kind":genre,"label":if truthy(&essay["label"]){essay["label"].clone()}else{json!(genre)},"status":"pending"});
        for (field, role) in [("draft", "习作"), ("prompt", "题面")] {
            unit[field] = json!([]);
            let mut entries = Vec::new();
            let refs = match essay.get(field) {
                None => &[][..],
                Some(value) => value
                    .as_array()
                    .map(Vec::as_slice)
                    .ok_or("作文块归属不符")?,
            };
            for r in refs {
                let pair = r
                    .as_array()
                    .filter(|v| v.len() == 2)
                    .ok_or("作文块归属不符")?;
                let (n, place) = (
                    pair[0].as_i64().ok_or("作文块归属不符")?,
                    pair[1].as_str().ok_or("作文块归属不符")?.trim(),
                );
                let mut key = (n, place, role, genre);
                if role == "题面" && !blocks.contains_key(&key) {
                    let mut shared = blocks
                        .keys()
                        .filter(|(i, p, k, _)| (*i, *p, *k) == (n, place, role));
                    if let Some(&s) = shared.next()
                        && shared.next().is_none()
                    {
                        key = s
                    }
                }
                let block = blocks
                    .get(&key)
                    .ok_or_else(|| format!("作文块归属不符：图{n}“{place}”没有列为{genre}{role}"))?;
                if role == "习作" && used.contains(&key) {
                    return Err(format!("作文块归属不符：图{n}“{place}”用在了两篇里").into());
                }
                used.insert(key);
                entries.push(*block);
                unit[field].as_array_mut().unwrap().push(r.clone());
            }
            if role == "习作" && !entries.is_empty() {
                unit["first"] = entries[0]["first"].clone();
                unit["last"] = entries.last().unwrap()["last"].clone()
            }
        }
        if rows(&unit["draft"]).is_empty() && rows(&unit["prompt"]).is_empty() {
            return Err("作文内容为空".into());
        }
        units.push(unit);
    }
    if let Some((n, place, role, genre)) = blocks.keys().filter(|k| !used.contains(*k)).min() {
        return Err(format!("清点遗漏材料：图{n}“{place}”的{genre}{role}没有归入任何一篇").into());
    }
    Ok(units)
}
pub fn salutation_conflict(units: &[Value], pictures: &[Value]) -> String {
    for unit in units {
        if unit["kind"] != "应用文" || rows(&unit["draft"]).is_empty() {
            continue;
        }
        let Some(first) = ADDRESSEE.captures(text(&unit["first"]).trim()) else {
            continue;
        };
        let n = &unit["draft"][0][0];
        if units
            .iter()
            .filter(|u| u["kind"] == "应用文" && rows(&u["draft"]).iter().any(|v| &v[0] == n))
            .count()
            != 1
        {
            continue;
        }
        let mut names = HashSet::new();
        for p in pictures.iter().filter(|p| &p["image_number"] == n) {
            for line in text(&p["text"]).lines() {
                let line =
                    line.trim_matches([' ', '\t', ',', '，', '.', '。', ':', '：', '!', '！']);
                if let Some(found) = ADDRESSEE.captures(line)
                    && found.get(0).unwrap().end() == line.len()
                {
                    names.insert(found.get(1).unwrap().as_str());
                }
            }
        }
        if names.len() != 1 {
            continue;
        }
        let name = *names.iter().next().unwrap();
        if !name.split_whitespace().any(|s| {
            first[1].split_whitespace().any(|t| {
                let a = s.to_lowercase();
                let b = t.to_lowercase();
                10 * crate::grade_read::matched(a.as_bytes(), b.as_bytes())
                    >= 3 * (a.len() + b.len())
            })
        }) {
            return format!(
                "图{n}中读到的称呼是 Dear {name}，拟用的称呼是 {}。请重新读整页，逐篇对照图中的称呼、人物和首尾句。",
                &first[0]
            );
        }
    }
    String::new()
}
pub struct InventorySettings<'a> {
    pub base_url: &'a str,
    pub data_dir: &'a Path,
    pub side: u32,
    pub max_tokens: u32,
}
pub fn inventory_key(pictures: &[Value], side: u32) -> PhotoResult<String> {
    let mut hash = Sha256::new();
    hash.update(format!("[2, \"deepseek-reasoner\", {side}]"));
    for p in pictures {
        let mut hasher = Sha256::new();
        std::io::copy(&mut fs::File::open(text(&p["image_path"]))?, &mut hasher)?;
        hash.update(hasher.finalize());
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn recheck(reason: &str) -> String {
    format!("上次的清点没有通过核对（{reason}）。对照原图改正后，重新输出完整 JSON。")
}
pub fn inventory<F>(
    ocr: &mut PageOcr,
    settings: &InventorySettings,
    pictures: &[Value],
    student_text: &str,
    mut ask: F,
) -> PhotoResult<Vec<Value>>
where
    F: FnMut(&str, &Value, u32) -> PhotoResult<Value>,
{
    if !matches!(
        settings.base_url.trim_end_matches('/'),
        "https://api.deepseek.com" | "https://api.deepseek.com/v1"
    ) {
        return Err("作文原图服务地址不符".into());
    }
    let path = settings
        .data_dir
        .join("writing-inventory")
        .join(format!("{}.json", inventory_key(pictures, settings.side)?));
    let seq: Vec<_> = pictures
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut v = p.clone();
            v["image_number"] = (i + 1).into();
            v
        })
        .collect();
    let nums: Vec<_> = (1..=seq.len() as i64).collect();
    let validate = |raw: &Value| -> PhotoResult<Vec<Value>> {
        let mut units = normalize(raw, &nums)?;
        let discrepancy = salutation_conflict(&units, &seq);
        if !discrepancy.is_empty() {
            return Err(discrepancy.into());
        }
        for unit in &mut units {
            for key in ["prompt", "draft"] {
                for entry in unit[key].as_array_mut().unwrap() {
                    let i = entry[0].as_u64().unwrap() as usize - 1;
                    entry[0] = pictures[i]["image_number"].clone()
                }
            }
        }
        Ok(units)
    };
    if let Ok(bytes) = fs::read(&path)
        && let Ok(raw) = serde_json::from_slice(&bytes)
        && let Ok(units) = validate(&raw)
    {
        return Ok(units);
    }
    let mut chunks = Vec::new();
    for chunk in seq.chunks(8) {
        let mut side = settings.side;
        let mut conflict = String::new();
        for (i, max_tokens) in [settings.max_tokens, 32000].into_iter().enumerate() {
            let mut content = Vec::new();
            for page in chunk {
                content.push(json!({"type":"text","text":format!("图{}{}",page["image_number"],page_hint(ocr,page,None))}));
                content.push(photo_url::encode_image(
                    ocr,
                    Path::new(text(&page["image_path"])),
                    side,
                )?);
            }
            content.push(json!({"type":"text","text":format!("清点所有照片，不按本次提问筛掉任何一篇。学生提问：{student_text}")}));
            if !conflict.is_empty() {
                content.push(json!({"type":"text","text":conflict}))
            }
            let raw = ask(&PROMPT, &Value::Array(content), max_tokens).and_then(|raw| {
                let ns = chunk
                    .iter()
                    .map(|p| p["image_number"].as_i64().unwrap())
                    .collect::<Vec<_>>();
                // Asking again with the same words mostly repeats the same slip.
                let units = normalize(&raw, &ns).inspect_err(|e| conflict = recheck(&e.to_string()))?;
                conflict = salutation_conflict(&units, chunk);
                if conflict.is_empty() {
                    Ok(raw)
                } else {
                    Err(conflict.clone().into())
                }
            });
            match raw {
                Ok(raw) => {
                    chunks.push(raw);
                    break;
                }
                Err(e) if i == 0 => {
                    if e.to_string().contains("HTTP_400") {
                        side = side.min(1600)
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
    let raw = if chunks.len() > 1 {
        let images = chunks
            .iter()
            .flat_map(|c| rows(&c["images"]))
            .cloned()
            .collect::<Vec<_>>();
        let prompt = format!(
            "{}现在只整合各批的作文分组。根据首尾和题面跨批接续，返回 essays。",
            PROMPT.as_str()
        );
        let merged = ask(
            &prompt,
            &Value::String(spaced_json(&Value::Array(chunks))),
            32000,
        )?;
        json!({"images":images,"essays":merged.get("essays").ok_or("作文内容为空")?})
    } else {
        chunks.pop().ok_or("清点缺图")?
    };
    let units = validate(&raw)?;
    let write = || -> PhotoResult<()> {
        let (mut tmp, target) = crate::photos::stage_beside(&path)?;
        serde_json::to_writer(&mut tmp, &raw)?;
        tmp.flush()?;
        tmp.persist(target)?;
        Ok(())
    };
    if let Err(e) = write() {
        eprintln!("作文原图清点记录未写入缓存，沿用本次结果：{e}")
    }
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(drafts: Value) -> Value {
        json!({"images":[
            {"image":1,"blocks":[
                {"kind":"应用文题面","where":"上半"},
                {"kind":"应用文习作","where":"题面右侧空白","first":"volunteer","last":"help"},
                {"kind":"其他","where":"页边"}]},
            {"image":2,"blocks":[{"kind":"应用文习作","where":"整页","first":"Dear Chris","last":"Li Hua"}]}],
          "essays":drafts})
    }

    // AA-188: 42 of 128 inventories in two weeks were refused and bought again with
    // the same words, mostly because keyword notes were cited but never listed.
    #[test]
    fn fs_vision_085_a_refused_essay_inventory_says_what_to_correct() {
        let full = json!({"kind":"应用文","label":"应用文","prompt":[[1,"上半"]],"draft":[[2,"整页 "]]});
        let notes = |place: &str| json!({"kind":"应用文","label":"应用文（关键词草稿）","prompt":[[1,"上半"]],"draft":[[1,place]]});
        let other = json!({"kind":"其他","label":"阅读","prompt":[[1,"页边"]],"draft":[]});
        let units = normalize(&sheet(json!([full, notes("题面右侧空白"), other])), &[1, 2]).unwrap();
        assert_eq!(units.len(), 2, "a unit of other exercises is not an essay");
        assert_eq!(units[0]["first"], "Dear Chris");
        let refused = |essays: Value| normalize(&sheet(essays), &[1, 2]).unwrap_err().to_string();
        let unlisted = refused(json!([full, notes("题面下方")]));
        assert!(unlisted.contains("图1“题面下方”没有列为应用文习作"), "{unlisted}");
        assert!(recheck(&unlisted).contains(&unlisted));
        // A student's draft is never dropped to make the inventory pass.
        let missed = refused(json!([full]));
        assert!(missed.contains("图1“题面右侧空白”的应用文习作没有归入任何一篇"), "{missed}");
        let twice = refused(json!([full, notes("题面右侧空白"), full]));
        assert!(twice.contains("图2“整页”用在了两篇里"), "{twice}");
        for rule in ["只能引用 images 里已列出的块", "不并入成篇正文", "残缺印刷字标其他"] {
            assert!(PROMPT.contains(rule), "{rule}");
        }
    }
}
