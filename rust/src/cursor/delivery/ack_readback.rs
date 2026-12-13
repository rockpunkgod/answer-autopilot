//! Strict reader evidence for short, addressed courier ACKs.
use super::{Result, journal, ledger, put, s, text_key};
use chrono::TimeZone;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::cursor::receipts::exact_addressed_ack;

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
    let mut st = db.prepare("SELECT side,kind,sender,fingerprint FROM screen_messages WHERE group_name=? AND id<=? AND side IN ('left','right') AND role NOT IN ('context','record','recalled') ORDER BY id DESC LIMIT 32")?;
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

// The reader hands ingest only its anchored delta. Reconstruct the prefix of
// that delta from committed history, keeping the on-screen cut flags in the
// delta itself. A tail may straddle the prepare watermark.
fn anchored_students(
    db: &Connection,
    group: &str,
    pending: &Value,
    tail: &[Value],
    view: &[Value],
    index: usize,
    mid: i64,
) -> Result<bool> {
    let mut stored = crate::store::rows(
        db,
        "SELECT id,side,kind,fingerprint,sender,role,seen_at FROM screen_messages
         WHERE group_name=? AND id<? AND role NOT IN ('context','record','recalled')
         ORDER BY id DESC LIMIT ?",
        params![group, mid, index + 32],
    )?;
    stored.reverse();
    let Some(start) = stored.len().checked_sub(index) else {
        return Ok(false);
    };
    if stored[start..].iter().zip(&view[..index]).any(|(a, b)| {
        a["side"] != b["side"] || a["kind"] != b["kind"] || a["fingerprint"] != b["fingerprint"]
    }) {
        return Ok(false);
    }
    let combined = stored[..start].iter().chain(view);
    let Some(after_tail) = crate::cursor::receipts::ack_tail_end(db, group, combined, tail)? else {
        return Ok(false);
    };
    let Some(gap_start) = after_tail.checked_sub(start) else {
        return Ok(false);
    };
    let clock = index
        .checked_sub(1)
        .is_some_and(|i| view[i]["side"] == "center");
    let Some(gap) = stored.get(after_tail..stored.len() - usize::from(clock)) else {
        return Ok(false);
    };
    if gap_start == 0
        && !s(&view[index], "text")
            .trim_start()
            .starts_with(['@', '＠'])
    {
        return Ok(false);
    }
    let watermark = pending["reader_after_id"].as_i64().unwrap();
    let prepared = pending["at"].as_f64().unwrap();
    Ok(gap.iter().zip(&view[gap_start..]).all(|(r, raw)| {
        r["side"] == "left"
            && r["role"] == "student"
            && raw["sender_cut"] != true
            && raw["sender"] == r["sender"]
            && r["id"].as_i64().is_some_and(|id| id > watermark)
            && ledger::event_timestamp(s(r, "seen_at")).is_some_and(|t| t >= prepared)
    }))
}

