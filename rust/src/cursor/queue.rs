//! Fair scheduling of courtesy receipts and answer paragraphs across enabled groups.
use super::ledger::{decode, kv, put};
use rusqlite::{Connection, Result, TransactionBehavior, params_from_iter, types::ValueRef};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub const KEY: &str = "delivery_queue_v1";
// Keep the status list outside the OR so questions_status can discard
// historical tickets before joining their delivery state, even for one group.
const ELIGIBLE: &str = "'ANSWERED','SENDING','READY','CLASSIFYING','CLASSIFIED','NEEDS_CONTEXT','ANSWERING'";
const OUTSTANDING: &str = "(status IN ('ANSWERED','SENDING') OR ack_state='DUE')";

fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn state(db: &Connection) -> Result<Value> {
    Ok(kv(db, KEY)?.unwrap_or_else(|| json!({})))
}

pub struct Schedule {
    pub ready: Map<String, Value>,
    pub due: Map<String, Value>,
}

pub fn schedule(
    db: &Connection,
    enabled: &[String],
    now: f64,
    delay: f64,
    summary_only: bool,
) -> Result<Schedule> {
    let mut ready = Map::<String, Value>::new();
    let mut due = Map::<String, Value>::new();
    if enabled.is_empty() {
        return Ok(Schedule { ready, due });
    }
    let saved = state(db)?;
    let columns = if summary_only {
        "q.id,q.group_name,q.student,q.status,q.ack_state,q.ack_at,q.sent_segments,q.created_at"
    } else {
        "q.*"
    };
    let marks = std::iter::repeat_n("?", enabled.len())
        .collect::<Vec<_>>()
        .join(",");
    // A partial answer holds the group for other answers. A different
    // student's due receipt can use the next turn between paragraphs.
    let sql=format!("SELECT {columns},review.value AS review_json,retry.value AS retry_json,restart.value AS restart_json,
        pending.key IS NOT NULL AS resolving FROM questions q
        LEFT JOIN kv review ON review.key='review:' || q.id LEFT JOIN kv retry ON retry.key='delivery_retry:' || q.id
        LEFT JOIN kv restart ON restart.key='deadline_from:' || q.id
        LEFT JOIN kv pending ON pending.key='delivery_pending:' || q.id
        WHERE q.status IN ({ELIGIBLE},'COLLECTING') AND q.group_name IN ({marks})
        AND CASE WHEN q.status='COLLECTING' THEN pending.key IS NOT NULL ELSE {OUTSTANDING} END
        ORDER BY resolving DESC,(q.status='SENDING') DESC,q.id");
    let mut st = db.prepare_cached(&sql)?;
    let status_col = st.column_index("status")?;
    let group_col = st.column_index("group_name")?;
    let resolving_col = st.column_index("resolving")?;
    let student_col = st.column_index("student")?;
    let ack_state_col = st.column_index("ack_state")?;
    let ack_at_col = st.column_index("ack_at")?;
    let names = st
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let fields = names.len() - 4;
    let mut rows = st.query(params_from_iter(enabled.iter()))?;
    let mut sending = HashSet::new();
    let mut resolving = HashSet::new();
    let mut students = HashSet::new();
    while let Some(row) = rows.next()? {
        // An answer part-way sent holds its group even while it is under review.
        let status: String = row.get(status_col)?;
        let group: String = row.get(group_col)?;
        // The previous draft or submission owns this group's composer
        // during readback, including when a receipt interrupted an answer.
        if resolving.contains(&group) {
            continue;
        }
        if row.get::<_, bool>(resolving_col)? {
            resolving.insert(group.clone());
        }
        // A supplement can put a ticket back into collection while its
        // receipt is unconfirmed. Keep this composer reserved, but never
        // send from COLLECTING. The settled ticket resumes its own readback.
        if status == "COLLECTING" {
            continue;
        }
        if status == "SENDING" {
            sending.insert(group.clone());
        }
        // A later receipt may not pass the same student's unfinished work,
        // even during review, backoff or a group cooldown.
        if !students.insert((group.clone(), row.get::<_, String>(student_col)?)) {
            continue;
        }
        if let Some(raw) = row.get::<_, Option<String>>(fields)?
            && !raw.is_empty()
            && truth(&decode(&raw)?)
        {
            continue;
        }
        let kind = if status != "SENDING" && row.get_ref(ack_state_col)? == ValueRef::Text(b"DUE") {
            "ack"
        } else {
            "answer"
        };
        if status != "SENDING" && kind == "answer" && sending.contains(&group) {
            continue;
        }
        let mut due_at = saved["not_before"]
            .get(&group)
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if let Some(raw) = row.get::<_, Option<String>>(fields + 1)?
            && !raw.is_empty()
        {
            due_at = due_at.max(decode(&raw)?["retry_at"].as_f64().unwrap_or(0.0));
        }
        if kind == "answer"
            && status == "ANSWERED"
            && let Some(ack) = row.get::<_, f64>(ack_at_col).ok().filter(|t| *t != 0.0)
        {
            due_at = due_at.max(ack + delay);
        }
        let earliest = due
            .get(&group)
            .and_then(Value::as_f64)
            .unwrap_or(due_at)
            .min(due_at);
        due.insert(group.clone(), earliest.into());
        if due_at <= now {
            if let Some(earlier) = ready.get(&group) {
                if kind != "ack"
                    || earlier["kind"] == "ack"
                    || earlier["row"]["status"] != "SENDING"
                    || earlier["row"]["sent_segments"].as_i64().unwrap_or(0) == 0
                {
                    continue;
                }
            }
            let mut obj = Map::with_capacity(fields);
            for (idx, k) in names[..fields].iter().enumerate() {
                let value = match row.get_ref(idx)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => n.into(),
                    ValueRef::Real(n) => n.into(),
                    ValueRef::Text(_) => row.get::<_, String>(idx)?.into(),
                    ValueRef::Blob(_) => {
                        return Err(rusqlite::Error::InvalidColumnType(
                            idx,
                            k.to_owned(),
                            rusqlite::types::Type::Blob,
                        ));
                    }
                };
                obj.insert(k.clone(), value);
            }
            // Both deadlines run from the ticket's start, or from a regeneration restart.
            let restart = match row.get::<_, Option<String>>(fields + 2)? {
                Some(raw) if !raw.is_empty() => decode(&raw)?.as_f64().unwrap_or(0.0),
                _ => 0.0,
            };
            let since = super::ledger::event_timestamp_value(&obj["created_at"])
                .unwrap_or(now)
                .max(restart);
            let mut job = json!({"kind":kind,"since":since});
            job["row"] = Value::Object(obj);
            ready.insert(group, job);
        }
    }
    Ok(Schedule { ready, due })
}

