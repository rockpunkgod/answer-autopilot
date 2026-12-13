//! Durable stages around the single UI submission in delivery.send_due.
use super::ledger::{self, Receipt, decode, kv, put};
use rusqlite::{Connection, OptionalExtension, Result, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

pub fn pending_key(id: i64) -> String {
    format!("delivery_pending:{id}")
}
pub fn confirmed_key(id: i64) -> String {
    format!("delivery_confirmed:{id}")
}

fn id(row: &Value) -> Result<i64> {
    row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn index(v: &Value) -> i64 {
    v["sent_segments"].as_i64().unwrap_or(0)
}

pub struct Intent<'a> {
    pub kind: &'a str,
    pub text: &'a str,
    pub before: &'a Value,
    pub posted: bool,
    pub retry_draft: Option<&'a str>,
    pub freeze: Option<&'a [String]>,
    pub epoch: f64,
    pub iso: &'a str,
}

pub fn prepare(db: &mut Connection, row: &Value, intent: &Intent<'_>) -> Result<Option<Value>> {
    let q = id(row)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if intent.kind == "answer" {
        let frozen = intent.freeze.map(|items| json!(items).to_string());
        let changed=tx.execute("UPDATE questions SET status='SENDING', send_started_at=COALESCE(send_started_at,?), answer_messages=COALESCE(?,answer_messages) WHERE id=? AND status=? AND updated_at=?",
            params![intent.iso,frozen,q,text(row,"status"),row["updated_at"].as_f64()])?;
        if changed == 0 {
            return Ok(None);
        }
    }
    // DB reader observations are eligible only beyond this durable watermark.
    let reader_after_id: i64 = tx.query_row(
        "SELECT COALESCE(MAX(id),0) FROM messages WHERE group_name=?",
        [text(row, "group_name")],
        |r| r.get(0),
    )?;
    let mut value = json!({"kind":intent.kind,"index":index(row),"text":intent.text,"before":intent.before,
                       "phase":"prepared","composer_posted":intent.posted,"at":intent.epoch,
                       "reader_after_id":reader_after_id});
    if let Some(digest) = intent.retry_draft {
        value["retry_draft"] = digest.into();
    }
    put(&tx, &pending_key(q), &value)?;
    tx.commit()?;
    Ok(Some(value))
}

pub enum Advance {
    Typed,
    Submitting(Option<String>),
}
pub enum AdvanceResult {
    Updated(Value),
    Withdrawn(String),
}

pub fn advance(
    db: &mut Connection,
    q: i64,
    expected: &Value,
    stage: Advance,
) -> Result<AdvanceResult> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let live: Option<(String, i64)> = tx
        .query_row(
            "SELECT status,COALESCE(sent_segments,0) FROM questions WHERE id=?",
            [q],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (status, sent) = live.unwrap_or_else(|| ("GONE".into(), 0));
    let key = pending_key(q);
    if matches!(status.as_str(), "SKIPPED" | "IGNORED" | "HUMAN" | "GONE")
        || (expected["kind"] == "answer" && (status != "SENDING" || expected["index"] != sent))
        || kv(&tx, &key)?.as_ref() != Some(expected)
    {
        return Ok(AdvanceResult::Withdrawn(status));
    }
    let mut new = expected.clone();
    match stage {
        Advance::Typed => new["composer_posted"] = true.into(),
        Advance::Submitting(digest) => {
            new["phase"] = "submitting".into();
            new["composer_posted"] = true.into();
            if let Some(digest) = digest {
                new["draft_digest"] = digest.into();
            }
        }
    }
    put(&tx, &key, &new)?;
    tx.commit()?;
    Ok(AdvanceResult::Updated(new))
}

pub fn clear_withdrawn(db: &mut Connection, q: i64, expected: &Value) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let key = pending_key(q);
    if kv(&tx, &key)?.as_ref() == Some(expected) {
        tx.execute("DELETE FROM kv WHERE key=?", [key])?;
    }
    tx.commit()
}

