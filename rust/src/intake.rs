//! Join consecutive student messages and persist each source with its ticket in one transaction.
use crate::{
    config::truthy,
    cursor::ledger::{kv, put},
    intake_text::{bare_ack, teacher_reminder},
    store::rows,
};
use regex::Regex;
use rusqlite::{
    Connection, OptionalExtension, Result, Transaction, TransactionBehavior, params, types::ValueRef,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

mod reminder;
mod sender_variant;
pub(crate) use sender_variant::one_extra_character;

static CONFIRMS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)对|是的|是滴|没错|正确|改好了|改对了|确认|\A嗯+\n?\z|\Aok\n?\z").unwrap()
});
static DOUBTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"不|还没|没改|没对|没有|吗|？|\?").unwrap());
pub(crate) const UNRESOLVED_REMINDER: &str = "仅提醒老师，未定位到该学生的未答题";

pub struct StudentMessage<'a> {
    pub group: &'a str,
    pub sender: &'a str,
    pub kind: &'a str,
    pub text: &'a str,
    pub image_path: Option<&'a str>,
    pub fingerprint: &'a str,
    pub quoted_json: Option<&'a str>,
}

fn event(tx: &Transaction<'_>, at: &str, group: &str, id: i64, message: &str) -> Result<()> {
    let clipped: String = message.chars().take(2000).collect();
    tx.prepare_cached(
        "INSERT INTO events(at,level,text,question_id,group_name) VALUES(?,'INFO',?,?,?)",
    )?
    .execute(params![at, clipped, id, group])?;
    tx.prepare_cached("DELETE FROM events WHERE id < (SELECT MAX(id)-5000 FROM events)")?
        .execute([])?;
    Ok(())
}

pub fn recollect(tx: &Transaction<'_>, id:i64, status:&str, group:&str, student:&str, now:f64, at:&str) -> Result<()> {
    if status != "COLLECTING" {
        tx.execute("UPDATE questions SET status='COLLECTING',kind=NULL,targets=NULL,reason=NULL,answer=NULL,plan=NULL,summary=NULL,check_note=NULL,search_result=NULL,intent_result=NULL,context_plan=NULL,sent_segments=0,context_searched=0,attempts=0,next_try_at=0,last_error=NULL WHERE id=?",[id])?;
        event(tx,at,group,id,&format!("{group}：{student} 又补充了消息，并进同一道题重新作答"))?;
    }
    tx.prepare_cached("UPDATE questions SET updated_at=? WHERE id=?")?
        .execute(params![now, id])?;
    Ok(())
}

