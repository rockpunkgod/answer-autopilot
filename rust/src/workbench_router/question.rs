use super::*;
use crate::{
    cursor::{
        journal,
        ledger::{self, Receipt, kv},
        queue,
    },
    history_api::{TYPES, rows, sql_int},
    segments,
    service::question_review,
};
use rusqlite::Transaction;

fn clear(tx: &Transaction, q: i64) -> Result<()> {
    for prefix in ["delivery_pending", "delivery_hold", "delivery_retry"] {
        tx.execute("DELETE FROM kv WHERE key=?", [format!("{prefix}:{q}")])?;
    }
    Ok(())
}
fn detail(app: &Workbench, id: i64) -> Result<Value> {
    app.history
        .get(&format!("/api/question?id={id}"))
        .expect("registered question route")
}
fn segment_json(parts: &[String]) -> String {
    format!(
        "[{}]",
        parts
            .iter()
            .map(|s| json!(s).to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}
pub(super) fn reset_plan(tx: &Transaction, q: i64, now: f64) -> Result<()> {
    tx.execute("UPDATE questions SET status='READY',kind=NULL,targets=NULL,reason=NULL,answer=NULL,answer_messages=NULL,plan=NULL,summary=NULL,
        check_note=NULL,search_result=NULL,intent_result=NULL,context_plan=NULL,grading=NULL,sent_segments=0,send_started_at=NULL,
        attempts=0,next_try_at=0,last_error=NULL,updated_at=? WHERE id=?",params![now,q])?;
    Ok(())
}
pub(super) fn restart_deadline(tx: &Transaction, q: i64, now: f64, pending_ack: bool) -> Result<()> {
    if !pending_ack {
        for prefix in ["delivery_confirmed", "delivery_retry", "delivery_pending"] {
            tx.execute("DELETE FROM kv WHERE key=?", [format!("{prefix}:{q}")])?;
        }
    }
    tx.execute("DELETE FROM kv WHERE key=?", [format!("late:{q}")])?;
    put(tx, &format!("deadline_from:{q}"), &json!(now))?;
    // Someone stepped in for this ticket: what is written next is not a first draft.
    put(tx, &crate::answer_flow::redo_key(q), &json!(now))?;
    Ok(())
}
pub(super) fn action(app: &mut Workbench, body: &Value, rt: &Runtime) -> Result<Value> {
    let id = body.get("id").ok_or_else(|| bad("'id'"))?;
    let q = if let Some(id) = id.as_i64() {
        id
    } else {
        sql_int(id.as_str().unwrap_or(""))?
    };
    let action = required(body, "action")?;
    let now = time(rt);
    let tx = app
        .store
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = rows(&tx, "SELECT * FROM questions WHERE id=?", [q])?
        .pop()
        .ok_or_else(|| bad("'question not found'"))?;
    let group = string(&row, "group_name");
    let done = row["sent_segments"].as_i64().unwrap_or(0);
    let max = app.settings.values["max_message_chars"]
        .as_i64()
        .unwrap_or(1500);
    let pending_key = format!("delivery_pending:{q}");
    let confirmed_key = format!("delivery_confirmed:{q}");
    let pending = kv(&tx, &pending_key)?.unwrap_or_default();
    match action {
        "check_photo_coverage" | "disclose_pending_reference" => {
            let result = if action == "check_photo_coverage" {
                json!({"id":q,"supplement":question_review::queue_missing_photos(&tx,q)?})
            } else {
                question_review::disclose_pending_reference(&tx, q, max.max(1) as usize)?
            };
            tx.commit()?;
            return Ok(result);
        }
        "retry" => {
            // A click may already be awaiting readback. Retry only removes backoff
            // for an active sender so its receipt can still advance this revision.
            if row["status"] == "SENDING" {
                tx.execute(
                    "UPDATE questions SET attempts=0,next_try_at=0,last_error=NULL WHERE id=?",
                    [q],
                )?;
            } else {
                tx.execute("UPDATE questions SET status=CASE WHEN answer IS NOT NULL THEN 'ANSWERED' WHEN kind IS NOT NULL THEN 'CLASSIFIED' ELSE 'READY' END, attempts=0,next_try_at=0,last_error=NULL,updated_at=? WHERE id=?",params![now,q])?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO kv(key,value) VALUES(?,?)",
                params![format!("deadline_from:{q}"), json!(now).to_string()],
            )?;
            let key = format!("delivery_retry:{q}");
            if let Some(mut retry) = kv(&tx, &key)?
                && truthy(&retry)
            {
                retry["retry_at"] = json!(0);
                put(&tx, &key, &retry)?
            }
        }
        "regenerate" | "reclassify" => {
            if action == "regenerate" {
                tx.execute("UPDATE questions SET status=CASE WHEN kind IS NOT NULL THEN 'CLASSIFIED' ELSE 'READY' END,
                    answer=NULL,answer_messages=NULL,summary=NULL,check_note=NULL,sent_segments=0,send_started_at=NULL,attempts=0,next_try_at=0,last_error=NULL,updated_at=? WHERE id=?",params![now,q])?;
            } else {
                reset_plan(&tx, q, now)?;
            }
            restart_deadline(&tx, q, now, false)?;
        }
        "set_kind" => {
            let kind = string(body, "kind");
            if !TYPES.contains(&kind) {
                return Err(bad("未知的题型"));
            }
            tx.execute("UPDATE questions SET status='CLASSIFIED',kind=?,targets=COALESCE(targets,'全部'),answer=NULL,plan=NULL,
                context_plan=json_set(CASE WHEN json_valid(context_plan) AND json_type(context_plan)='object' THEN context_plan ELSE '{}' END,'$.manual_kind',?),
                summary=NULL,check_note=NULL,sent_segments=0,attempts=0,next_try_at=0,last_error=NULL,updated_at=? WHERE id=?",params![kind,kind,now,q])?;
            put(&tx, &crate::answer_flow::redo_key(q), &json!(now))?;
        }
        "answer_anyway" => {
            tx.execute("UPDATE questions SET status='CLASSIFIED',kind=COALESCE(kind,'其他英语问题'),targets=COALESCE(targets,'全部'),
                attempts=0,next_try_at=0,last_error=NULL,updated_at=? WHERE id=?",params![now,q])?;
        }
        "save_answer" => {
            let edit = string(body, "answer").trim();
            if edit.is_empty() {
                return Err(bad("回答不能为空"));
            }
            let (answer, summary) = segments::split_summary(edit);
            let summary = if summary.is_empty() {
                string(&row, "summary")
            } else {
                summary
            };
            if matches!(string(&row, "status"), "ANSWERED" | "SENDING")
                && (done != 0 || pending["kind"] == "answer")
            {
                if truthy(&pending) && (pending["phase"] != "prepared" || pending["index"] != done)
                {
                    return Err(bad("当前段正在等待回读，确认后可以修改后续段落"));
                }
                let prefix = crate::cursor::delivery::prefix(
                    app.settings.values["reply_prefix"]
                        .as_str()
                        .unwrap_or_default(),
                    string(&row, "student"),
                )
                .map_err(|e| ApiError::bad(e.to_string()))?;
                let blocks = segments::writing_blocks(answer);
                let mut parts =
                    segments::freeze_messages(&blocks, &prefix, max).map_err(ApiError::bad)?;
                let previous = segments::answer_messages(&row, max)?;
                let keep = usize::try_from(done).unwrap_or(0) + usize::from(truthy(&pending));
                let preserves_fixed_text = |parts: &[String]| {
                    parts.len() >= keep
                        && previous.as_array().is_some_and(|v| {
                            v.len() >= keep && parts.iter().zip(v).take(keep).all(|(p, v)| v == p)
                        })
                        && (!truthy(&pending)
                            || parts
                                .get(done as usize)
                                .is_some_and(|p| pending["text"] == p.as_str()))
                };
                if !preserves_fixed_text(&parts) {
                    // An old delivery may have frozen a duplicated address. Reproduce
                    // that freeze for comparison, never replace a fixed message blindly.
                    if string(&row, "answer_messages").is_empty() {
                        return Err(bad("已发送或正在输入的段落须保留原文，可以修改后续段落"));
                    }
                    parts = segments::freeze_messages_preserving_address(&blocks, &prefix, max)
                        .map_err(ApiError::bad)?;
                    if !preserves_fixed_text(&parts) {
                        return Err(bad("已发送或正在输入的段落须保留原文，可以修改后续段落"));
                    }
                }
                let note = question_review::check_summary(answer, summary, false);
                tx.execute("UPDATE questions SET answer=?,answer_messages=?,summary=?,check_note=?,updated_at=? WHERE id=?",
                    params![answer,segment_json(&parts),summary,note.as_str(),now,q])?;
            } else {
                let note = question_review::check_summary(answer, summary, false);
                tx.execute("UPDATE questions SET answer=?,answer_messages=NULL,summary=?,check_note=?,sent_segments=0,status='ANSWERED',
                    updated_at=?,send_started_at=NULL,sent_at=NULL,next_try_at=0,last_error=NULL,attempts=0 WHERE id=?",params![answer,summary,note.as_str(),now,q])?;
                if pending["kind"] != "ack" {
                    clear(&tx, q)?;
                }
                tx.execute("DELETE FROM kv WHERE key=?", [&confirmed_key])?;
            }
        }
        "skip" => {
            // A delayed skip can follow an interrupted ACK by hours. Keep
            // the original journal and start the overlap window from the skip.
            tx.execute(
                "UPDATE questions SET status='SKIPPED',
                 updated_at=CASE WHEN ? THEN ? ELSE updated_at END WHERE id=?",
                params![pending["kind"] == "ack", now, q],
            )?;
        }
        "mark_sent" => {
            tx.execute(
                "UPDATE questions SET status='SENT',sent_at=? WHERE id=?",
                params![stamp(rt), q],
            )?;
            clear(&tx, q)?;
        }
        "mark_human" => {
            if row["status"] == "SENDING" {
                return Err(bad("这道题正在发送，等这一段发完或发送暂停后再标记"));
            }
            let text = string(body, "text").trim();
            let delivered = serde_json::from_str::<Vec<String>>(string(&row, "answer_messages"))
                .unwrap_or_default()
                .into_iter()
                .take(done.max(0) as usize)
                .collect::<Vec<_>>()
                .join("\n\n");
            let answer = match (delivered.is_empty(), text.is_empty()) {
                (true, true) => None,
                (false, true) => Some(delivered),
                (true, false) => Some(text.to_owned()),
                (false, false) => Some(format!("{delivered}\n\n【老师人工回复】\n{text}")),
            };
            tx.execute("UPDATE questions SET status='HUMAN',answer=?,summary='（老师人工回复）',last_error=NULL WHERE id=?",params![answer,q])?;
            clear(&tx, q)?;
            event(
                &tx,
                rt,
                &format!(
                    "#{q} 已标记为老师人工回复{}",
                    if text.is_empty() {
                        ""
                    } else {
                        "，回复原文已记录"
                    }
                ),
                Some(q),
                Some(group),
            )?;
        }
        "confirm_segment" | "resend_segment" => {
            let hold = kv(&tx, &format!("delivery_hold:{q}"))?.unwrap_or_default();
            if !truthy(&hold) || body.get("hold_since").is_some_and(|v| *v != hold["since"]) {
                tx.commit()?;
                return detail(app, q);
            }
            let mut index = done;
            if action == "confirm_segment" {
                if pending["kind"] == "ack" || (row["ack_state"] == "DUE" && !truthy(&pending)) {
                    tx.execute(
                        "UPDATE questions SET ack_state='SENT',ack_at=? WHERE id=?",
                        params![now, q],
                    )?;
                } else {
                    index += 1;
                    tx.execute(
                        "UPDATE questions SET sent_segments=? WHERE id=?",
                        params![index, q],
                    )?;
                    journal::confirm_units(&tx, &row, index)?;
                    if index
                        >= segments::answer_messages(&row, max)?
                            .as_array()
                            .map_or(0, Vec::len) as i64
                    {
                        tx.execute(
                            "UPDATE questions SET status='SENT',sent_at=? WHERE id=?",
                            params![stamp(rt), q],
                        )?;
                        if truthy(&row["plan"]) {
                            put(&tx, &format!("photo_coverage:{q}"), &json!(true))?;
                        }
                    }
                    queue::yielded_in(
                        &tx,
                        group,
                        app.settings.values["segment_interval_seconds"]
                            .as_f64()
                            .unwrap_or(2.),
                        now,
                    )?;
                }
                if let Some(text) = pending["text"].as_str().filter(|s| !s.is_empty()) {
                    ledger::append_at(
                        &tx,
                        &Receipt {
                            group,
                            text,
                            question_id: Some(q),
                            index: Some(pending["index"].as_i64().unwrap_or(0)),
                            kind: pending["kind"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("answer"),
                        },
                        &stamp(rt),
                    )?;
                }
            }
            put(&tx, &confirmed_key, &json!(index))?;
            clear(&tx, q)?;
        }
        _ => return Err(bad("unknown action")),
    }
    event(&tx, rt, &format!("题目 #{q}：{action}"), None, None)?;
    tx.commit()?;
    detail(app, q)
}
