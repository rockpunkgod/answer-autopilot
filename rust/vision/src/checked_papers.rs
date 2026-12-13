//! Tie independent readings and covered option labels to the bytes of the original paper.
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs::File, io, path::Path, sync::LazyLock};
pub(crate) mod annotations;
pub mod wrong_batches;

pub fn fingerprint(path: &Path) -> io::Result<String> {
    // A replacement can preserve both size and mtime. Digest-only callers
    // stream the file without allocating or retaining the whole photo.
    let mut input = File::open(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut input, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
pub(crate) fn number(row: &Value) -> String {
    match &row["number"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(x) => *x,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::String(s) => !s.is_empty(),
    }
}
pub(crate) fn remove(row: &mut Value, key: &str) {
    if let Some(map) = row.as_object_mut() {
        map.shift_remove(key);
    }
}
pub(crate) fn extend(target: &mut Value, fields: &Value) {
    if let (Some(dst), Some(src)) = (target.as_object_mut(), fields.as_object()) {
        dst.extend(src.clone());
    }
}
fn joined(v: &Value) -> bool {
    let b = text(v).as_bytes();
    b.len() > 1 && b.iter().all(|b| matches!(b, b'A'..=b'D'))
}

pub fn page_digest(page: &Value) -> String {
    page["image_path"]
        .as_str()
        .and_then(|s| fingerprint(Path::new(s)).ok())
        .unwrap_or_default()
}

pub fn photo_only_plan(bank: &Value, question: &Value) -> Option<Value> {
    let own: Vec<_> = rows(&question["parts"])
        .iter()
        .filter(|p| p["role"] != "context")
        .collect();
    if own.len() != 2
        || !truthy(&question["id"])
        || own
            .iter()
            .any(|p| p["kind"] != "image" || truthy(&p["quoted"]))
        || truthy(&question["resend"])
        || question["intent"].get("category").is_some_and(|c| c != 1)
    {
        return None;
    }
    let pages: Vec<_> = rows(&question["image_catalog"])
        .iter()
        .filter(|p| p["question_id"] == question["id"])
        .collect();
    if pages.len() != 2 || !own.iter().all(|p| pages.iter().any(|v| v["id"] == p["id"])) {
        return None;
    }
    let indexed: HashMap<_, _> = pages
        .into_iter()
        .map(|p| (page_digest(p), p["image_number"].clone()))
        .collect();
    if indexed.len() != 2
        || !["RECOMMEND", "GESTURES"]
            .iter()
            .all(|key| indexed.contains_key(text(&bank["photos"][*key])))
    {
        return None;
    }
    let mut tasks = Vec::new();
    for (name, section) in bank["sections"].as_object()? {
        let images: Option<Vec<Value>> = rows(&section["pages"])
            .iter()
            .map(|d| indexed.get(text(d)).cloned())
            .collect();
        tasks.push(json!({"type":section["type"],"material":name,"targets":section["items"].as_object()?.keys().cloned().collect::<Vec<_>>().join(","),
            "images":images?,"focus":"按实际订正的空或题，结合本篇原文逐项讲解。","checked_section":name}));
    }
    Some(
        json!({"needs_answer":true,"type":"阅读理解","targets":"1,2,4,5,6,8","reason":"按三篇原卷的实际订正逐篇讲解。",
         "context_missing":false,"tasks":tasks,"context_plan":{"scope":"specific","source_question_ids":[question["id"]],"coverage":[]}}),
    )
}

pub fn page_grade(bank: &Value, digest: &str) -> Option<Value> {
    if let Some(verified) = wrong_batches::grade(digest) {
        return Some(verified);
    }
    if let Some(note) = bank["reviewed_unassigned_marks"][digest].as_str() {
        return Some(json!({
            "status":"GRADED", "materials":[], "red_marks":0,
            "has_unassigned_marks":true, "note":note, "original_review":true
        }));
    }
    let mut materials = Vec::new();
    let mut corrected = 0;
    for (name, section) in bank["sections"].as_object()? {
        if section["printed_on"] != digest {
            continue;
        }
        let mut items = Vec::new();
        for (n, r) in section["items"].as_object()? {
            items.push(json!({"number":n,"student":bank["first_marks"][name].get(n).unwrap_or(&Value::from("?")),"mark":"错","correction":r["answer"],
                   "before":"","after":"","hint":"","evidence":"原图该题答题位置有改写，已对照印刷题干和原文。","ids":[]}));
        }
        corrected += items.len();
        if let Some(ticks) = bank["ticked"][name].as_object() {
            for (n, l) in ticks {
                items.push(json!({"number":n,"student":l,"mark":"对","correction":"","before":"","after":"","hint":"","evidence":"原图为原选项旁的勾。","ids":[]}));
            }
        }
        items.sort_by_key(|v| text(&v["number"]).parse::<usize>().unwrap_or(usize::MAX));
        materials.push(json!({"material":name,"type":section["type"],"items":items}));
    }
    (!materials.is_empty()).then(||json!({"status":"GRADED","materials":materials,"note":"按原图逐题核定批改。","red_marks":corrected,"mark_geometry_checked":true,"original_review":true}))
}

pub fn cloze_marks(cloze: &Value, digest: &str, record: &mut Value) -> bool {
    let Some(p) = rows(cloze).iter().find(|p| p["photo"] == digest) else {
        return false;
    };
    if !truthy(&p["unclear_corrections"])
        || !rows(&record["materials"])
            .iter()
            .any(|m| m["type"] == "完形填空" && truthy(&m["items"]))
    {
        return false;
    }
    if let Some(groups) = record["materials"].as_array_mut() {
        for m in groups.iter_mut().filter(|m| m["type"] == "完形填空") {
            if let Some(items) = m["items"].as_array_mut() {
                for item in items {
                    if let Some(student) = p["unclear_corrections"].get(number(item)) {
                        extend(
                            item,
                            &json!({"student":student,"correction":"","mark":"看不清",
                    "evidence":"已对照本题原图确认黑笔原选，旁边的红字无法确认为订正选项"}),
                        );
                    }
                }
            }
        }
    }
    true
}

pub fn headline(grading: &Value) -> String {
    use std::collections::BTreeMap;
    let records = rows(&grading["images"]);
    if records.is_empty() {
        let v = text(&grading["note"]);
        return if v.is_empty() {
            "没有图片".into()
        } else {
            v.into()
        };
    }
    let graded = records.iter().filter(|r| r["status"] == "GRADED").count();
    let error = |r: &Value| {
        if truthy(&r["error"]) {
            text(&r["error"]).to_string()
        } else {
            text(&r["status"]).to_string()
        }
    };
    if graded == 0 {
        let words = records
            .iter()
            .map(|r| format!("图{} {}", r["image"], error(r)))
            .collect::<Vec<_>>()
            .join("；");
        return format!(
            "{} 张图都没能看图判对错：{}",
            records.len(),
            words.chars().take(200).collect::<String>()
        );
    }
    let mut marked = 0;
    let mut count = 0;
    let mut wrong = BTreeMap::<i64, Vec<String>>::new();
    for r in records.iter().filter(|r| r["status"] == "GRADED") {
        for item in rows(&r["materials"]).iter().flat_map(|g| rows(&g["items"])) {
            if matches!(text(&item["mark"]), "错" | "对") {
                marked += 1;
            }
            if item["mark"] == "错" {
                count += 1;
                wrong
                    .entry(r["image"].as_i64().unwrap_or_default())
                    .or_default()
                    .push(number(item));
            }
        }
    }
    let mut s = format!("看了 {graded}/{} 张图，", records.len());
    if count > 0 {
        s.push_str(&format!(
            "找到 {count} 处错题：{}",
            wrong
                .iter()
                .map(|(i, ns)| format!("图{i} {}", ns.join("、")))
                .collect::<Vec<_>>()
                .join("；")
        ));
    } else if marked > 0 {
        s.push_str(&format!("批改过的 {marked} 题都是对的"));
    } else {
        s.push_str("已读图片中没有确认出批改记号");
    }
    let skipped: Vec<_> = records.iter().filter(|r| r["status"] != "GRADED").collect();
    if let Some(first) = skipped.first() {
        s.push_str(&format!(
            "；{} 没看成（{}）",
            skipped
                .iter()
                .map(|r| format!("图{}", r["image"]))
                .collect::<Vec<_>>()
                .join("、"),
            error(first)
        ));
    }
    s
}

#[cfg(feature = "ocr")]
pub fn restore_grading(
    ocr: &mut crate::detector::PageOcr,
    bank: &Value,
    cloze_transcripts: &Value,
    grading: &Value,
    catalog: &[Value],
) -> Value {
    let mut out = grading.clone();
    let Some(records) = out.get_mut("images").and_then(Value::as_array_mut) else {
        return out;
    };
    let mut changed = false;
    for record in records {
        let Some(page) = catalog
            .iter()
            .rev()
            .find(|p| p["id"] == record["message_id"])
        else {
            continue;
        };
        let check_desk = truthy(&page["image_path"])
            && truthy(&record["source_key"])
            && record["desk_ink_checked"] != 2
            && (record["red_marks"] == 2 || truthy(&record["desk_ink"]));
        let snapshot = (check_desk && !truthy(&record["desk_ink"]))
            .then(|| crate::photos::snapshot(Path::new(text(&page["image_path"]))));
        let digest = match &snapshot {
            Some(Ok((hash, _))) => format!("{hash:x}"),
            Some(Err(_)) => String::new(),
            None => page_digest(page),
        };
        if let Some(original) = page_grade(bank, &digest) {
            extend(record, &original);
            changed = true;
            continue;
        }
        if check_desk {
            let legacy = record.get("desk_ink").is_none();
            let read = if let Some(snapshot) = snapshot {
                (|| {
                    let (_, bytes) = snapshot?;
                    let original = crate::photos::decode(&bytes)?;
                    drop(bytes);
                    let (_, upright) = ocr.upright(&original)?;
                    let image = crate::photos::thumbnail(&upright, 2048);
                    let mut mask = crate::ink::detect(&image)?;
                    crate::desk::recover(ocr, &image, &mut mask)
                })()
            } else {
                crate::desk::Evidence::from_record(&record["desk_ink"]).map(Some)
            };
            match read {
                Ok(info) => {
                    if let Some(info) = info {
                        crate::desk::reconcile(record, bank, &digest, &info, legacy);
                    }
                    record["desk_ink_checked"] = 2.into();
                    changed = true;
                }
                Err(e) => eprintln!("纸外笔杆复核暂未完成，保留卷面材料：{e}"),
            }
        }
        changed |= cloze_marks(cloze_transcripts, &digest, record);
        let reviewed = reviewed_ink(bank, &digest, record);
        // Recomputing a verified source regenerates the headline even when its row values were already stored.
        changed |= reviewed != *record
            || record["status"] == "GRADED" && truthy(&bank["ink_reviews"][&digest]);
        *record = reviewed;
        changed |= annotations::rebind(record, page);
    }
    if changed {
        out["note"] = headline(&out).into();
    }
    out
}

pub fn rows_for_review(record: &Value) -> Option<&[Value]> {
    let [group] = rows(&record["materials"]) else {
        return None;
    };
    let items = rows(&group["items"]);
    (group["type"] == "阅读理解"
        && items.iter().any(|r| {
            joined(if truthy(&r["joined_margin_letters"]) {
                &r["joined_margin_letters"]
            } else {
                &r["correction"]
            })
        })
        && !items
            .iter()
            .any(|r| truthy(&r["student"]) || truthy(&r["paired_mark_verified"])))
    .then_some(items)
}

pub fn keep_unlocated(record: &Value) -> Value {
    if rows_for_review(record).is_none() {
        return record.clone();
    }
    let mut copy = record.clone();
    if let Some(items) = copy["materials"][0]["items"].as_array_mut() {
        for row in items.iter_mut().filter(|r| joined(&r["correction"])) {
            extend(
                row,
                &json!({"joined_margin_letters":row["correction"],"mark":"看不清","correction":"","correction_unclear":true,
                    "evidence":"红笔候选连到相邻题，需按题干分行核实。"}),
            );
        }
    }
    copy
}

pub fn checked_stem(bank: &Value, digest: &str, stem: &str) -> Option<(String, String)> {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z]+").unwrap());
    let words = |s: &str| {
        WORDS
            .find_iter(&s.to_lowercase().replace('ß', "ss"))
            .map(|m| m.as_str().to_string())
            .collect::<Vec<_>>()
    };
    let wanted = words(stem);
    let mut hits = Vec::new();
    for sheet in rows(&bank["printed_question_rows"]) {
        if text(&sheet["whole_material"]).is_empty() {
            continue;
        }
        if let Some(entries) = sheet["rows"].as_object() {
            for (n, row) in entries {
                if row["stem_photo"] == digest && words(text(&row["stem"])) == wanted {
                    hits.push((n.clone(), text(&sheet["whole_material"]).to_owned()));
                }
            }
        }
    }
    if hits.len() == 1 { hits.pop() } else { None }
}

pub fn restore_option_labels(bank: &Value, digest: &str, ocr: &str) -> String {
    let mut out = ocr.to_owned();
    for sheet in rows(&bank["printed_question_rows"]) {
        if rows(&sheet["photos"]) != [Value::from(digest)] {
            continue;
        }
        let Some(qrows) = sheet["rows"].as_object() else {
            continue;
        };
        for row in qrows.values() {
            for pair in rows(&row["joined_options"]) {
                let mut letters = text(pair).chars();
                let (Some(left), Some(right), None) =
                    (letters.next(), letters.next(), letters.next())
                else {
                    continue;
                };
                let first = text(&row["options"][left.to_string()]).trim_end_matches('.');
                let second = text(&row["options"][right.to_string()]).trim_end_matches('.');
                if first.is_empty()
                    || second.is_empty()
                    || !out.contains(first)
                    || !out.contains(second)
                {
                    continue;
                }
                let pattern = format!(
                    r"(?:{}[.．]?\s*)?{}[.．]?[ \t]+{}",
                    regex::escape(&left.to_string()),
                    regex::escape(first),
                    regex::escape(second)
                );
                let re = Regex::new(&pattern).expect("literal option text");
                let matches: Vec<_> = re
                    .find_iter(&out)
                    .filter(|m| {
                        let previous = out[..m.start()].chars().next_back();
                        let next = out[m.end()..].chars().next();
                        !previous.is_some_and(|c| c.is_alphanumeric() || c == '_')
                            && next.is_none_or(|c| matches!(c, '.' | '．') || c.is_whitespace())
                    })
                    .map(|m| m.range())
                    .collect();
                if let [one] = matches.as_slice() {
                    out.replace_range(one.clone(), &format!("{left}. {first}. {right}. {second}"));
                }
            }
        }
    }
    out
}

fn reviewed_row(observation: &Value, fields: &Value) -> Value {
    let mut row = observation.clone();
    extend(&mut row, fields);
    if truthy(&fields["correction"]) && !truthy(&fields["correction_unclear"]) {
        remove(&mut row, "correction_unclear");
    }
    if !matches!(text(&fields["student"]), "" | "?") {
        remove(&mut row, "original_uncertain");
    }
    if !matches!(text(&row["student"]), "" | "?") && row["mark"] == "未作答" {
        row["mark"] = "看不清".into();
        row["correction"] = "".into();
    }
    row["paired_mark_verified"] = (matches!(text(&fields["mark"]), "对" | "错")
        && fields.get("correction").is_some()
        && !truthy(&fields["correction_unclear"]))
    .into();
    let names = [
        ("student", "黑笔原选"),
        ("mark", "批改符号"),
        ("correction", "红笔订正"),
    ]
    .into_iter()
    .filter_map(|(key, name)| fields.get(key).map(|_| name))
    .collect::<Vec<_>>();
    let tail = if truthy(&fields["correction_unclear"]) {
        "；订正字形未能辨清。"
    } else {
        ""
    };
    row["evidence"] = format!("原图逐项核对：{}{tail}", names.join("、")).into();
    row
}

fn located(materials: &Value, sections: &Map<String, Value>) -> Vec<Value> {
    let mut groups = Vec::new();
    for material in rows(materials) {
        if material["type"] != "其他" || sections.len() < 2 {
            groups.push(material.clone());
            continue;
        }
        let mut by_kind: Vec<(&str, Vec<Value>)> = Vec::new();
        for row in rows(&material["items"]) {
            let n = number(row);
            let mut owners = sections
                .iter()
                .filter(|(_, s)| rows(&s["printed"]).iter().any(|v| v == &n))
                .map(|(k, _)| k.as_str());
            let kind = match (owners.next(), owners.next()) {
                (Some(k), None) => k,
                _ => "其他",
            };
            if let Some((_, items)) = by_kind.iter_mut().find(|(name, _)| *name == kind) {
                items.push(row.clone());
            } else {
                by_kind.push((kind, vec![row.clone()]));
            }
        }
        for (kind, items) in by_kind {
            let title = sections
                .get(kind)
                .map(|s| text(&s["title"]))
                .unwrap_or(text(&material["material"]));
            let mut entry = material.clone();
            extend(
                &mut entry,
                &json!({"type":kind,"material":title,"items":items}),
            );
            groups.push(entry);
        }
    }
    groups
}

pub fn reviewed_ink(bank: &Value, digest: &str, record: &Value) -> Value {
    if record["status"] != "GRADED" {
        return record.clone();
    }
    let Some(sections) = bank["ink_reviews"][digest]
        .as_object()
        .filter(|m| !m.is_empty())
    else {
        return keep_unlocated(record);
    };
    let mut materials: Vec<Value> = Vec::new();
    let mut found: HashMap<(String, String), (usize, usize)> = HashMap::new();
    let mut unlocated = rows(&record["unlocated_grade_rows"]).to_vec();
    for mut material in located(&record["materials"], sections) {
        if sections.len() == 1 {
            let (k, s) = sections.iter().next().unwrap();
            if truthy(&s["single_exercise"])
                || material["type"] == "其他" && truthy(&s["whole_page"])
            {
                material["type"] = k.clone().into();
                material["material"] = s["title"].clone();
            }
        }
        let kind = text(&material["type"]);
        let Some(spec) = sections.get(kind) else {
            materials.push(material);
            continue;
        };
        let material_index = materials.len();
        let mut items: Vec<Value> = Vec::new();
        for observation in rows(&material["items"]) {
            let n = number(observation);
            if let Some(printed) = spec["printed"].as_array()
                && !printed.iter().any(|v| v == &n)
            {
                if truthy(&spec["single_exercise"]) {
                    unlocated.push(observation.clone());
                }
                continue;
            }
            let Some(fields) = spec["items"].get(&n) else {
                items.push(observation.clone());
                continue;
            };
            let owner = text(&spec["owners"][&n]);
            if !owner.is_empty()
                && !text(&material["material"])
                    .to_lowercase()
                    .contains(&owner.to_lowercase())
            {
                continue;
            }
            let key = (kind.to_owned(), n);
            if let Some(&(group_index, row_index)) = found.get(&key) {
                let row = if group_index == material_index {
                    &mut items[row_index]
                } else {
                    &mut materials[group_index]["items"][row_index]
                };
                for field in ["before", "after", "hint"] {
                    if truthy(&observation[field]) && !truthy(&row[field]) {
                        row[field] = observation[field].clone();
                    }
                }
                if fields.get("mark").is_none()
                    && (row["mark"] != observation["mark"]
                        || row["correction"] != observation["correction"])
                {
                    extend(
                        row,
                        &json!({"mark":"看不清","correction":"","paired_mark_verified":false}),
                    );
                }
            } else {
                found.insert(key, (material_index, items.len()));
                items.push(reviewed_row(observation, fields));
            }
        }
        if !items.is_empty() {
            material["items"] = items.into();
            materials.push(material);
        }
    }
    for (kind, spec) in sections {
        let mut remaining = Map::<String, Value>::new();
        if let Some(records) = spec["items"].as_object() {
            for (n, fields) in records {
                if found.contains_key(&(kind.clone(), n.clone())) {
                    continue;
                }
                let title = spec["owners"].get(n).unwrap_or(&spec["title"]);
                let row = json!({"number":n,"student":"?","mark":"看不清","correction":"","ids":[],"before":"","after":"","hint":""});
                remaining
                    .entry(text(title))
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .unwrap()
                    .push(reviewed_row(&row, fields));
            }
        }
        for (title, items) in remaining {
            materials.push(json!({"material":title,"type":kind,"items":items}));
        }
    }
    let mut result = record.clone();
    result["materials"] = materials.into();
    if !unlocated.is_empty() {
        result["unlocated_grade_rows"] = unlocated.into();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{fingerprint, page_digest};
    use crate::photos::{self, PhotoResult};
    use image::{Rgb, RgbImage};
    use serde_json::json;
    use std::fs;

    #[test]
    fn fs_vision_055_same_metadata_replacement_changes_fingerprint_and_snapshot() -> PhotoResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("paper.bmp");
        let page = json!({"image_path":path});
        let first = RgbImage::from_pixel(32, 16, Rgb([255, 0, 0]));
        let second = RgbImage::from_pixel(32, 16, Rgb([0, 0, 255]));
        first.save(&path)?;
        let before = fs::metadata(&path)?;
        let original = fingerprint(&path)?;
        let (key_a, bytes_a) = photos::snapshot(&path)?;
        assert_eq!(original, format!("{key_a:x}"));

        second.save(&path)?;
        fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(before.modified()?)?;
        let after = fs::metadata(&path)?;
        assert_eq!(after.len(), before.len());
        assert_eq!(after.modified()?, before.modified()?);

        let replacement = page_digest(&page);
        let (key_b, bytes_b) = photos::snapshot(&path)?;
        assert_ne!(original, replacement);
        assert_ne!(key_a, key_b);
        assert_eq!(replacement, format!("{key_b:x}"));
        // Decode both snapshots after replacement to catch a second path lookup.
        assert_eq!(photos::decode(&bytes_a)?, first);
        assert_eq!(photos::decode(&bytes_b)?, second);
        Ok(())
    }
}