pub fn attach(
    tx: &Transaction<'_>,
    msg: &StudentMessage<'_>,
    local_intent: bool,
    now: f64,
    at: &str,
) -> Result<i64> {
    let group = msg.group;
    let student = msg.sender;
    let adjacent = sender_variant::collecting_ticket(tx, group, student, at)?;
    if msg.kind == "text" && msg.quoted_json.is_none() && teacher_reminder(msg.text) {
        return match adjacent {
            Some(id) => Ok(id),
            None => reminder::attach(tx, group, student, now, at),
        };
    }
    let open = if let Some(id) = adjacent {
        Some((id, String::from("COLLECTING")))
    } else {
        // A page the program makes up for by itself is not what the student is writing about.
        tx.prepare_cached(
            "SELECT id,status FROM questions q WHERE group_name=?1 AND student=?2
           AND NOT EXISTS (SELECT 1 FROM kv WHERE key='photo_sources:'||q.id AND json_valid(value)
             AND json_extract(value,'$.late_original')=1) AND (
           status IN ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED')
           OR (status='IGNORED' AND reason=?3 AND updated_at BETWEEN ?4 AND ?5 AND
             NOT EXISTS (SELECT 1 FROM questions later WHERE later.group_name=?1 AND later.student=?2 AND later.id>q.id)))
         ORDER BY id DESC LIMIT 1",
        )?
        .query_row(
            params![group, student, UNRESOLVED_REMINDER, now - 86400., now],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    };
    if let Some((id, status)) = open {
        if status == "IGNORED" {
            if !(msg.kind == "text" && bare_ack(msg.text)) {
                // The first actual material starts the settlement and answer clocks.
                tx.execute("UPDATE questions SET status='COLLECTING',reason=NULL,intent_result=NULL,created_at=?,updated_at=? WHERE id=?",
                    params![at, now, id])?;
            }
            return Ok(id);
        }
        if msg.kind == "text" && status != "COLLECTING" && local_intent {
            let key = format!("review:{id}");
            let mut previous = kv(tx, &key)?
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            previous.push(json!(msg.text));
            put(tx, &key, &Value::Array(previous))?;
            return Ok(id);
        }
        if msg.kind == "text" && bare_ack(msg.text) {
            return Ok(id);
        }
        recollect(tx,id,&status,group,student,now,at)?;
        return Ok(id);
    }
    if msg.kind == "text"
        && !local_intent
        && CONFIRMS.is_match(msg.text)
        && !DOUBTS.is_match(msg.text)
    {
        let previous = rows(
            tx,
            "SELECT id,kind,status,COALESCE(unixepoch(?3)-unixepoch(sent_at) BETWEEN 0 AND 3600,0) AS recent
             FROM questions WHERE group_name=?1 AND student=?2 ORDER BY id DESC LIMIT 1",
            params![group, student, at],
        )?;
        if let Some(old) = previous
            .first()
            .filter(|r| r["kind"] == "确认批改" && r["status"] == "SENT" && r["recent"] == 0)
        {
            let id = old["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
            put(tx, &format!("marks_confirmed:{id}"), &Value::Bool(true))?;
            for name in ["delivery_confirmed", "delivery_pending", "delivery_retry"] {
                tx.execute("DELETE FROM kv WHERE key=?", [format!("{name}:{id}")])?;
            }
            tx.execute("UPDATE questions SET status='COLLECTING',kind=NULL,targets=NULL,reason=NULL,answer=NULL,plan=NULL,summary=NULL,check_note=NULL,answer_messages=NULL,sent_segments=0,sent_at=NULL,send_started_at=NULL,ack_state='PENDING',ack_at=NULL,attempts=0,next_try_at=0,last_error=NULL,updated_at=? WHERE id=?",params![now,id])?;
            event(
                tx,
                at,
                group,
                id,
                &format!("{group}：{student} 确认改好的答案是对的，接着讲这道题"),
            )?;
            return Ok(id);
        }
    }
    if !(msg.kind == "text" && bare_ack(msg.text)) {
        let sending = tx.prepare_cached(
            "SELECT id FROM questions q WHERE group_name=? AND student=? AND status='SENDING'
             AND NOT EXISTS (SELECT 1 FROM kv WHERE key='photo_sources:'||q.id AND json_valid(value)
               AND json_extract(value,'$.late_original')=1) ORDER BY id DESC LIMIT 1",
        )?
        .query_row(params![group, student], |r| r.get::<_, i64>(0))
        .optional()?;
        if let Some(id) = sending
            && kv(tx, &format!("incomplete:{id}"))?
                .as_ref()
                .is_some_and(truthy)
        {
            let key = format!("interrupt:{id}");
            if !kv(tx, &key)?.as_ref().is_some_and(truthy) {
                put(tx, &key, &json!({"at":now}))?;
                event(
                    tx,
                    at,
                    group,
                    id,
                    &format!(
                        "{group}：{student} 在讲解发送途中补发了内容（这道题之前判定材料不全），停下还没发的段，合在一起重新作答"
                    ),
                )?;
            }
            return Ok(id);
        }
    }
    new_ticket(tx, group, student, now, at)
}

fn new_ticket(tx: &Transaction<'_>, group: &str, student: &str, now: f64, at: &str) -> Result<i64> {
    tx.prepare_cached(
        "INSERT INTO questions(group_name,student,status,created_at,updated_at) VALUES(?,?,'COLLECTING',?,?)",
    )?
    .execute(params![group, student, at, now])?;
    let id = tx.last_insert_rowid();
    event(tx, at, group, id, &format!("{group}：{student} 发来新消息"))?;
    Ok(id)
}

pub(crate) fn unresolved_reminder_intent() -> Value {
    json!({"action":"WAIT_FOR_REQUEST","label":"提醒待定位","model":"rule"})
}

pub fn record_student(
    db: &mut Connection,
    msg: &StudentMessage<'_>,
    local_intent: bool,
    now: f64,
    at: &str,
) -> Result<(i64, i64)> {
    let mut duplicates = BTreeMap::new();
    let result = record_student_in_batch(db, msg, local_intent, now, at, &mut duplicates)?;
    report_duplicates(db, msg.group, at, &duplicates)?;
    Ok(result)
}

// The visible reply and its quoted source are stored separately. The fingerprint
// only includes a short prefix of the quote, which may be shared by several tasks.
fn same_quote(previous: Option<&str>, current: Option<&str>) -> bool {
    let (a, b) = (previous.unwrap_or("").trim(), current.unwrap_or("").trim());
    a == b
        || !a.is_empty()
            && !b.is_empty()
            && matches!(
                (serde_json::from_str::<Value>(a), serde_json::from_str::<Value>(b)),
                (Ok(x), Ok(y)) if x == y
            )
}

pub(crate) fn record_student_in_batch(
    db: &mut Connection,
    msg: &StudentMessage<'_>,
    local_intent: bool,
    now: f64,
    at: &str,
    duplicates: &mut BTreeMap<i64, usize>,
) -> Result<(i64, i64)> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A repeated row must not restart collection or enqueue another review.
    tx.execute_batch("SAVEPOINT attach_student")?;
    let qid = attach(&tx, msg, local_intent, now, at)?;
    let duplicate = {
        let mut stmt = tx.prepare_cached(
            "SELECT text,image_path,quote FROM screen_messages WHERE question_id=? AND group_name=? AND sender=? AND role='student' AND kind=? AND seen_at=?",
        )?;
        let matches = stmt.query_map(params![qid, msg.group, msg.sender, msg.kind, at], |row| {
            let text_field = |index: usize| match row.get_ref(index)? {
                ValueRef::Null | ValueRef::Integer(_) | ValueRef::Real(_) => Ok(None),
                _ => row.get::<_, Option<String>>(index),
            };
            let text = text_field(0)?;
            let image_path = text_field(1)?;
            let same_body = match msg.kind {
                "text" => text.is_some_and(|text| text.trim() == msg.text.trim()),
                "image" => msg.image_path.is_some_and(|path| {
                    !path.is_empty() && image_path.as_deref() == Some(path)
                }),
                _ => false,
            };
            Ok(same_body && same_quote(text_field(2)?.as_deref(), msg.quoted_json))
        })?;
        // As before, read the whole result so any malformed row is reported.
        let mut duplicate = false;
        for matched in matches {
            duplicate |= matched?;
        }
        duplicate
    };
    if duplicate {
        tx.execute_batch("ROLLBACK TO attach_student")?;
    }
    tx.execute_batch("RELEASE attach_student")?;
    let mid = record_part(&tx, msg, qid, at)?;
    if duplicate {
        tx.execute(
            "UPDATE messages SET role='recalled',question_id=NULL WHERE id=?",
            [mid],
        )?;
    }
    tx.commit()?;
    if duplicate {
        *duplicates.entry(qid).or_default() += 1;
    }
    Ok((qid, mid))
}

pub(crate) fn report_duplicates(
    db: &mut Connection,
    group: &str,
    at: &str,
    duplicates: &BTreeMap<i64, usize>,
) -> Result<()> {
    if !duplicates.is_empty() {
        let tx = db.transaction()?;
        for (id, count) in duplicates {
            event(
                &tx,
                at,
                group,
                *id,
                &format!("同一次读入的重复消息已合并：{count} 条"),
            )?;
        }
        tx.commit()?;
    }
    Ok(())
}

pub(crate) fn record_part(tx: &Transaction<'_>, msg: &StudentMessage<'_>, qid: i64, at: &str) -> Result<i64> {
    tx.prepare_cached(
        "INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,image_path,role,question_id,seen_at,quote) VALUES(?,'left',?,?,?,?,?,'student',?,?,?)",
    )?
    .execute(params![msg.group, msg.sender, msg.kind, msg.fingerprint, msg.text, msg.image_path, qid, at, msg.quoted_json])?;
    Ok(tx.last_insert_rowid())
}
