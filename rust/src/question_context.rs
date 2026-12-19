//! Rebuild the conversation and its numbered source photos at the time a student asked.
use crate::{
    cursor::ledger::{answers_before, event_timestamp},
    photo_catalog, quotes,
    store::{Store, rows},
};
use chrono::{Local, SecondsFormat, TimeDelta, TimeZone};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

mod quoted_photos;

const HISTORY_FIELDS: &str = "id, student, group_name, answer, answer_messages, sent_segments, summary, kind, targets, plan, context_plan, status, created_at, sent_at";
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn stamp(v: &Value) -> Option<f64> {
    v.as_f64()
        .filter(|f| f.is_finite())
        .or_else(|| event_timestamp(s(v)))
}

fn sources(db: &Connection, source: &Value, with_photos: bool) -> rusqlite::Result<Vec<Value>> {
    let mut wanted: HashSet<i64> = items(&source["words"])
        .iter()
        .filter_map(Value::as_i64)
        .collect();
    if with_photos {
        wanted.extend(items(&source["images"]).iter().filter_map(Value::as_i64));
    }
    if wanted.is_empty() {
        return Ok(vec![]);
    }
    let mut parts = rows(
        db,
        "SELECT id,question_id,kind,text,role,image_path,quote,seen_at FROM messages WHERE question_id=? AND role='student' ORDER BY id",
        params![source["source"].as_i64()],
    )?;
    parts.retain(|part| part["id"].as_i64().is_some_and(|mid| wanted.contains(&mid)));
    Ok(parts)
}

pub struct Evidence {
    pub parts: Vec<Value>,
    pub history: Vec<Value>,
    pub catalog: Vec<Value>,
    pub plan: Value,
    pub own_ids: BTreeSet<i64>,
}

fn marking_reply_source(
    db: &Connection,
    row: &Value,
    parts: &[Value],
    names: &[String],
) -> rusqlite::Result<Option<i64>> {
    let mut has_words = false;
    for p in parts.iter().filter(|p| p["role"] != "context") {
        let words = p["student_text"].as_str().unwrap_or_else(|| s(&p["text"]));
        if p["role"] != "student"
            || p["kind"] != "text"
            || crate::intake_text::declines_explanation(words)
        {
            return Ok(None);
        }
        has_words |= !words.trim().is_empty();
    }
    if !has_words {
        return Ok(None);
    }
    db.query_row(
        "SELECT id FROM (SELECT id,kind FROM questions WHERE group_name=?1
         AND student IN (SELECT value FROM json_each(?2)) AND status='SENT' AND id<?3
         AND unixepoch(?4)-unixepoch(sent_at) BETWEEN 0 AND 3600
         ORDER BY julianday(sent_at) DESC,id DESC LIMIT 1) WHERE kind IN ('请先批改','确认批改')",
        params![
            s(&row["group_name"]),
            json!(names).to_string(),
            row["id"].as_i64(),
            s(&row["created_at"])
        ],
        |r| r.get(0),
    )
    .optional()
}

