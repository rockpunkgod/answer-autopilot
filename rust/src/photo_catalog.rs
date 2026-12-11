//! Stable image numbers shared by question planning, retries and recovered questions.
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;

pub struct Catalog {
    pub pictures: Vec<Value>,
    pub context: Value,
}

pub fn assemble(
    db: &Connection,
    row: &Value,
    history_and_current: Vec<Value>,
    parts: &[Value],
    makeup: &Value,
) -> rusqlite::Result<Catalog> {
    let mut context = row["context_plan"]
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if let Some(original) = makeup["remaining_plan"].as_object()
        && context["remaining_makeup"] != true
    {
        context.as_object_mut().unwrap().extend(original.clone());
    }
    let saved = context["catalog_ids"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let known: HashMap<i64, &Value> = history_and_current
        .iter()
        .filter_map(|p| Some((p["id"].as_i64()?, p)))
        .collect();
    let saved_numbers: HashMap<i64, usize> = saved
        .iter()
        .enumerate()
        .filter_map(|(i, id)| Some((id.as_i64()?, i + 1)))
        .collect();
    let mut pictures = if !saved.is_empty() {
        let mut result = vec![];
        let mut find = db.prepare_cached(
            "SELECT m.id,m.question_id,m.kind,m.text,m.image_path FROM messages m JOIN questions q ON q.id=m.question_id
             WHERE m.id=? AND q.group_name=? AND q.student=? AND m.kind='image' AND
             (q.id<=? OR (m.role='context' AND m.side='left' AND m.sender=? AND m.group_name=?
             AND julianday(m.seen_at)<=julianday(?)))")?;
        for mid in &saved {
            let Some(id) = mid.as_i64() else {
                continue;
            };
            if let Some(part) = known.get(&id) {
                result.push((*part).clone());
                continue;
            }
            let group = row["group_name"].as_str();
            let student = row["student"].as_str();
            let binding = params![
                id,
                group,
                student,
                row["id"].as_i64(),
                student,
                group,
                row["created_at"].as_str()
            ];
            let part = find
                .query_row(binding, |r| {
                    Ok(json!({
                        "id":r.get::<_,i64>(0)?, "question_id":r.get::<_,Option<i64>>(1)?,
                        "kind":r.get::<_,String>(2)?, "text":r.get::<_,Option<String>>(3)?,
                        "image_path":r.get::<_,Option<String>>(4)?
                    }))
                })
                .optional()?;
            if let Some(part) = part {
                result.push(part);
            }
        }
        result
    } else if makeup.is_object() {
        let mut result = vec![];
        for id in makeup["images"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
        {
            if let Some(part) = known.get(&id) {
                result.push((*part).clone());
            }
        }
        result.extend(
            parts
                .iter()
                .filter(|p| p["kind"] == "image" && p["question_id"] == row["id"])
                .cloned(),
        );
        result
    } else {
        history_and_current
    };
    if makeup.is_object() && context.get("photo_makeup_of").is_none() {
        context["photo_makeup_of"] = makeup["source"].clone();
    }
    // A repeated source in a recovered order refers to the same message object.
    // The reference writes its final number into all such references.
    let mut last_number = HashMap::new();
    for (i, p) in pictures.iter().enumerate() {
        if let Some(id) = p["id"].as_i64() {
            last_number.insert(id, saved_numbers.get(&id).copied().unwrap_or(i + 1));
        }
    }
    for part in &mut pictures {
        if let Some(n) = part["id"].as_i64().and_then(|id| last_number.get(&id)) {
            part["image_number"] = json!(n);
        }
    }
    Ok(Catalog { pictures, context })
}
