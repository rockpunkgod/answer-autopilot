//! Strict reader evidence for short, addressed courier ACKs.
use super::{Result, journal, ledger, put, s, text_key};
use chrono::TimeZone;
use rusqlite::{Connection, params};
use serde_json::Value;

// A short ACK must not use the unanchored fuzzy paragraph search. OCR may
// lose the @ and the name/body separator, but not letters of the recipient.
fn exact_addressed_ack(body: &str, student: &str, observed: &str) -> bool {
    if student.is_empty() || crate::cursor::fingerprint::is_visual_sender(student) {
        return false;
    }
    let Some(rest) = body
        .strip_prefix(['@', '\u{ff20}'])
        .and_then(|s| s.strip_prefix(student))
    else {
        return false;
    };
    if !rest.starts_with(char::is_whitespace) || rest.trim().is_empty() {
        return false;
    }
    let actual = observed.trim();
    actual
        .strip_prefix(['@', '\u{ff20}'])
        .unwrap_or(actual)
        .strip_prefix(student)
        .is_some_and(|s| s.trim() == rest.trim())
}

fn ack_observation_time(clock: &str, seen_at: &str) -> Option<f64> {
    let (date, hour, minute) = crate::cursor::read_anchor::minute(clock, seen_at)?;
    let offset = *chrono::DateTime::parse_from_rfc3339(seen_at).ok()?.offset();
    offset
        .from_local_datetime(&date.and_hms_opt(hour, minute, 0)?)
        .single()
        .map(|d| d.timestamp() as f64)
}

// Require the whole captured pre-send tail, exactly once and in order;
// merely observing a new DB row after the watermark cannot establish this.
fn same_capture(r: &Value, anchor: &Value) -> bool {
    r["side"] == anchor["side"]
        && r["kind"] == anchor["kind"]
        && r["fingerprint"] == anchor["fingerprint"]
        && (r["side"] != "left" || r["sender"] == anchor["sender"])
        && r["cut"] != true
        && r["sender_cut"] != true
}

