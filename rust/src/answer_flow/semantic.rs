//! Read the student's printed text locally and accept disagreements only with traceable quotations.
use super::*;
use crate::{
    config::{Settings, truthy},
    intake_text::question_numbers,
    local_intent::LocalModel,
    planning::quoted::review_kind,
    segments,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
pub mod ballot;
pub mod picture;
pub struct Report {
    pub checked: Value,
    pub disputes: Value,
    pub unchecked: Vec<String>,
}
impl Report {
    /// Every answered question still waits for a second look.
    pub fn unread(chosen: &Value) -> Self {
        Self { checked: json!({}), disputes: json!({}), unchecked: number_keys(chosen) }
    }
}
fn entries(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}
fn numbers(mut keys: Vec<String>) -> Vec<String> {
    keys.sort_by_key(|k| k.parse::<u32>().unwrap_or(u32::MAX));
    keys
}
fn choices(text: &str) -> Result<Vec<(String, String, String)>> {
    Ok(segments::summary_items(text, true, false, false)?
        .into_iter()
        .filter(|c| !c.1.is_empty())
        .collect())
}
pub fn review_summary(t: &Value, text: &str) -> Result<String> {
    if !truthy(&t["quoted_reading"]) || text.is_empty() {
        return Ok(text.into());
    }
    let wanted = question_numbers(s(t, "targets")).map_err(|e| e.to_string())?;
    let rows = choices(text)?;
    if wanted.is_empty()
        || rows.is_empty()
        || rows.iter().any(|c| c.0.parse::<u32>().is_err())
        || rows.iter().all(|c| wanted.contains(&c.0.parse().unwrap()))
    {
        return Ok(text.into());
    }
    Ok(rows
        .iter()
        .filter(|c| wanted.contains(&c.0.parse().unwrap()))
        .map(|(n, l, w)| format!("{n} {l} {w}").trim().to_owned())
        .collect::<Vec<_>>()
        .join("；"))
}
fn collisions(chosen: &Value, checked: &mut Value, disputes: &mut Value) {
    let mut by_letter = HashMap::<String, Vec<String>>::new();
    for (n, v) in entries(checked).chain(entries(disputes)) {
        by_letter
            .entry(s(v, "letter").into())
            .or_default()
            .push(n.clone());
    }
    for (l, owners) in by_letter.into_iter().filter(|(_, ns)| ns.len() > 1) {
        let owners = numbers(owners);
        let note = format!("本地把 {l} 同时选给第{}空", owners.join("、"));
        for n in &owners {
            if let Some(v) = checked.get_mut(n) {
                v["collision"] = note.clone().into();
            } else if let Some(v) = disputes.get_mut(n) {
                v["collision"] = note.clone().into();
                v["confirmed"] = false.into();
            }
        }
    }
    let mut moving = entries(disputes)
        .filter(|(_, v)| truthy(&v["confirmed"]))
        .map(|(n, _)| n.clone())
        .collect::<HashSet<_>>();
    while !moving.is_empty() {
        let mut blocked = Vec::new();
        for n in &moving {
            let target = s(&disputes[n], "letter");
            let from = numbers(
                entries(chosen)
                    .filter(|(j, l)| !moving.contains(*j) && l.as_str() == Some(target))
                    .map(|(n, _)| n.clone())
                    .collect(),
            );
            if !from.is_empty() {
                blocked.push((
                    n.clone(),
                    format!(
                        "第{n}空的候选 {target} 已用于第{}空，后者尚无可核实的替代项",
                        from.join("、")
                    ),
                ));
            }
        }
        if blocked.is_empty() {
            break;
        }
        for (n, msg) in blocked {
            moving.remove(&n);
            disputes[&n]["collision"] = msg.into();
            disputes[&n]["confirmed"] = false.into();
        }
    }
}
fn batch_size(batch: &Value, next: &Value) -> usize {
    let items = entries(batch)
        .map(|(_, v)| v)
        .chain(std::iter::once(next))
        .collect::<Vec<_>>();
    let passages: HashSet<_> = items.iter().map(|i| s(i, "passage")).collect();
    passages.iter().map(|p| p.chars().count()).sum::<usize>()
        + items
            .iter()
            .map(|i| {
                crate::completion::wire_json(&i["options"]).chars().count()
                    + s(i, "stem").chars().count()
            })
            .sum::<usize>()
}
pub fn check(
    local: &impl LocalModel,
    st: &Settings,
    q: &Value,
    t: &mut Value,
    summary: &str,
) -> Result<Report> {
    let kind = review_kind(t).to_owned();
    let rows = choices(summary)?;
    let mut chosen = json!({});
    for (n, l, _) in &rows {
        if n.bytes().all(|b| b.is_ascii_digit()) {
            chosen[n] = l.clone().into();
        }
    }
    let mut report = Report {
        checked: json!({}),
        disputes: json!({}),
        unchecked: vec![],
    };
    if kind.is_empty() {
        return Ok(report);
    }
    if !truthy(&chosen) || rows.len() != entries(&chosen).count() {
        report.unchecked = entries(&chosen).map(|(n, _)| n.clone()).collect();
        report.unchecked.sort();
        return Ok(report);
    }
    let mut source = t["_semantic_items"].clone();
    if !source.is_object() {
        source = json!({});
    }
    let tried = if truthy(&t["_semantic_tried"]) {
        list(&t["_semantic_tried"])
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    } else {
        entries(&source)
            .map(|(n, _)| n.clone())
            .collect::<HashSet<_>>()
    };
    let reread = truthy(&t["items"]) || truthy(&t["recovered"]);
    let wanted = entries(&chosen)
        .filter(|(n, _)| reread || !tried.contains(*n))
        .map(|(n, _)| n.clone())
        .collect::<BTreeSet<_>>();
    if !wanted.is_empty() || reread {
        let new = evidence::material_items(q, t, &wanted)?;
        source.as_object_mut().unwrap().extend(
            new.as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.clone())),
        );
    }
    t["_semantic_items"] = source.clone();
    let mut group = json!({});
    let deadline = Instant::now()
        + Duration::from_secs(st.values["local_model_timeout"].as_u64().unwrap_or(30));
    let mut process = |group: &Value, task: &mut Value| {
        let first = match ballot::read(local, st, group, false, deadline) {
            Ok(v) => v,
            Err(e) => {
                task["_semantic_error"] = format!("本地原文复核未完成：{e}").into();
                return;
            }
        };
        let mut different = json!({});
        for (n, v) in entries(&first) {
            if v["letter"] != chosen[n] {
                different[n] = group[n].clone()
            }
        }
        let second = if truthy(&different) {
            ballot::read(local, st, &different, true, deadline).unwrap_or_else(|e| {
                task["_semantic_error"] = format!("本地换序复核未完成：{e}").into();
                json!({})
            })
        } else {
            json!({})
        };
        for (n, v) in entries(&first) {
            if v["letter"] == chosen[n] {
                report.checked[n] = v.clone();
            } else {
                let mut finding = v.clone();
                finding["confirmed"] =
                    (second.get(n).is_some() && second[n]["letter"] == v["letter"]).into();
                report.disputes[n] = finding;
            }
        }
    };
    for n in number_keys(&chosen) {
        let Some(v) = source.get(&n) else { continue };
        if v["options"].get(s(&chosen, &n)).is_none() || s(v, "passage").chars().count() > 14500 {
            continue;
        }
        if truthy(&group)
            && (matches!(kind.as_str(), "阅读理解" | "七选五")
                || entries(&group).count() >= 5
                || batch_size(&group, v) > 17000)
        {
            process(&group, t);
            group = json!({});
            if truthy(&t["_semantic_error"]) {
                break;
            }
        }
        group[n] = v.clone();
    }
    if truthy(&group) {
        process(&group, t);
    }
    if kind == "七选五" {
        collisions(&chosen, &mut report.checked, &mut report.disputes);
    }
    report.unchecked = number_keys(&chosen)
        .into_iter()
        .filter(|n| report.checked.get(n).is_none() && report.disputes.get(n).is_none())
        .collect();
    Ok(report)
}
/// What was confirmed or could not be checked, and separately the disagreements
/// a teacher should look at. A question nobody re-read is not a disagreement.
pub fn assessment(summary: &str, report: &Report, source: &Value, blanks: bool) -> (Vec<String>, Vec<String>) {
    let final_answers = keys::summary_answers(summary, blanks);
    let mut notes = vec![];
    let mut warnings = vec![];
    let mut agree = vec![];
    let mut pictured = vec![];
    for (n, it) in entries(&report.checked).chain(entries(&report.disputes)) {
        let collision = s(it, "collision");
        if !collision.is_empty() {
            let warning = format!("{collision}，原文复核未定");
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
            continue;
        }
        let letter = s(it, "letter");
        let answer = final_answers[n].as_str().unwrap_or("待定");
        if picture::agrees(answer, letter, blanks) {
            if truthy(&it["picture"]) { &mut pictured } else { &mut agree }.push(n.clone());
            continue;
        }
        if it["upheld"] == "source" {
            notes.push(format!("第{n}题复核另选 {letter}，原题答案或红笔订正支持 {answer}，不改"));
            continue;
        }
        if truthy(&it["upheld"]) {
            notes.push(format!("第{n}题看原图独立作答选 {letter}，判决维持 {answer}"));
            continue;
        }
        let strength = if truthy(&it["picture"]) {
            "看原图独立作答选"
        } else if truthy(&it["confirmed"]) {
            "两次原文复核均倾向"
        } else {
            "本地复核有分歧，待核对"
        };
        warnings.push(format!(
            "第{n}题讲解 {answer}；{strength} {letter}：“{}”（{}）",
            s(it, "quote"),
            s(it, "reason")
        ));
    }
    for (way, agreed) in [("本地按原文", agree), ("看原图独立", pictured)] {
        if !agreed.is_empty() {
            notes.push(format!("{way}复核相符：第{}题", numbers(agreed).join("、")));
        }
    }
    for (reason, present) in [("缺本卷完整定位", false), ("未得到可核实的引文", true)]
    {
        let ns = report
            .unchecked
            .iter()
            .filter(|n| source.get(*n).is_some() == present)
            .cloned()
            .collect::<Vec<_>>();
        if !ns.is_empty() {
            notes.push(format!("第{}题原文语义未核对（{reason}）", ns.join("、")));
        }
    }
    (notes, warnings)
}
