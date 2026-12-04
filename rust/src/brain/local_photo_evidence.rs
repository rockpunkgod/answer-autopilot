use answer_vision::{blank_order, detector::PageOcr, localized_print::Recheck};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};

/// Prefer task-selected pages. A text-only follow-up must not append numbered tables
/// from unrelated earlier papers simply because their OCR contains the same section heading.
pub(super) fn ordinal_pages<'a>(q: &'a Value, selected: &[&'a Value]) -> Vec<&'a Value> {
    if !selected.is_empty() {
        return selected.to_vec();
    }
    let candidates: Vec<_> = super::items(&q["image_catalog"])
        .iter()
        .filter(|p| super::s(&p["text"]).contains("语法填空") && p["question_id"].is_i64())
        .collect();
    let source = super::items(&q["context_plan"]["source_question_ids"]);
    if source.iter().any(|id| id != &q["id"]) {
        return candidates
            .into_iter()
            .filter(|p| source.contains(&p["question_id"]))
            .collect();
    }
    // Older/manual text-only plans may have no saved source IDs; use only one latest
    // grammar-fill batch (including all its pages), not three arbitrary historic pages.
    let latest = candidates
        .iter()
        .filter_map(|p| p["question_id"].as_i64())
        .max();
    candidates
        .into_iter()
        .filter(|p| p["question_id"].as_i64() == latest)
        .collect()
}

/// Blanks of grammar-fill passages printed without blank numbers, counted on each photo in
/// reading order, with the words read before and after each blank.
pub(super) fn unnumbered(
    ocr: &mut PageOcr,
    pages: &[&Value],
) -> Vec<(String, Vec<(String, String)>)> {
    let mut seen = HashSet::new();
    pages
        .iter()
        .filter_map(|page| {
            let path = page["image_path"].as_str().filter(|v| !v.is_empty())?;
            seen.insert(path).then_some((page, path))
        })
        .take(3)
        .filter_map(|(page, path)| {
            let blanks = blank_order::unnumbered_blanks(ocr, Path::new(path)).ok()?;
            Some((
                format!("图片{}", page["image_number"]),
                blanks.into_iter().map(|b| (b.before, b.after)).collect(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fs_vision_015_ordinal_pages_respect_the_planned_source() {
        let mut q = json!({"id":4,"image_catalog":[
            {"question_id":1,"image_number":1,"text":"语法填空 old passage"},
            {"question_id":2,"image_number":2,"text":"语法填空 latest passage"},
            {"question_id":2,"image_number":3,"text":"语法填空 latest continuation"},
            {"question_id":3,"image_number":4,"text":"阅读理解 unrelated"}
        ],"context_plan":{"source_question_ids":[1]}});
        let numbers = |q: &Value| {
            ordinal_pages(q, &[])
                .iter()
                .map(|p| p["image_number"].as_i64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(numbers(&q), vec![1]);
        q["context_plan"]["source_question_ids"] = json!([3]);
        assert!(numbers(&q).is_empty());
        q["context_plan"]["source_question_ids"] = json!([4]);
        assert_eq!(numbers(&q), vec![2, 3]);
        let explicit = &q["image_catalog"][0];
        assert_eq!(ordinal_pages(&q, &[explicit]), vec![explicit]);
    }
}

pub(super) fn notes(
    ocr: &mut PageOcr,
    kind: &str,
    pages: &[&Value],
    wanted: &BTreeSet<u32>,
) -> String {
    if wanted.is_empty()
        || wanted.len() > 15
        || pages.len() > 4
        || !matches!(kind, "完形填空" | "七选五" | "语法填空")
    {
        return String::new();
    }
    let mut localized = BTreeMap::<u32, BTreeSet<String>>::new();
    for page in pages {
        let Some(path) = page["image_path"].as_str().filter(|v| !v.is_empty()) else {
            continue;
        };
        let Ok(source) = Recheck::open(ocr, Path::new(path)) else {
            continue;
        };
        let data:Vec<(u32,String)>=match kind {
            "完形填空"=>source.cloze_options(ocr,wanted).unwrap_or_default().into_iter().map(|(n,words)|{
                let words="ABCD".chars().zip(words).map(|(l,w)|format!("{l}. {w}")).collect::<Vec<_>>().join(" | ");
                (n,format!("第{n}空原图同一印刷行的选项：{words}"))
            }).collect(),
            "七选五"=>source.gap_ink(ocr,wanted).unwrap_or_default().into_iter().map(|(n,(black,red))|
                (n,format!("第{n}空同一横线上的笔迹：原写 {black}，红笔另写 {red}。红笔只作为卷面线索，答案仍按原文和选项核对。"))).collect(),
            _=>source.blank_rows(wanted).into_iter().map(|(n,text)|(n,format!("第{n}题原图横线位置：{text}"))).collect()
        };
        for (number, text) in data {
            localized.entry(number).or_default().insert(text);
        }
    }
    localized
        .into_values()
        .filter(|rows| rows.len() == 1)
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
}
