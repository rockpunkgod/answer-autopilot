//! Reuse the student's original messages without copying them into the child ticket.
use super::*;
use rusqlite::Transaction;

pub(crate) fn create(
    tx: &Transaction<'_>,
    row: &Value,
    context: &Value,
    moment: DateTime<Utc>,
) -> rusqlite::Result<i64> {
    let id = row["id"].as_i64();
    let remaining = context["remaining_makeup"] == true;
    let parts = rows(
        tx,
        "SELECT id,kind FROM messages WHERE question_id=? AND role='student' ORDER BY id",
        [id],
    )?;
    let ids = |kind| {
        parts
            .iter()
            .filter(|p| p["kind"] == kind)
            .map(|p| &p["id"])
            .collect::<Vec<_>>()
    };
    let at = moment.timestamp_micros() as f64 / 1e6;
    let stamp = moment
        .with_timezone(&Local)
        .to_rfc3339_opts(SecondsFormat::Secs, false);
    let intent =
        remaining.then(|| json!({"reading":parsed(&row["intent_result"])["reading"]}).to_string());
    tx.execute("INSERT INTO questions(group_name,student,status,created_at,updated_at,ack_state,ack_at,context_plan,intent_result)
        VALUES(?,?,'READY',?,?,'SENT',?,?,?)",params![s(&row["group_name"]),s(&row["student"]),
        stamp,at,row["ack_at"].as_f64().unwrap_or(at),context.to_string(),intent])?;
    let child = tx.last_insert_rowid();
    let images = if remaining { ids("image") } else { vec![] };
    let mut sources = json!({
        "source":id,"words":ids("text"),"images":images,"background":!remaining
    });
    if remaining {
        // Context lookup or a new student message can reset the working plan.
        sources["remaining_plan"] = context.clone();
    }
    put(tx, &format!("photo_sources:{child}"), &sources)?;
    put(tx, &format!("deadline_from:{child}"), &json!(at))?;
    Ok(child)
}

#[cfg(feature = "native-ocr")]
pub fn scan(tx: &Transaction<'_>, st: &Settings, moment: DateTime<Utc>) -> WorkResult<()> {
    use crate::{duty, planning::classifier::review_ungraded_batch};
    let at = moment.timestamp();
    if !duty::in_duty(st, moment)
        || kv(tx, "remaining_makeup_scan")?
            .and_then(|v| v.as_i64())
            .is_some_and(|last| (0..60).contains(&(at - last)))
    {
        return Ok(());
    }
    let candidates = rows(tx,
        "SELECT q.id,q.group_name,q.student,q.kind,q.ack_at,q.intent_result,q.grading,q.plan,q.context_plan,
                g.name,g.enabled FROM questions q JOIN groups g ON g.name=q.group_name
         WHERE q.status='SENT' AND g.enabled<>0 AND unixepoch(q.sent_at) BETWEEN ?1-86400 AND ?1
         AND NOT EXISTS (SELECT 1 FROM kv WHERE key IN ('photo_sources:'||q.id,'photo_makeup_for:'||q.id,'supplement_of:'||q.id))
         AND NOT EXISTS (SELECT 1 FROM kv WHERE key GLOB 'supplement_of:[0-9]*' AND value=CAST(q.id AS TEXT))
         AND NOT EXISTS (SELECT 1 FROM questions child WHERE child.group_name=q.group_name
             AND child.student=q.student AND child.id>q.id AND CASE WHEN json_valid(child.context_plan)
             THEN json_extract(child.context_plan,'$.photo_makeup_of') END=q.id)
         AND NOT EXISTS (SELECT 1 FROM kv WHERE key GLOB 'photo_sources:[0-9]*'
             AND CASE WHEN json_valid(value) THEN json_extract(value,'$.source') END=q.id)
         ORDER BY q.id", [at])?;
    for row in candidates {
        let prev = parsed(&row["context_plan"]);
        if !duty::group_on(st, &row)
            || !prev["photo_makeup_of"].is_null()
            || matches!(s(&prev["scope"]), "all_batch" | "remaining_batch")
        {
            continue;
        }
        let id = qid(&row)?;
        let mut parts = rows(
            tx,
            "SELECT id,question_id,kind,role,text,quote FROM messages WHERE question_id=? AND role='student' ORDER BY id",
            [id],
        )?;
        for p in parts.iter_mut().filter(|p| p["kind"] == "text") {
            if let Some((_, words)) = crate::quotes::inline(s(&p["text"]))? {
                p["student_text"] = words.into();
            }
        }
        let intent = parsed(&row["intent_result"]);
        let q = json!({"id":id,"parts":parts,"grading":parsed(&row["grading"]),
            "reading":intent["reading"],"resend":intent["reading"]["resend"],"intent":intent});
        let plan = parsed(&row["plan"]);
        let tasks = items(plan.get("tasks").unwrap_or(&plan));
        let pointed = tasks.iter().any(|t| t["clarify_photo_number"] == true);
        if !review_ungraded_batch(&q, s(&row["kind"]), pointed) {
            continue;
        }
        let delivered: Vec<_> = tasks.iter().map(|t| {
            // Image numbers can change in the child. Save stable message IDs for passage matching.
            let pages: Vec<_> = items(&t["images"]).iter().filter_map(|n|
                items(&prev["catalog_ids"]).get(n.as_u64()?.checked_sub(1)? as usize)
            ).collect();
            json!({"type":t["type"],"material":t["material"],"targets":t["targets"],"page_ids":pages})
        }).collect();
        let context = json!({"scope":"remaining_batch","photo_makeup_of":id,"remaining_makeup":true,
            "source_question_ids":[id],"delivered_tasks":delivered});
        let child = create(tx, &row, &context, moment)?;
        put(tx, &format!("photo_makeup_for:{id}"), &json!(child))?;
        let note = format!("自动补讲第 {id} 单当时没讲到的题：新建第 {child} 单");
        let stamp = moment
            .with_timezone(&Local)
            .to_rfc3339_opts(SecondsFormat::Secs, false);
        for ticket in [id, child] {
            event(
                tx,
                &stamp,
                "INFO",
                &note,
                &json!({"id":ticket,"group_name":row["group_name"]}),
            )?;
        }
    }
    put(tx, "remaining_makeup_scan", &json!(at))?;
    Ok(())
}

#[cfg(feature = "native-ocr")]
pub fn skip_if_complete(
    db: &rusqlite::Connection,
    row: &Value,
    phase: &str,
    plan: &Value,
) -> WorkResult<bool> {
    if plan["context_plan"]["remaining_makeup"] != true
        || !plan["tasks"].as_array().is_some_and(Vec::is_empty)
    {
        return Ok(false);
    }
    let tx = db.unchecked_transaction()?;
    let reason = "整批逐篇核对后，原单已讲完全部题，跳过补讲";
    if tx.execute(
        "UPDATE questions SET status='SKIPPED',plan='[]',reason=? WHERE id=? AND status=? AND updated_at IS ?",
        params![reason, qid(row)?, phase, row["updated_at"].as_f64()],
    )? != 0 {
        event(&tx, &iso(), "INFO", reason, row)?;
    }
    tx.commit()?;
    Ok(true)
}