pub fn before_photo_reviews(
    store: &Store,
    row: &Value,
    self_name: &str,
    message_limit: i64,
) -> Result<Evidence, Box<dyn std::error::Error>> {
    let db = store.connection();
    let id = row["id"].as_i64().ok_or("missing ticket id")?;
    let group = s(&row["group_name"]);
    let mut parts = rows(
        db,
        "SELECT id,question_id,kind,text,role,image_path,quote,seen_at FROM messages WHERE question_id=? ORDER BY (role='context') DESC,id",
        [id],
    )?;
    let new_input = !parts.is_empty();
    let makeup = store
        .get(&format!("photo_sources:{id}"))?
        .unwrap_or(Value::Null);
    if makeup.is_object() {
        let mut extra = sources(db, &makeup, true)?;
        extra.append(&mut parts);
        parts = extra;
    }
    let linked = quotes::resolve(db, self_name, message_limit, row, &mut parts)?;
    let start = stamp(&row["created_at"])
        .and_then(|sec| Local.timestamp_opt(sec.floor() as i64, 0).single())
        .unwrap_or_else(Local::now);
    let since = (start - TimeDelta::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, false);
    let names = crate::cursor::reader_roles::history_names(db, group, s(&row["student"]))?;
    let marking_reply = marking_reply_source(db, row, &parts, &names)?;
    let mut history = rows(
        db,
        &format!(
            "SELECT {HISTORY_FIELDS} FROM questions WHERE group_name=? AND student IN (SELECT value FROM json_each(?)) AND id<? AND created_at>=? ORDER BY id DESC LIMIT 50"
        ),
        params![group, json!(names).to_string(), id, since],
    )?;
    let mut have: BTreeSet<i64> = history.iter().filter_map(|r| r["id"].as_i64()).collect();
    let mut own_ids = have.clone();
    own_ids.insert(id);
    let background = (makeup["background"] == true).then(|| makeup["source"].as_i64()).flatten();
    for extra in linked.iter().copied().chain(background).chain(marking_reply) {
        if extra != id
            && !have.contains(&extra)
            && let Some(record) = rows(
                db,
                &format!("SELECT {HISTORY_FIELDS} FROM questions WHERE id=?"),
                [extra],
            )?
            .pop()
        {
            history.push(record);
            have.insert(extra);
        }
    }
    history.sort_by_key(|r| r["id"].as_i64());
    if makeup.is_object() && !new_input {
        history.clear();
    }
    // The words of the ticket made up for were written before it was answered. What has been
    // explained by now is what the make-up must not repeat.
    let cutoff = parts
        .iter()
        .filter(|p| background.is_none() || p["question_id"].as_i64() == Some(id))
        .find(|p| p["role"] != "context" && !s(&p["seen_at"]).is_empty())
        .map(|p| s(&p["seen_at"]))
        .unwrap_or("");
    let cutoff_stamp = event_timestamp(cutoff);
    let history_ids: Vec<_> = history.iter().filter_map(|r| r["id"].as_i64()).collect();
    let mut confirmed: HashMap<i64, Vec<String>> = HashMap::new();
    for e in answers_before(db, group, cutoff, Some(&history_ids), None)? {
        if let Some(qid) = e["question_id"].as_i64() {
            confirmed
                .entry(qid)
                .or_default()
                .push(s(&e["text"]).to_owned());
        }
    }
    let mut turns = Vec::new();
    let mut photos = Vec::new();
    for old in &history {
        let qid = old["id"].as_i64().ok_or("invalid historical ticket id")?;
        let mut asked = rows(
            db,
            "SELECT id,question_id,kind,text,role,image_path,quote FROM messages WHERE question_id=? ORDER BY id",
            [qid],
        )?;
        if (asked.is_empty() || background == Some(qid) && !asked.iter().any(|p| p["kind"] == "text"))
            && let Some(source) = store.get(&format!("photo_sources:{qid}"))?
        {
            asked.extend(sources(db, &source, false)?);
        }
        if !names.iter().any(|n| n == s(&old["student"])) || old["group_name"] != row["group_name"] {
            asked.clear();
        }
        if linked.contains(&qid) && !asked.iter().any(|p| p["kind"] == "image") {
            quoted_photos::verify_print(store, row, old, &mut parts)?;
        }
        let status = s(&old["status"]);
        // The student asked while the program was making up for a page by itself: the answer
        // must know what went out in between.
        let made_up = store
            .get(&format!("photo_sources:{qid}"))?
            .is_some_and(|v| v["late_original"] == true);
        let partial = !matches!(status, "SENT" | "HUMAN")
            || linked.contains(&qid)
            || (status == "SENT"
                && !made_up
                && !stamp(&old["sent_at"])
                    .zip(cutoff_stamp)
                    .is_some_and(|(sent, limit)| sent <= limit));
        let mut delivered = if partial {
            confirmed.remove(&qid).unwrap_or_default()
        } else {
            vec![]
        };
        if partial && delivered.is_empty() {
            delivered.extend(
                parts
                    .iter()
                    .filter(|p| {
                        p["quoted"]["source"] == "answer" && p["quoted"]["question_id"] == qid
                    })
                    .map(|p| s(&p["quoted"]["text"]).to_owned()),
            );
        }
        photos.extend(asked.iter().filter(|p| p["kind"] == "image").cloned());
        turns.push(
            json!({"id":qid,"parts":asked,"partial":partial,"delivered":!delivered.is_empty(),
            "answer":if partial{delivered.join("\n\n")}else{s(&old["answer"]).to_owned()},
            "summary":if partial{""}else{s(&old["summary"])},"kind":s(&old["kind"]),
            "targets":s(&old["targets"]),"status":status,"at":s(&old["created_at"]),
            "plan":s(&old["plan"]),"context_plan":s(&old["context_plan"])}),
        );
    }
    photos.extend(parts.iter().filter(|p| p["kind"] == "image").cloned());
    let catalog = photo_catalog::assemble(db, row, photos, &parts, &makeup)?;
    let mut result = Evidence {
        parts,
        history: turns,
        catalog: catalog.pictures,
        plan: catalog.context,
        own_ids,
    };
    if let Some(source) = background {
        result.plan["cache_photo_makeup"] = true.into();
        if makeup["late_original"] == true {
            result.plan["late_original"] = true.into();
        }
        result.plan["source_question_ids"] = json!([source]);
    }
    if let Some(source) = marking_reply {
        result.plan["marking_reply_to"] = source.into();
        result.own_ids.insert(source);
    }
    result.update_numbered_sources();
    Ok(result)
}