/// Called only after a successful read anchor (not first-read/resync), in the
/// same transaction that stores a complete right bubble.
pub(in crate::cursor) fn remember(
    db: &rusqlite::Transaction<'_>,
    group: &str,
    view: &[Value],
    index: usize,
    mid: i64,
    seen_at: &str,
    shared_ack: bool,
) -> Result<bool> {
    let row = &view[index];
    if text_key(s(row, "text")).chars().count() >= 20 {
        return Ok(false);
    }
    let clock = index
        .checked_sub(1)
        .map(|i| &view[i])
        .filter(|r| r["side"] == "center");
    let observed_minute = clock
        .filter(|r| r["cut"] != true)
        .and_then(|r| ack_observation_time(s(r, "text"), seen_at));
    if clock.is_some() && observed_minute.is_none() {
        return Ok(false);
    }
    if row["cut"] == true || row["extra"]["quote"].is_object() {
        return Ok(false);
    }
    let Some(seen) = ledger::event_timestamp(seen_at) else {
        return Ok(false);
    };
    let mut stmt = db.prepare_cached(&format!(
        "SELECT q.id,q.student,k.value {}",
        crate::cursor::ack_claim::pending_in_group(crate::cursor::ack_claim::Candidates::Submitted)
    ))?;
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
            || recorded(db, group, &student, body, &pending)?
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
            || observed_minute.is_some_and(|m| m < first_minute || m > seen)
        {
            continue;
        }
        let before = &pending["before"];
        let tail = before["tail"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let direct = if observed_minute.is_some()
            && let Some(direct) = follows_capture(db, group, after_id, tail, view, index)?
        {
            direct
        } else {
            if !anchored_students(db, group, &pending, tail, view, index, mid)? {
                continue;
            }
            true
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
        if !crate::cursor::receipts::prior_ack(db, group, &student, body, prepared, mid)? {
            candidates.push((
                qid,
                pending,
                crate::cursor::fingerprint::is_blank_sender(&student),
            ));
        }
    }
    if let [(qid, pending, blank_recipient)] = candidates.as_mut_slice()
        && (!shared_ack || *blank_recipient)
    {
        pending["reader_ack_id"] = mid.into();
        put(db, &journal::pending_key(*qid), pending)?;
        return Ok(true);
    }
    Ok(false)
}

pub(in crate::cursor) fn recorded(
    db: &Connection,
    group: &str,
    student: &str,
    body: &str,
    pending: &Value,
) -> rusqlite::Result<bool> {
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
    let mut observations = st.query(params![id, group])?;
    let Some(observed) = observations.next()? else {
        return Ok(false);
    };
    let observed: Option<String> = observed.get(0)?;
    Ok(exact_addressed_ack(
        body,
        student,
        observed.as_deref().unwrap_or_default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::receipts::ack_tail_end;
    use serde_json::json;

    #[test]
    fn fs_read_066_import_is_not_an_ack_anchor_or_a_new_chat_row() {
        use crate::cursor::reader_data::{boundary_matches, latest_on_screen};
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
        let db = store.connection();
        let g = "合成群";
        let tail = [
            json!({"side":"left","kind":"text","sender":"甲","fingerprint":"firstrequest"}),
            json!({"side":"left","kind":"text","sender":"甲","fingerprint":"secondrequest"}),
        ];
        for row in &tail {
            db.execute(
                "INSERT INTO messages(group_name,question_id,side,kind,sender,role,fingerprint)
                        VALUES(?,1,'left','text','甲','student',?)",
                params![g, s(row, "fingerprint")],
            )
            .unwrap();
        }
        let image = "INSERT INTO messages(group_name,question_id,side,kind,sender,role,fingerprint)
                     VALUES(?,1,'left','image','甲','student','samephoto')";
        db.execute(image, [g]).unwrap();
        store.put("cache_photo_part:3", &json!(true)).unwrap();
        let old = json!({"last_id":3});
        let latest = latest_on_screen(db, g).unwrap();
        assert_eq!(latest, 2);
        assert!(boundary_matches(db, g, &old, latest).unwrap());
        assert!(!boundary_matches(db, "另一群", &old, latest).unwrap());
        let ack = [
            json!({"side":"center"}),
            json!({"side":"right","kind":"text"}),
        ];
        assert_eq!(
            follows_capture(db, g, 3, &tail, &ack, 1).unwrap(),
            Some(false)
        );
        assert_eq!(
            super::super::legacy_boundary(db, g, 1).unwrap()["tail"],
            json!(tail)
        );

        // The real image posted subsequently invalidates the old capture.
        db.execute(image, [g]).unwrap();
        let latest = latest_on_screen(db, g).unwrap();
        assert_eq!(latest, 4);
        assert!(!boundary_matches(db, g, &old, latest).unwrap());
        assert_eq!(follows_capture(db, g, 4, &tail, &ack, 1).unwrap(), None);
    }

    #[test]
    fn fs_read_052_shared_ack_cannot_credit_a_named_recipient() {
        let mut store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
        let tx = store.connection_mut().transaction().unwrap();
        let group = "合成练习群";
        let at = "2026-01-10T10:10:13+09:00";
        tx.execute(
            "INSERT INTO questions(group_name,student,status,ack_state) VALUES(?,'收','READY','DUE')",
            [group],
        )
        .unwrap();
        let key = journal::pending_key(tx.last_insert_rowid());
        let view = [
            json!({"side":"left","kind":"text","sender":"收","fingerprint":"syntheticcontext"}),
            json!({"side":"left","kind":"text","sender":"收","fingerprint":"syntheticquestion"}),
            json!({"side":"center","kind":"text","text":"10:10"}),
            json!({"side":"right","kind":"text","text":"收到","fingerprint":"收到"}),
        ];
        // With the address and separator lost, this older submitted text also reads “收到”.
        let pending = json!({"kind":"ack","phase":"submitting","text":"＠收 到",
            "at":ledger::event_timestamp(at).unwrap(),"reader_after_id":0,
            "before":{"version":4,"tail":&view[..2]}});
        put(&tx, &key, &pending).unwrap();
        for row in &view {
            tx.execute(
                "INSERT INTO messages(group_name,side,kind,sender,fingerprint,text,seen_at) VALUES(?,?,?,?,?,?,?)",
                params![group,s(row,"side"),"text",s(row,"sender"),s(row,"fingerprint"),s(row,"text"),at],
            )
            .unwrap();
        }
        let mid = tx.last_insert_rowid();
        assert!(!remember(&tx, group, &view, 3, mid, at, true).unwrap());
        assert_eq!(ledger::kv(&tx, &key).unwrap().unwrap(), pending);
        // The same observation has a unique, valid capture if it is not a shared ACK.
        assert!(remember(&tx, group, &view, 3, mid, at, false).unwrap());
        assert_eq!(
            ledger::kv(&tx, &key).unwrap().unwrap()["reader_ack_id"],
            mid
        );
    }

    #[test]
    fn short_sender_fallback_is_only_for_capture_text() {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE kv(key TEXT PRIMARY KEY,value TEXT)", [])
            .unwrap();
        let tail = [
            json!({"side":"right","kind":"text","fingerprint":"knownparagraph"}),
            json!({"side":"left","kind":"text","fingerprint":"samequestion","sender":"甲乙"}),
        ];
        let mut observed = tail.clone();
        for (sender, expected) in [("丙丁", Some(2)), ("甲乙丙", None), ("", None)] {
            observed[1]["sender"] = json!(sender);
            assert_eq!(
                ack_tail_end(&db, "练习群", observed.iter(), &tail).unwrap(),
                expected
            );
            assert!(!exact_addressed_ack(
                "＠甲乙 收到",
                "甲乙",
                &format!("@{sender}收到")
            ));
        }
    }
}