/// The group to send to on a send turn: any due "收到" before any answer paragraph, then the
/// ticket that started earliest (its deadlines come first), then the group name.
pub fn pick(ready: &Map<String, Value>) -> Option<&str> {
    pick_rotating(ready, &[])
}

pub(super) fn pick_rotating<'a>(
    ready: &'a Map<String, Value>,
    order: &[String],
) -> Option<&'a str> {
    let turn = |group: &str, job: &Value| {
        if job["kind"] == "ack" {
            0
        } else {
            order.iter().position(|g| g == group).map_or(0, |i| i + 1)
        }
    };
    let since = |job: &Value| job["since"].as_f64().unwrap_or(f64::INFINITY);
    ready
        .iter()
        .min_by(|(a, x), (b, y)| {
            (x["kind"] != "ack")
                .cmp(&(y["kind"] != "ack"))
                .then_with(|| turn(a, x).cmp(&turn(b, y)))
                .then(since(x).total_cmp(&since(y)))
                .then(a.cmp(b))
        })
        .map(|(group, _)| group.as_str())
}

pub fn jobs(
    db: &Connection,
    groups: &[String],
    now: f64,
    delay: f64,
    summary_only: bool,
) -> Result<Map<String, Value>> {
    Ok(schedule(db, groups, now, delay, summary_only)?.ready)
}

pub fn next_due(db: &Connection, groups: &[String], now: f64, delay: f64) -> Result<Option<f64>> {
    Ok(schedule(db, groups, now, delay, true)?
        .due
        .values()
        .filter_map(Value::as_f64)
        .reduce(f64::min))
}

pub fn next_job(
    db: &mut Connection,
    groups: &[String],
    now: f64,
    delay: f64,
) -> Result<Option<Value>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut ready = jobs(&tx, groups, now, delay, false)?;
    let mut s = state(&tx)?;
    let outstanding: HashSet<String> = tx
        .prepare_cached(&format!(
            "SELECT DISTINCT group_name FROM questions WHERE status IN ({ELIGIBLE}) AND {OUTSTANDING}"
        ))?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_>>()?;
    let mut order = Vec::<String>::new();
    if let Some(old) = s["order"].as_array() {
        for g in old.iter().filter_map(Value::as_str) {
            if outstanding.contains(g) && !order.iter().any(|v| v == g) {
                order.push(g.into());
            }
        }
    }
    for g in ready.keys() {
        if !order.contains(g) {
            order.push(g.clone());
        }
    }
    let ack = pick(&ready)
        .filter(|g| ready[*g]["kind"] == "ack")
        .map(str::to_owned);
    let result = ack.iter().chain(&order).find_map(|g| {
        ready.remove(g).map(|mut job| {
            job["group"] = g.clone().into();
            job
        })
    });
    s["order"] = json!(order);
    put(&tx, KEY, &s)?;
    tx.commit()?;
    Ok(result)
}

pub fn yielded(db: &mut Connection, group: &str, interval: f64, now: f64) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    yielded_in(&tx, group, interval, now)?;
    tx.commit()
}

pub(crate) fn yielded_in(
    tx: &rusqlite::Transaction<'_>,
    group: &str,
    interval: f64,
    now: f64,
) -> Result<()> {
    let mut s = state(tx)?;
    let mut order = s["order"].as_array().cloned().unwrap_or_default();
    order.retain(|g| g != group);
    order.push(group.into());
    s["order"] = order.into();
    s["not_before"][group] = (now + interval).into();
    put(tx, KEY, &s)
}
