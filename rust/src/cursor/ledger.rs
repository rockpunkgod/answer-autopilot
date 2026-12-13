//! Persisted receipts confirmed by the sending worker. The read cursor cannot append.
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone};
use rusqlite::{
    Connection, OptionalExtension, Result, Transaction, params, params_from_iter, types::Type,
};
use serde_json::{Value, json};

pub const CAP: usize = 300;

pub(crate) fn decode(text: &str) -> Result<Value> {
    serde_json::from_str(text)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e)))
}

pub(crate) fn kv(db: &Connection, key: &str) -> Result<Option<Value>> {
    let raw: Option<String> = db
        .prepare_cached("SELECT value FROM kv WHERE key=?")?
        .query_row([key], |r| r.get(0))
        .optional()?;
    raw.as_deref().map(decode).transpose()
}

pub(crate) fn put(db: &Transaction<'_>, key: &str, value: &Value) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )?
    .execute(params![key, value.to_string()])?;
    Ok(())
}

fn list(db: &Connection, key: &str) -> Result<Vec<Value>> {
    match kv(db, key)? {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(entries)) => Ok(entries),
        Some(_) => Err(rusqlite::Error::InvalidQuery),
    }
}

pub struct Receipt<'a> {
    pub group: &'a str,
    pub text: &'a str,
    pub question_id: Option<i64>,
    pub index: Option<i64>,
    pub kind: &'a str,
}

pub fn append(tx: &Transaction<'_>, receipt: &Receipt<'_>) -> Result<i64> {
    append_at(
        tx,
        receipt,
        &Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
    )
}

pub fn append_at(tx: &Transaction<'_>, receipt: &Receipt<'_>, at: &str) -> Result<i64> {
    append_anchored_at(tx, receipt, at, None)
}

pub(super) fn append_anchored_at(
    tx: &Transaction<'_>,
    receipt: &Receipt<'_>,
    at: &str,
    anchor: Option<Value>,
) -> Result<i64> {
    let key = format!("send_ledger:{}", receipt.group);
    let mut entries = list(tx, &key)?;
    if let Some(question) = receipt.question_id
        && let Some(entry) = entries.iter().rev().find(|e| {
            e["question_id"] == question
                && e["kind"] == receipt.kind
                && e["index"].as_i64() == receipt.index
                && e["text"] == receipt.text
        })
    {
        return entry["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery);
    }
    let id = match entries.last() {
        Some(e) => e["id"]
            .as_i64()
            .and_then(|i| i.checked_add(1))
            .ok_or(rusqlite::Error::InvalidQuery)?,
        None => 1,
    };
    let mut entry = json!({"id":id,"at":at,"question_id":receipt.question_id,"index":receipt.index,
                        "kind":receipt.kind,"text":receipt.text});
    if let Some(anchor) = anchor {
        entry["ack_anchor"] = anchor;
    }
    entries.push(entry);
    for old in entries.drain(..entries.len().saturating_sub(CAP)) {
        if old["kind"] == "answer"
            && let Some(q) = old["question_id"].as_i64()
        {
            let archive = format!("sent_answer_receipts:{}:{q}", receipt.group);
            let mut prior = list(tx, &archive)?;
            prior.push(old);
            put(tx, &archive, &Value::Array(prior))?;
        }
    }
    put(tx, &key, &Value::Array(entries))?;
    Ok(id)
}

pub fn recent(db: &Connection, group: &str, n: i64) -> Result<Vec<Value>> {
    let mut entries = list(db, &format!("send_ledger:{group}"))?;
    let start = if n > 0 {
        entries.len().saturating_sub(n as usize)
    } else {
        entries.len().min(n.unsigned_abs() as usize)
    };
    Ok(entries.split_off(start))
}

pub fn event_timestamp(value: &str) -> Option<f64> {
    if let Ok(n) = value.trim().parse::<f64>() {
        return n.is_finite().then_some(n);
    }
    let normalize = value.replacen(' ', "T", 1);
    let normalized = if normalize.len() == 10 {
        format!("{normalize}T00:00:00")
    } else {
        normalize
    };
    if let Ok(d) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(d.timestamp() as f64 + f64::from(d.timestamp_subsec_micros()) / 1e6);
    }
    for pattern in [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M%z",
    ] {
        if let Ok(d) = DateTime::parse_from_str(&normalized, pattern) {
            return Some(d.timestamp() as f64 + f64::from(d.timestamp_subsec_micros()) / 1e6);
        }
    }
    for pattern in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(d) = NaiveDateTime::parse_from_str(&normalized, pattern) {
            let instant = Local.from_local_datetime(&d).earliest()?;
            return Some(
                instant.timestamp() as f64 + f64::from(instant.timestamp_subsec_micros()) / 1e6,
            );
        }
    }
    let date = NaiveDate::parse_from_str(&normalized, "%Y%m%d")
        .ok()?
        .and_hms_opt(0, 0, 0)?;
    Some(Local.from_local_datetime(&date).earliest()?.timestamp() as f64)
}