// Some(false): the whole capture ended at the reader's durable pre-send last
// row. Some(true): it occurred directly in this newly selected read sequence.
fn follows_capture(
    db: &Connection,
    group: &str,
    after_id: i64,
    tail: &[Value],
    view: &[Value],
    index: usize,
) -> Result<Option<bool>> {
    if tail.len() < 2 || tail.iter().any(|r| s(r, "fingerprint").is_empty()) {
        return Ok(None);
    }
    let anchor = tail.last().unwrap();
    if anchor["kind"] != "image" && s(anchor, "fingerprint").chars().count() < 8 {
        return Ok(None);
    }
    let mut st = db.prepare("SELECT side,kind,sender,fingerprint FROM messages WHERE group_name=? AND id<=? AND side IN ('left','right') AND role NOT IN ('context','record','recalled') ORDER BY id DESC LIMIT 32")?;
    let mut previous = st
        .query_map(params![group, after_id], |r| {
            Ok(serde_json::json!({
                "side": r.get::<_, Option<String>>(0)?,
                "kind": r.get::<_, Option<String>>(1)?,
                "sender": r.get::<_, Option<String>>(2)?,
                "fingerprint": r.get::<_, Option<String>>(3)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    previous.reverse();
    let old = previous.iter().collect::<Vec<_>>();
    let new = view
        .iter()
        .filter(|r| r["side"] != "center")
        .collect::<Vec<_>>();
    let matches = |rows: &[&Value]| {
        rows.windows(tail.len())
            .enumerate()
            .filter_map(|(i, window)| {
                window
                    .iter()
                    .zip(tail)
                    .all(|(r, a)| same_capture(r, a))
                    .then_some(i + tail.len())
            })
            .collect::<Vec<_>>()
    };
    let old_hits = matches(&old);
    let new_hits = matches(&new);
    let preceding = view[..index - 1]
        .iter()
        .filter(|r| r["side"] != "center")
        .count();
    if old_hits == [old.len()]
        && new_hits.is_empty()
        && !new.iter().any(|r| same_capture(r, anchor))
    {
        return Ok(Some(false));
    }
    if old_hits.is_empty()
        && new_hits.len() == 1
        && new_hits[0] <= preceding
        && new.iter().filter(|r| same_capture(r, anchor)).count() == 1
    {
        return Ok(Some(true));
    }
    Ok(None)
}

/// Called only after a successful read anchor (not first-read/resync), in the
/// same transaction that stores a complete right bubble. Its insertion time
/// alone is not send evidence: require a new adjacent chat clock, the exact
/// recipient/body, one occurrence and the durable pre-send watermark.
pub(in crate::cursor) fn remember(
    db: &rusqlite::Transaction<'_>,
    group: &str,
    view: &[Value],
    index: usize,
    mid: i64,
    seen_at: &str,
) -> Result<()> {
    let row = &view[index];
    if text_key(s(row, "text")).chars().count() >= 20 {
        return Ok(());
    }
    let Some(clock) = index.checked_sub(1).map(|i| &view[i]) else {
        return Ok(());
    };
    let Some(observed_minute) = (clock["side"] == "center" && clock["cut"] != true)
        .then(|| ack_observation_time(s(clock, "text"), seen_at))
        .flatten()
    else {
        return Ok(());
    };
    if row["cut"] == true || row["extra"]["quote"].is_object() {
        return Ok(());
    }
    let Some(seen) = ledger::event_timestamp(seen_at) else {
        return Ok(());
    };
    let mut stmt = db.prepare("SELECT q.id,q.student,k.value FROM questions q JOIN kv k ON k.key='delivery_pending:' || q.id WHERE q.group_name=? AND q.ack_state='DUE'")?;
    let mut candidates = vec![];
    for candidate in stmt.query_map([group], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (qid, student, raw) = candidate?;
        let pending = ledger::decode(&raw)?;
        let body = s(&pending, "text");
        if pending["phase"] != "submitting"
            || pending["kind"] != "ack"
            || !exact_addressed_ack(body, &student, s(row, "text"))
        {
            continue;
        }
        let Some(after_id) = pending["reader_after_id"].as_i64() else {
            continue;
        };
        let Some(prepared) = pending["at"].as_f64().filter(|t| *t > 0.0) else {
            continue;
        };
        let first_minute = (prepared / 60.0).floor() * 60.0;
        if mid <= after_id
            || seen < prepared
            || observed_minute < first_minute
            || observed_minute > seen
        {
            continue;
        }
        let before = &pending["before"];
        let tail = before["tail"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let Some(direct) = follows_capture(db, group, after_id, tail, view, index)? else {
            continue;
        };
        if before["version"] != 4
            || !direct && !s(row, "text").trim_start().starts_with(['@', '\u{ff20}'])
            || tail
                .iter()
                .any(|r| r["side"] == "right" && r["fingerprint"] == text_key(body))
            || view
                .iter()
                .filter(|r| {
                    r["side"] == "right"
                        && r["kind"] == "text"
                        && exact_addressed_ack(body, &student, s(r, "text"))
                })
                .count()
                != 1
        {
            continue;
        }
        // Do not use a replayed receipt seen in the same minute, or a matching
        // receipt already in the ledger for another ticket/attempt.
        let old = ledger::recent(db, group, 300)?.iter().any(|entry| {
            exact_addressed_ack(body, &student, s(entry, "text"))
                && ledger::event_timestamp(s(entry, "at")).is_some_and(|t| t >= first_minute)
        });
        let mut prior = db.prepare("SELECT text,seen_at FROM messages WHERE group_name=? AND side='right' AND kind='text' AND id<? ORDER BY id DESC LIMIT 60")?;
        let mut duplicate = false;
        for seen_row in prior.query_map(params![group, mid], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
            ))
        })? {
            let (text, seen) = seen_row?;
            if exact_addressed_ack(body, &student, text.as_deref().unwrap_or_default())
                && seen
                    .as_deref()
                    .and_then(ledger::event_timestamp)
                    .is_some_and(|t| t >= first_minute)
            {
                duplicate = true;
                break;
            }
        }
        if !old && !duplicate {
            candidates.push((qid, pending));
        }
    }
    if let [(qid, pending)] = candidates.as_mut_slice() {
        pending["reader_ack_id"] = mid.into();
        put(db, &journal::pending_key(*qid), pending)?;
    }
    Ok(())
}

pub(super) fn recorded(db: &Connection, row: &Value, body: &str, pending: &Value) -> Result<bool> {
    let Some(id) = pending["reader_ack_id"].as_i64() else {
        return Ok(false);
    };
    if pending["phase"] != "submitting"
        || pending["kind"] != "ack"
        || pending["reader_after_id"]
            .as_i64()
            .is_none_or(|after| id <= after)
    {
        return Ok(false);
    }
    // A recalled or reclassified row cannot confirm a pending receipt.
    let mut st = db.prepare("SELECT text FROM messages WHERE id=? AND group_name=? AND side='right' AND kind='text' AND role='self' AND quote IS NULL")?;
    let mut observations = st.query(params![id, s(row, "group_name")])?;
    let Some(observed) = observations.next()? else {
        return Ok(false);
    };
    let observed: Option<String> = observed.get(0)?;
    Ok(exact_addressed_ack(
        body,
        s(row, "student"),
        observed.as_deref().unwrap_or_default(),
    ))
}