impl Evidence {
    /// The Python reference reuses the same source objects in the catalog and
    /// conversation. Reflect catalog enrichment only on the selected occurrence.
    pub fn update_numbered_sources(&mut self) {
        let known: HashMap<_, _> = self
            .catalog
            .iter()
            .filter_map(|p| Some((p["id"].as_i64()?, p)))
            .collect();
        for p in self
            .history
            .iter_mut()
            .flat_map(|h| h["parts"].as_array_mut().into_iter().flatten())
            .chain(&mut self.parts)
        {
            if let Some(photo) = p["id"].as_i64().and_then(|id| known.get(&id)) {
                for name in [
                    "image_number",
                    "image_path",
                    "text",
                    "crop_source_id",
                    "crop_source_question",
                ] {
                    if let Some(v) = photo.get(name) {
                        p[name] = v.clone();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_ticket_024_historical_quoted_request_does_not_bind_unrelated_companion_page() {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let db = store.connection();
        db.execute("INSERT INTO questions(id,group_name,student,kind,created_at,sent_at,status) VALUES(1,'Example group','Learner','阅读理解','2026-01-15T09:00:00+09:00','2026-01-15T09:01:00+09:00','SENT')", []).unwrap();
        for (id, text) in [
            (10, "The volunteers worked together to restore coastal habitat for the birds."),
            (11, "17. What can volunteers learn from restoring coastal habitat?"),
            (12, ""),
        ] {
            db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,text,seen_at) VALUES(?,1,'Example group','Learner','left','student','image',?,'2026-01-15T09:00:00+09:00')", params![id,text]).unwrap();
        }
        let historical_quote = json!({"sender":"Teacher","text":"先前另外一份材料中，第17题有什么疑问？"});
        db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,text,quote,seen_at) VALUES(13,1,'Example group','Learner','left','student','text','第17题怎么做',?,'2026-01-15T09:00:00+09:00')", [historical_quote.to_string()]).unwrap();
        let row = json!({"id":2,"group_name":"Example group","student":"Learner","created_at":"2026-01-15T10:00:00+09:00"});
        let evidence = before_photo_reviews(&store, &row, "Teacher", 1500).unwrap();
        let q = json!({"history":evidence.history,"image_catalog":evidence.catalog,"parts":[{"id":20,"role":"student","kind":"text","student_text":"这一点还是没明白",
            "quoted":{"source":"answer","exact":true,"question_id":1,"text":"第17题，先看主语再核对原文。"}}]});
        let t = json!({"type":"阅读理解","targets":"17","images":[]});
        let resolved = crate::planning::quoted::reading(&q, &t).unwrap();
        // The OCR-empty third page was part of the upload burst, but the following
        // quoted question does not establish that this page belongs to question 17.
        assert_eq!(resolved["images"], json!([1, 2]));
    }
}
