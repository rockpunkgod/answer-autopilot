use super::{UNRESOLVED_REMINDER, event, new_ticket, unresolved_reminder_intent};
use crate::{
    config::truthy,
    cursor::{journal, ledger, reader_roles},
    intake_text::{explicit_request, teacher_reminder},
    store::rows,
};
use rusqlite::{Result, Transaction, params};
use serde_json::Value;

pub(super) fn attach(
    tx: &Transaction<'_>,
    group: &str,
    student: &str,
    now: f64,
    at: &str,
) -> Result<i64> {
    // A more recent conversation (even a closed one) supersedes an earlier one.
    let latest = rows(
        tx,
        "SELECT * FROM questions WHERE group_name=? AND student=? ORDER BY id DESC LIMIT 1",
        params![group, student],
    )?
    .pop();
    if let Some(q) = latest {
        let id = q["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
        let status = q["status"].as_str().unwrap_or_default();
        if reader_roles::open(status) || status == "SENDING" {
            return Ok(id);
        }
        if status == "IGNORED"
            && q["updated_at"]
                .as_f64()
                .is_some_and(|t| (0.0..=86400.).contains(&(now - t)))
        {
            if q["reason"] == UNRESOLVED_REMINDER {
                return Ok(id);
            }
            if q["reason"] == "致谢或结束" && recoverable(tx, group, student, id, &q)? {
                // No material changed and the collection period already elapsed.
                tx.execute("UPDATE questions SET status='READY',reason=NULL,intent_result=NULL,next_try_at=0,last_error=NULL WHERE id=?",[id])?;
                event(
                    tx,
                    at,
                    group,
                    id,
                    "学生提醒后，核对原单发现仍有未答的提问，接回原单",
                )?;
                return Ok(id);
            }
        }
    }
    let id = new_ticket(tx, group, student, now, at)?;
    tx.execute(
        "UPDATE questions SET status='IGNORED',reason=?,intent_result=? WHERE id=?",
        params![
            UNRESOLVED_REMINDER,
            unresolved_reminder_intent().to_string(),
            id
        ],
    )?;
    event(tx, at, group, id, UNRESOLVED_REMINDER)?;
    Ok(id)
}

fn recoverable(
    tx: &Transaction<'_>,
    group: &str,
    student: &str,
    id: i64,
    q: &Value,
) -> Result<bool> {
    if [
        "sent_at",
        "send_started_at",
        "sent_segments",
        "answer",
        "answer_messages",
    ]
    .iter()
    .any(|k| truthy(&q[*k]))
        || ledger::kv(tx, &journal::confirmed_key(id))?
            .as_ref()
            .is_some_and(truthy)
        || ledger::kv(tx, &journal::pending_key(id))?.is_some()
        || ledger::kv(tx, &format!("sent_answer_receipts:{group}:{id}"))?
            .as_ref()
            .is_some_and(truthy)
    {
        return Ok(false);
    }
    let ledger = ledger::recent(tx, group, ledger::CAP as i64)?;
    if ledger
        .iter()
        .any(|r| r["question_id"] == id && r["kind"] == "answer")
    {
        return Ok(false);
    }
    let sources = rows(
        tx,
        "SELECT id,kind,text,quote,image_path,seen_at FROM messages WHERE question_id=? AND group_name=? AND sender=? AND side='left' AND role='student' ORDER BY id",
        params![id, group, student],
    )?;
    let Some(words) = sources
        .iter()
        .rev()
        .find(|p| {
            p["kind"] == "text"
                && (truthy(&p["quote"])
                    || !teacher_reminder(p["text"].as_str().unwrap_or_default()))
        })
    else {
        return Ok(false);
    };
    let request = words["text"].as_str().unwrap_or_default();
    let previous = sources
        .iter()
        .rev()
        .skip_while(|p| p["id"] != words["id"])
        .nth(1);
    if truthy(&words["quote"]) || !explicit_request(request, previous) {
        return Ok(false);
    }
    let later = rows(tx,
        "SELECT text,kind,role,quote,sender,seen_at FROM messages WHERE group_name=? AND id>? AND
         (side='right' OR role='staff' OR (sender=? AND role IN ('old','unattributed','recalled'))) ORDER BY id",
        params![group,words["id"].as_i64(),student])?;
    for m in later {
        let text = m["text"].as_str().unwrap_or_default();
        if matches!(
            m["role"].as_str(),
            Some("old" | "unattributed" | "recalled")
        ) {
            return Ok(false);
        }
        match recipient(tx, group, student, &m, &ledger, words)? {
            Recipient::Other => continue,
            Recipient::Conflict => return Ok(false),
            Recipient::Possible => (),
        }
        if m["kind"] == "text"
            && (reader_roles::explicit_teacher_ack(text)
                || ledger
                    .iter()
                    .any(|r| r["question_id"] == id && r["kind"] == "ack" && r["text"] == text))
        {
            continue;
        }
        // Without a confirmed recipient, even a short teacher answer (e.g. "选B") precludes replay.
        return Ok(false);
    }
    Ok(true)
}

enum Recipient {
    Other,
    Possible,
    Conflict,
}

fn recipient(
    tx: &Transaction<'_>,
    group: &str,
    student: &str,
    m: &Value,
    receipts: &[Value],
    source: &Value,
) -> Result<Recipient> {
    let ocr_space = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let text = m["text"].as_str().unwrap_or_default().trim_matches(ocr_space);
    let mut rest = text;
    let mut addressed = Vec::new();
    let mut all_other = true;
    while let Some(after) = rest.strip_prefix(['@', '＠']) {
        let end = after
            .find(|c: char| ocr_space(c) || "，,、:：@＠".contains(c))
            .unwrap_or(after.len());
        let name = &after[..end];
        if name.is_empty() {
            return Ok(Recipient::Possible);
        }
        all_other &= name != student && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM questions WHERE group_name=? AND student=?)",
                params![group, name],
                |r| r.get::<_, bool>(0),
            )?;
        addressed.push(name);
        rest =
            after[end..].trim_start_matches(|c: char| ocr_space(c) || "，,、:：".contains(c));
    }
    if rest.contains(['@', '＠']) {
        return Ok(Recipient::Possible);
    }
    if let Some(raw) = m["quote"].as_str().filter(|raw| !raw.is_empty()) {
        let Ok(quote) = serde_json::from_str::<Value>(raw) else { return Ok(Recipient::Conflict) };
        let (Some(name),Some(body)) = (quote["sender"].as_str(),quote["text"].as_str()) else { return Ok(Recipient::Conflict) };
        if body.is_empty() || !addressed.is_empty() && !addressed.contains(&name) {
            return Ok(Recipient::Conflict);
        }
        let verified = tx.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE group_name=? AND sender=? AND role='student' AND text=?)",
            params![group,name,body], |r| r.get::<_,bool>(0))?;
        return Ok(if name != student && all_other && verified { Recipient::Other } else { Recipient::Possible });
    }
    if !addressed.is_empty() {
        return Ok(if all_other { Recipient::Other } else { Recipient::Possible });
    }
    if m["role"] != "self" {
        return Ok(Recipient::Possible);
    }
    let start = ledger::event_timestamp_value(&source["seen_at"]);
    let end = ledger::event_timestamp_value(&m["seen_at"]);
    let mut found = false;
    for r in receipts.iter().filter(|r| r["text"] == text) {
        let Some(time) = ledger::event_timestamp_value(&r["at"]) else {
            continue;
        };
        if !start.zip(end).is_some_and(|(a, b)| (a..=b).contains(&time)) {
            continue;
        }
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM questions WHERE id=? AND group_name=? AND student!=?)",
            params![r["question_id"].as_i64(), group, student],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(Recipient::Possible);
        }
        found = true;
    }
    Ok(if found { Recipient::Other } else { Recipient::Possible })
}