pub(crate) fn confirm_units(tx: &Transaction<'_>, row: &Value, done: i64) -> Result<()> {
    let s = text(row, "context_plan");
    let mut ctx = if s.is_empty() { json!({}) } else { decode(s)? };
    let Some(units) = ctx["writing_units"].as_array_mut() else {
        return Ok(());
    };
    let q = id(row)?;
    let mut changed = false;
    for unit in units {
        let end = unit["delivery_end"].as_i64().unwrap_or(0);
        if unit["status"] != "pending" || end <= 0 || end > done {
            continue;
        }
        unit["status"] = "answered".into();
        changed = true;
        if unit["origin"] == q {
            continue;
        }
        let origin = unit["origin"]
            .as_i64()
            .ok_or(rusqlite::Error::InvalidQuery)?;
        let prior: Option<Option<String>> = tx
            .query_row(
                "SELECT context_plan FROM questions WHERE id=? AND group_name=? AND student=?",
                params![origin, text(row, "group_name"), text(row, "student")],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(prior) = prior {
            let mut parent = decode(prior.as_deref().filter(|s| !s.is_empty()).unwrap_or("{}"))?;
            if let Some(existing) = parent["writing_units"].as_array_mut() {
                for old in existing {
                    if ["origin", "unit", "source_draft"]
                        .iter()
                        .all(|&k| old[k] == unit[k])
                    {
                        old["status"] = "answered".into();
                    }
                }
            }
            tx.execute(
                "UPDATE questions SET context_plan=? WHERE id=?",
                params![parent.to_string(), origin],
            )?;
        }
    }
    if changed {
        tx.execute(
            "UPDATE questions SET context_plan=? WHERE id=?",
            params![ctx.to_string(), q],
        )?;
    }
    Ok(())
}

#[derive(PartialEq, Eq, Debug)]
pub enum Confirmation {
    Current,
    Superseded,
}

pub fn confirm_at(
    db: &mut Connection,
    row: &Value,
    kind: &str,
    body: &str,
    at: &str,
    epoch: f64,
) -> Result<Confirmation> {
    let q = id(row)?;
    let done = index(row);
    let receipt = Receipt {
        group: text(row, "group_name"),
        text: body,
        question_id: Some(q),
        index: Some(done),
        kind,
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if kind == "answer" {
        let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM questions WHERE id=? AND updated_at=? AND status IN ('ANSWERED','SENDING'))",
            params![q,row["updated_at"].as_f64()],|r|r.get(0))?;
        if !valid {
            ledger::append_at(&tx, &receipt, at)?;
            tx.commit()?;
            return Ok(Confirmation::Superseded);
        }
    }
    tx.execute(
        "DELETE FROM kv WHERE key IN (?,?)",
        params![format!("delivery_retry:{q}"), format!("delivery_hold:{q}")],
    )?;
    if kind == "ack" {
        tx.execute(
            "UPDATE questions SET ack_state='SENT', ack_at=? WHERE id=?",
            params![epoch, q],
        )?;
    } else {
        tx.execute(
            "UPDATE questions SET sent_segments=? WHERE id=?",
            params![done + 1, q],
        )?;
        confirm_units(&tx, row, done + 1)?;
        put(&tx, &confirmed_key(q), &json!(done + 1))?;
    }
    ledger::append_at(&tx, &receipt, at)?;
    tx.execute("DELETE FROM kv WHERE key=?", [pending_key(q)])?;
    tx.commit()?;
    Ok(Confirmation::Current)
}

/// Only the failed acknowledgment owns this retry. A later answer must
/// start with its own backoff even when earlier readback took ten minutes.
pub(super) fn fail_ack(tx: &Transaction<'_>, q: i64, expected: &Value) -> Result<bool> {
    let key = pending_key(q);
    if expected["kind"] != "ack" || kv(tx, &key)?.as_ref() != Some(expected) {
        return Ok(false);
    }
    if tx.execute(
        "UPDATE questions SET ack_state='FAILED' WHERE id=? AND ack_state='DUE'",
        [q],
    )? == 0 {
        return Ok(false);
    }
    tx.execute(
        "DELETE FROM kv WHERE key IN (?,?)",
        params![key, format!("delivery_retry:{q}")],
    )?;
    Ok(true)
}

#[derive(Debug, PartialEq)]
pub enum Recovery {
    Confirmed,
    Retry,
    Wait,
    SkipAck,
    Superseded,
}

/// Resolve a readback against the pending record that was active when it began.
/// The caller schedules the group after SkipAck and emits the corresponding activity event.
pub fn settle(
    db: &mut Connection,
    q: i64,
    pending: &Value,
    observed: Option<bool>,
    reader_recorded: bool,
    now: f64,
) -> Result<Recovery> {
    let key = pending_key(q);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if kv(&tx, &key)?.as_ref() != Some(pending) {
        return Ok(Recovery::Superseded);
    }
    if observed == Some(true) || reader_recorded {
        return Ok(Recovery::Confirmed);
    }
    if observed == Some(false) {
        if let Some(first) = pending["absent_at"].as_f64().filter(|t| *t != 0.0) {
            if now - first >= 20.0 {
                tx.execute("DELETE FROM kv WHERE key=?", [&key])?;
                tx.commit()?;
                return Ok(Recovery::Retry);
            }
        } else {
            let mut value = pending.clone();
            value["absent_at"] = now.into();
            put(&tx, &key, &value)?;
        }
        tx.commit()?;
        return Ok(Recovery::Wait);
    }
    let started = pending["at"].as_f64().filter(|t| *t != 0.0).unwrap_or(now);
    if now - started < 600.0 {
        if let Some(fields) = pending.as_object()
            && fields.contains_key("absent_at")
        {
            let mut fields = fields.clone();
            fields.remove("absent_at");
            put(&tx, &key, &Value::Object(fields))?;
            tx.commit()?;
        }
        return Ok(Recovery::Wait);
    }
    if pending["kind"] == "ack" {
        if !fail_ack(&tx, q, pending)? {
            return Ok(Recovery::Superseded);
        }
        tx.commit()?;
        return Ok(Recovery::SkipAck);
    }
    tx.execute("DELETE FROM kv WHERE key=?", [key])?;
    tx.commit()?;
    Ok(Recovery::Retry)
}
