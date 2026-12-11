//! The worker's source material, rebuilt from the ticket and the student's original pages.
use crate::{
    config::{Settings, truthy},
    question_context,
    store::{Store, rows},
};
use answer_vision::{checked_papers, detector::PageOcr, photo_fragments};
use rusqlite::{params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

fn parsed(v: &Value) -> Value {
    v.as_str()
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}))
}
pub fn question_payload(
    store: &Store,
    row: &Value,
    settings: &Settings,
    thumbs_dir: &Path,
    ocr: &mut PageOcr,
    verified: &Value,
    cloze: &Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let teacher = settings
        .values
        .get("self_display_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut evidence = question_context::before_photo_reviews(
        store,
        row,
        teacher,
        settings.values["max_message_chars"]
            .as_i64()
            .unwrap_or(1500),
    )?;
    let own: HashSet<i64> = evidence.own_ids.iter().copied().collect();
    if evidence.catalog.iter().any(|p| {
        p["question_id"]
            .as_i64()
            .is_some_and(|id| own.contains(&id))
            && !truthy(&p["image_path"])
    }) {
        photo_fragments::restore_crops(&mut evidence.catalog, &own, thumbs_dir);
    }
    for p in &mut evidence.catalog {
        let key = checked_papers::page_digest(p);
        p["text"] = checked_papers::restore_option_labels(
            verified,
            &key,
            p["text"].as_str().unwrap_or_default(),
        )
        .into();
    }
    evidence.update_numbered_sources();
    let mut grading = parsed(&row["grading"]);
    if grading.is_object() && truthy(&grading["images"]) {
        grading =
            checked_papers::restore_grading(ocr, verified, cloze, &grading, &evidence.catalog);
    }
    let student = row["student"].as_str().unwrap_or_default();
    let student = if crate::cursor::fingerprint::is_visual_sender(student)
        || crate::cursor::fingerprint::is_blank_sender(student)
    {
        "同学"
    } else {
        student
    };
    let mut result = json!({"id":row["id"],"student":student,"parts":evidence.parts,"history":evidence.history,
        "image_catalog":evidence.catalog,"context_plan":evidence.plan,"grading":grading});
    if matches!(
        row["status"].as_str(),
        Some("CLASSIFIED" | "ANSWERING" | "ANSWERED" | "SENDING" | "SENT")
    ) {
        let intent = parsed(&row["intent_result"]);
        if intent["reading"].is_object() {
            result["reading"] = intent["reading"].clone();
        }
        if truthy(&intent) {
            result["intent"] = intent;
        }
    }
    attach_unchecked(store, row, &mut result)?;
    Ok(result)
}
fn attach_unchecked(
    store: &Store,
    row: &Value,
    payload: &mut Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let id = row["id"].as_i64().ok_or("missing ticket ID")?;
    let Some(origin) = store
        .get(&format!("supplement_of:{id}"))?
        .and_then(|v| v.as_i64())
        .filter(|n| 0 < *n && *n < id)
    else {
        return Ok(());
    };
    let Some(record) = store
        .get(&format!("writing_unchecked_job:{origin}"))?
        .filter(|r| r["child"] == id)
    else {
        return Ok(());
    };
    let ids: Vec<i64> = record["photos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_i64)
        .collect();
    payload["writing_recheck_photos"] = json!([]);
    if ids.is_empty() {
        return Ok(());
    }
    let markers = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT m.id,m.question_id,m.kind,m.text,m.role,m.image_path,m.seen_at FROM messages m JOIN questions q ON q.id=m.question_id WHERE m.id IN ({markers}) AND m.question_id=? AND q.group_name=? AND q.student=? AND m.kind='image' ORDER BY m.id"
    );
    let mut params: Vec<Sql> = ids.into_iter().map(Sql::Integer).collect();
    params.extend([
        Sql::Integer(origin),
        Sql::Text(row["group_name"].as_str().unwrap_or_default().into()),
        Sql::Text(row["student"].as_str().unwrap_or_default().into()),
    ]);
    let map: HashMap<i64, Value> = payload["image_catalog"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["id"].as_i64()?, p["image_number"].clone())))
        .collect();
    for mut source in rows(store.connection(), &sql, params_from_iter(params))? {
        let id = source["id"].as_i64().ok_or("invalid source ID")?;
        if let Some(n) = map.get(&id) {
            source["image_number"] = n.clone();
        } else {
            let catalog = payload["image_catalog"]
                .as_array_mut()
                .ok_or("missing photo catalog")?;
            source["image_number"] = (catalog.len() + 1).into();
            catalog.push(source.clone());
        }
        payload["parts"]
            .as_array_mut()
            .ok_or("missing student messages")?
            .push(source);
        payload["writing_recheck_photos"]
            .as_array_mut()
            .unwrap()
            .push(id.into());
    }
    Ok(())
}

#[cfg(test)]
use tests as answer_vision;
#[cfg(test)]
mod tests;