/// Old question timestamps are epoch seconds. More recent rows commonly carry ISO text.
pub fn event_timestamp_value(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|t| t.is_finite()),
        Value::String(s) => event_timestamp(s),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

pub fn answers_before(
    db: &Connection,
    group: &str,
    until: &str,
    question_ids: Option<&[i64]>,
    through: Option<i64>,
) -> Result<Vec<Value>> {
    read_answers_before(db, group, event_timestamp(until), question_ids, through)
}

pub fn answers_before_value(
    db: &Connection,
    group: &str,
    until: &Value,
    question_ids: Option<&[i64]>,
    through: Option<i64>,
) -> Result<Vec<Value>> {
    // Python's outer `if not until` also excludes numeric 0 and False.
    let cutoff = if until.as_f64() == Some(0.0) || until.as_bool() == Some(false) {
        None
    } else {
        event_timestamp_value(until)
    };
    read_answers_before(db, group, cutoff, question_ids, through)
}

fn read_answers_before(
    db: &Connection,
    group: &str,
    cutoff: Option<f64>,
    question_ids: Option<&[i64]>,
    through: Option<i64>,
) -> Result<Vec<Value>> {
    let Some(cutoff) = cutoff else {
        return Ok(Vec::new());
    };
    if matches!(question_ids, Some([])) {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "SELECT a.value FROM questions q JOIN kv a ON a.key='sent_answer_receipts:' || q.group_name || ':' || q.id WHERE q.group_name=?",
    );
    let mut values: Vec<rusqlite::types::Value> = vec![group.to_owned().into()];
    if let Some(ids) = question_ids {
        sql.push_str(" AND q.id IN (");
        sql.push_str(
            &std::iter::repeat_n("?", ids.len())
                .collect::<Vec<_>>()
                .join(","),
        );
        sql.push(')');
        values.extend(ids.iter().map(|id| rusqlite::types::Value::Integer(*id)));
    }
    if let Some(n) = through {
        sql.push_str(" AND q.id<=?");
        values.push(n.into());
    }
    sql.push_str(" UNION ALL SELECT value FROM kv WHERE key=?");
    values.push(format!("send_ledger:{group}").into());
    let mut stmt = db.prepare(&sql)?;
    let mut out = Vec::new();
    for raw in stmt.query_map(params_from_iter(values), |row| row.get::<_, String>(0))? {
        if let Value::Array(entries) = decode(&raw?)? {
            for e in entries {
                if e["kind"] == "answer"
                    && e["text"].is_string()
                    && let Some(q) = e["question_id"].as_i64()
                    && question_ids.is_none_or(|ids| ids.contains(&q))
                    && through.is_none_or(|n| q <= n)
                    && e["at"]
                        .as_str()
                        .and_then(event_timestamp)
                        .is_some_and(|t| t <= cutoff)
                {
                    out.push(e);
                }
            }
        }
    }
    out.sort_by_key(|e| e["id"].as_i64().unwrap_or(0));
    Ok(out)
}
