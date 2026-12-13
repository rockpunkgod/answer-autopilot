//! The ticket worker's durable state transitions. Each model result is tied to its input revision.
use crate::{
    config::{Settings, truthy},
    cursor::{
        delivery::event,
        ledger::{kv, put},
    },
    intake_text::{bare_ack, teacher_reminder},
    local_intent::{self, LocalModel},
    store::{Store, rows},
};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use rusqlite::{TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    error::Error,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(all(windows, feature = "native-ocr"))]
pub mod essay_history;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod grade;
pub mod makeup;
pub mod marking;
pub mod pool;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod process;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod routed;
#[cfg(all(windows, feature = "native-ocr"))]
pub(crate) use routed::writing_retry::prune as prune_writing_progress;
pub mod reading;
pub(crate) mod requested_material;
pub mod review;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod search_native;
pub mod writing;
pub type WorkResult<T> = Result<T, Box<dyn Error>>;
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn parsed(v: &Value) -> Value {
    v.as_str()
        .and_then(|x| serde_json::from_str(x).ok())
        .unwrap_or(Value::Null)
}
fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn iso() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}
fn joined<'a>(texts: impl Iterator<Item = &'a str>, limit: usize) -> String {
    texts
        .map(|s| s.chars().take(limit).collect::<String>())
        .collect::<Vec<_>>()
        .join("、")
}
fn qid(row: &Value) -> WorkResult<i64> {
    row["id"].as_i64().ok_or_else(|| "工单缺少编号".into())
}
pub fn recover(store: &mut Store, st: &Settings) -> WorkResult<()> {
    let tx = store
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    for g in items(&st.values["groups"]).iter().filter_map(Value::as_str) {
        tx.execute(
            "INSERT OR IGNORE INTO groups(name,enabled) VALUES(?,?)",
            params![g, st.initially_enabled(g)],
        )?;
    }
    // A supplement or restart can clear the only evidence of work done by an older worker.
    let started = format!("SELECT q.id,q.created_at FROM questions q
        WHERE q.status IN ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED','SENDING')
        AND NOT {NOT_STARTED} AND NOT EXISTS (SELECT 1 FROM kv WHERE key='deadline_from:' || q.id)");
    for row in rows(&tx, &started, [])? {
        let since =
            crate::cursor::ledger::event_timestamp_value(&row["created_at"]).unwrap_or_else(now);
        put(&tx, &format!("deadline_from:{}", qid(&row)?), &json!(since))?;
    }
    tx.execute(
        "UPDATE questions SET status='READY' WHERE status='CLASSIFYING'",
        [],
    )?;
    tx.execute(
        "UPDATE questions SET status='CLASSIFIED' WHERE status='ANSWERING'",
        [],
    )?;
    tx.execute("DELETE FROM kv WHERE key LIKE 'activity:%'", [])?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
pub enum Job {
    Review(i64),
    Model(i64),
}
/// Shared with the workbench and deadline watchdog. Older tickets may predate the start marker.
pub(crate) const NOT_STARTED: &str = "(q.status IN ('COLLECTING','READY') AND q.ack_state='PENDING'
    AND COALESCE(q.ack_at,0)=0 AND q.attempts=0 AND q.next_try_at=0 AND q.context_searched=0
    AND q.last_error IS NULL AND q.intent_result IS NULL AND q.grading IS NULL
    AND q.kind IS NULL AND q.plan IS NULL AND q.context_plan IS NULL
    AND NOT EXISTS (SELECT 1 FROM kv WHERE key='deadline_from:' || q.id))";

pub fn scheduled(
    store: &Store,
    st: &Settings,
    moment: DateTime<Utc>,
    busy: Option<&str>,
) -> WorkResult<Vec<Job>> {
    let db = store.connection();
    let time = moment.timestamp_micros() as f64 / 1e6;
    let settle = st.values["settle_seconds"].as_f64().unwrap_or(20.);
    db.execute(
        "UPDATE questions SET status='READY' WHERE status='COLLECTING' AND updated_at<=? AND group_name IS NOT ?",
        params![time - settle, busy],
    )?;
    ready_jobs(store, time, crate::duty::in_duty(st, moment))
}
fn ready_jobs(store: &Store, time: f64, on_duty: bool) -> WorkResult<Vec<Job>> {
    let db = store.connection();
    let mut jobs = Vec::new();
    // A review decides whether an incoming text belongs to the ticket. Intake runs all day.
    for row in rows(db, "SELECT key FROM kv WHERE key LIKE 'review:%'", [])? {
        if let Some(id) = s(&row["key"])
            .strip_prefix("review:")
            .and_then(|v| v.parse::<i64>().ok())
        {
            jobs.push(Job::Review(id))
        }
    }
    let sql = format!("{} ORDER BY q.id", model_candidates());
    for row in rows(db, &sql, params![on_duty, time])? {
        jobs.push(Job::Model(qid(&row)?));
    }
    Ok(jobs)
}

fn model_candidates() -> String {
    // Finish work that already started (including an explicit reclassification) before the next
    // new ticket for this student. Keep the student reserved through the last
    // delivery receipt, even with an older manual job waiting to run. Within
    // each class keep the existing ticket order.
    format!("WITH open AS (
        SELECT q.id,q.group_name,q.student,q.status,q.next_try_at,q.created_at,{NOT_STARTED} AS waiting
        FROM questions q WHERE q.status IN ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED','SENDING'))
        SELECT q.id,q.waiting,q.created_at FROM open q WHERE q.status IN ('READY','CLASSIFIED')
        AND q.next_try_at<=?2 AND (?1 OR NOT q.waiting)
        AND NOT EXISTS (SELECT 1 FROM open other WHERE other.group_name=q.group_name
            AND other.student=q.student AND other.id<>q.id AND (other.status IN ('CLASSIFYING','ANSWERING','ANSWERED','SENDING')
            OR other.waiting<q.waiting OR (other.waiting=q.waiting AND other.id<q.id)))")
}

/// Recheck eligibility on dequeue. The first admitted worker starts the ticket's deadline clock.
pub fn start_model(
    store: &mut Store,
    st: &Settings,
    id: i64,
    moment: DateTime<Utc>,
) -> WorkResult<bool> {
    let tx = store
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    // The job may have waited in the pool across a pause.
    if kv(&tx, "paused")?.as_ref().is_some_and(truthy) {
        return Ok(false);
    }
    let time = moment.timestamp_micros() as f64 / 1e6;
    let sql = format!("{} AND q.id=?3", model_candidates());
    let Some(row) = rows(
        &tx,
        &sql,
        params![crate::duty::in_duty(st, moment), time, id],
    )?
    .pop() else {
        return Ok(false);
    };
    let since = crate::cursor::ledger::event_timestamp_value(&row["created_at"])
        .filter(|&created| {
            row["waiting"] != 1
                || DateTime::from_timestamp(created.floor() as i64, 0)
                    .is_some_and(|at| crate::duty::in_duty(st, at))
        })
        .unwrap_or(time);
    tx.execute(
        "INSERT OR IGNORE INTO kv(key,value) VALUES(?,?)",
        params![format!("deadline_from:{id}"), json!(since).to_string()],
    )?;
    tx.commit()?;
    Ok(true)
}

pub fn retry(
    store: &Store,
    row: &Value,
    phase: &str,
    error: &str,
    provider_failure: bool,
    settings: &Settings,
    at: f64,
) -> WorkResult<()> {
    let id = qid(row)?;
    let old = row["attempts"].as_i64().unwrap_or(0);
    let attempts = old + 1;
    let permanent =
        provider_failure && matches!(error, "DEEPSEEK_API_KEY_MISSING" | "HTTP_401" | "HTTP_402");
    let delay = if permanent {
        120
    } else {
        (30_i64 * 2_i64.pow(attempts.clamp(0, 6) as u32)).min(120)
    };
    let since = store
        .get(&format!("deadline_from:{id}"))?
        .and_then(|v| v.as_f64())
        .filter(|n| *n != 0.)
        .or_else(|| crate::cursor::ledger::event_timestamp_value(&row["created_at"]))
        .unwrap_or(at);
    let failed = !permanent
        && attempts >= settings.values["max_attempts"].as_i64().unwrap_or(4)
        && at - since
            > settings.values["answer_deadline_minutes"]
                .as_f64()
                .unwrap_or(60.)
                * 60.;
    let status = if failed {
        "FAILED"
    } else {
        match phase {
            "CLASSIFYING" => "READY",
            "ANSWERING" => "CLASSIFIED",
            other => other,
        }
    };
    let db = store.connection();
    if db.execute("UPDATE questions SET status=?,attempts=?,next_try_at=?,last_error=? WHERE id=? AND status=? AND updated_at IS ? AND attempts=?",
        params![status,if permanent{old}else{attempts},at+delay as f64,error.chars().take(300).collect::<String>(),id,phase,row["updated_at"].as_f64(),old])?!=0 {
        let msg=if failed {format!("题目 #{id}：重试 {attempts} 次、超过答题时限仍没答出，已标记失败（{error}）")}
            else{format!("题目 #{id}：{delay} 秒后重试（{error}）")};
        event(db,&iso(),if failed{"ERROR"}else{"WARN"},&msg,row)?;
    }
    Ok(())
}
pub enum IntakeOutcome {
    Stop,
    Plan,
    Classified,
}

fn only_sticker_images(
    db: &rusqlite::Connection,
    ticket: i64,
    parts: &[&Value],
) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;

    // Catalog enrichment can replace a thumbnail's path and OCR with a historical page.
    for part in parts {
        if part["kind"] != "image" {
            return Ok(false);
        }
        let ocr: Option<String> = db
            .prepare_cached(
                "SELECT COALESCE(text,'') FROM messages WHERE id=? AND question_id=?
                 AND kind='image' AND COALESCE(image_path,'')=''",
            )?
            .query_row(params![part["id"].as_i64(), ticket], |row| row.get(0))
            .optional()?;
        if !ocr.is_some_and(|s| s.chars().filter(|c| c.is_alphanumeric()).nth(3).is_none()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Resolve an ambiguous option or claim READY, read the student's words, and persist the local route.
pub fn begin(
    store: &mut Store,
    st: &Settings,
    row: &mut Value,
    q: &mut Value,
    model: &impl LocalModel,
    time: f64,
) -> WorkResult<IntakeOutcome> {
    let id = qid(row)?;
    let revision = row["updated_at"].as_f64();
    let db = store.connection();
    // Retain the original messages in SQLite. Only the actual request goes to the readers.
    let mut had_reminder = false;
    if let Some(parts) = q["parts"].as_array_mut() {
        parts.retain(|p| {
            let reminder = p["role"] == "student" && p["question_id"] == id && p["kind"] == "text"
                && !truthy(&p["quote"]) && !truthy(&p["quoted"]) && teacher_reminder(s(&p["text"]));
            had_reminder |= reminder;
            !reminder
        });
    }
    let mut protected_request = false;
    if had_reminder && row["status"] == "READY" {
        let own = items(&q["parts"]).iter().filter(|p| p["role"] == "student" && p["question_id"] == id);
        if own.clone().next().is_none() && !truthy(&q["writing_recheck_photos"]) {
            let reason = crate::intake::UNRESOLVED_REMINDER;
            let intent = crate::intake::unresolved_reminder_intent();
            if db.execute("UPDATE questions SET status='IGNORED',reason=?,intent_result=? WHERE id=? AND status='READY' AND updated_at IS ? AND NOT EXISTS(SELECT 1 FROM kv WHERE key='review:'||questions.id)",params![reason,intent.to_string(),id,revision])? != 0 {
                event(db, &iso(), "INFO", reason, row)?;
            }
            return Ok(IntakeOutcome::Stop);
        }
        let mut recent = own.rev();
        protected_request = recent.next().is_some_and(|p| p["kind"] == "image" || p["kind"] == "text" && {
            let words = p["student_text"].as_str().unwrap_or_else(|| s(&p["text"]));
            crate::intake_text::explicit_request(words, recent.next())
        });
    }
    if let Some(unchecked) = q["writing_recheck_photos"].as_array() {
        let added = items(&q["parts"]).iter().any(|p| p["question_id"] == id);
        if unchecked.is_empty() && !added {
            db.execute("UPDATE questions SET status='IGNORED',reason=? WHERE id=? AND status=? AND updated_at IS ?",params!["原工单中的待补查作文照片已撤回或不再归属于该学生",id,s(&row["status"]),revision])?;
            return Ok(IntakeOutcome::Stop);
        }
        if row["status"] == "CLASSIFIED"
            && q["context_plan"]["writing_recheck_photos"] != q["writing_recheck_photos"]
        {
            db.execute("UPDATE questions SET status='READY',plan=NULL,context_plan=NULL WHERE id=? AND status='CLASSIFIED' AND updated_at IS ?",params![id,revision])?;
            return Ok(IntakeOutcome::Stop);
        }
    }
    if let Some(choice) = crate::choice_location::decision(q)? {
        let catalog = items(&q["image_catalog"]);
        let ids = catalog.iter().map(|p| &p["id"]).collect::<Vec<_>>();
        if let Some(reply) = choice["reply"].as_str() {
            let ctx = json!({"catalog_ids":ids,"choice_location":choice["state"]});
            if db.execute("UPDATE questions SET status='ANSWERED',kind='确认题号',targets='',plan='[]',context_plan=?,answer=?,answer_messages=NULL,summary='',reason='学生点问选项，需明确题号',check_note='已按本次照片询问题号',last_error=NULL,ack_state=CASE WHEN ack_state IN ('SENT','FAILED') THEN ack_state ELSE 'SKIPPED' END WHERE id=? AND status=? AND updated_at IS ?",params![ctx.to_string(),reply,id,s(&row["status"]),revision])?!=0{
                event(db,&iso(),"INFO","照片和提问未能唯一确定题号，已安排向学生确认。",row)?;
            }
            return Ok(IntakeOutcome::Stop);
        }
        if row["status"] == "READY" {
            let task = &choice["task"];
            let src = catalog
                .iter()
                .filter(|p| items(&task["images"]).contains(&p["image_number"]))
                .filter_map(|p| p["question_id"].as_i64())
                .collect::<std::collections::BTreeSet<_>>();
            let ctx = json!({"catalog_ids":ids,"scope":"specific","source_question_ids":src,"coverage":[]});
            let plan = json!([task]).to_string();
            if db.execute("UPDATE questions SET status='CLASSIFIED',kind=?,targets=?,plan=?,context_plan=?,reason='学生点问的选项已对上题面',last_error=NULL,ack_state=CASE WHEN ack_state IN ('SENT','FAILED') THEN ack_state ELSE ? END WHERE id=? AND status='READY' AND updated_at IS ?",params![s(&task["type"]),s(&task["targets"]),plan,ctx.to_string(),if truthy(&st.values["ack_text"]){"DUE"}else{"SKIPPED"},id,revision])?==0{return Ok(IntakeOutcome::Stop)}
            row["status"] = "CLASSIFIED".into();
            row["kind"] = task["type"].clone();
            row["targets"] = task["targets"].clone();
            row["plan"] = plan.into();
            q["context_plan"] = ctx;
        }
    }
    if row["status"] == "CLASSIFIED" {
        return Ok(IntakeOutcome::Classified);
    }
    if row["status"]!="READY" || db.execute("UPDATE questions SET status='CLASSIFYING' WHERE id=? AND status='READY' AND updated_at IS ?",params![id,revision])?==0 {return Ok(IntakeOutcome::Stop)}
    let supplied_material = requested_material::supplied(db, row, q)?;
    let pointer_source = requested_material::pointer_source(db, row, q)?;
    protected_request |= supplied_material.is_some() || pointer_source.is_some();
    if let Some(binding) = &supplied_material {
        q["intent"] = json!({"requested_material":binding});
    }
    if reading::read_words(store, st, row, q, model, time)? {
        return Ok(IntakeOutcome::Stop);
    }
    if let Some(source) = q["context_plan"]["marking_reply_to"].as_i64() {
        let mut intent = json!({"category":1,"label":"新题","action":"PLAN","model":"rule",
            "material_source_question_id":source,"marking_reply_to":source});
        if q["reading"].is_object() {
            q["reading"]["ack_only"] = false.into();
            intent["reading"] = q["reading"].clone();
        }
        let tx = store
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute("UPDATE questions SET intent_result=? WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",
            params![intent.to_string(), id, revision])? == 0 {
            return Ok(IntakeOutcome::Stop);
        }
        put(&tx, &format!("marks_confirmed:{id}"), &true.into())?;
        tx.commit()?;
        q["intent"] = intent;
        return Ok(IntakeOutcome::Plan);
    }
    let pointer_read_as_ack = pointer_source.is_some() && truthy(&q["reading"]["ack_only"]);
    if protected_request && q["reading"].is_object() {
        q["reading"]["ack_only"] = false.into();
    }
    let (texts, other): (Vec<_>, Vec<_>) = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] != "context")
        .partition(|p| p["kind"] == "text");
    let reading = &q["reading"];
    let db = store.connection();
    // Ticket 562: the local model read a "…空…现在理解了，谢谢老师" reply as a follow-up
    // and a "收到" went out. The student's own words (not quoted teacher text) that are
    // only a numbered acknowledgment and thanks are a thank-you whatever the model says.
    let understood = || {
        let words = texts
            .iter()
            .map(|p| p["student_text"].as_str().unwrap_or_else(|| s(&p["text"])))
            .collect::<Vec<_>>()
            .join("\n");
        crate::intake_text::thanks_after_understanding(reading, &words)
    };
    let closing = if texts.is_empty() {
        !other.is_empty()
    } else if truthy(reading) {
        truthy(&reading["ack_only"]) || understood()
    } else {
        texts.iter().all(|p| bare_ack(s(&p["text"])))
    };
    if !protected_request && closing && only_sticker_images(db, id, &other)? {
        let intent = json!({"category":7,"label":"致谢或结束","model":if truthy(reading){model.model()}else{"rule"},"action":"IGNORE","reading":reading});
        if db.execute("UPDATE questions SET status='IGNORED',reason='致谢或结束',intent_result=? WHERE id=? AND status='CLASSIFYING' AND updated_at IS ? AND NOT EXISTS(SELECT 1 FROM kv WHERE key='review:'||questions.id)",params![intent.to_string(),id,revision])?!=0{
            let reply = if texts.is_empty() {
                "只发了表情".to_owned()
            } else {
                format!("只回了“{}”", joined(texts.iter().map(|p| s(&p["text"])), 12))
            };
            event(
                db,
                &iso(),
                "INFO",
                &format!(
                    "{}：{} {reply}，不是提问，不回复",
                    s(&row["group_name"]),
                    s(&row["student"])
                ),
                row,
            )?;
        } else {
            // A text supplement queues a review without changing updated_at. Release the
            // claim so even a review that finds only another thank-you can finish normally.
            db.execute("UPDATE questions SET status='READY' WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",
                params![id, revision])?;
        }
        return Ok(IntakeOutcome::Stop);
    }
    if truthy(&st.values["local_intent_enabled"]) {
        store.put(&format!("activity:model:{id}"),&json!({"what":format!("本地模型判断消息意图（{}）",model.model()),"group":row["group_name"],"question_id":id,"since":now()}))?;
        let start = now();
        let classified = if pointer_read_as_ack {
            Ok(json!({"category":3,"model":"rule"}))
        } else {
            local_intent::classify(q, model, &parsed(&row["intent_result"]))
        };
        let mut intent = match classified {
            Ok(result) => result,
            Err(e) if truthy(&st.values["local_model_fallback"]) => {
                event(
                    db,
                    &iso(),
                    "WARN",
                    &format!("题目 #{id}：本地意图判断不可用，按设置交 DeepSeek 判断（{e}）"),
                    row,
                )?;
                json!({"action":"PLAN","fallback":true,"error":e,"model":model.model()})
            }
            Err(e) => return Err(e.into()),
        };
        let pointer = pointer_source.filter(|_| matches!(intent["category"].as_u64(), Some(1 | 3 | 7..=9)));
        if supplied_material.is_some() || pointer.is_some() {
            if let Some(binding) = supplied_material {
                intent["requested_material"] = binding;
            }
            if let Some(source) = pointer {
                intent["material_source_question_id"] = source.into();
            }
            intent["category"] = 3.into();
            intent["label"] = "补充".into();
            intent["action"] = "PLAN".into();
        } else if protected_request && intent["category"] == 7 {
            intent["category"] = 1.into();
            intent["label"] = "新题".into();
            intent["action"] = "PLAN".into();
        }
        if truthy(reading) {
            intent["reading"] = reading.clone()
        }
        if db.execute("UPDATE questions SET intent_result=? WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![intent.to_string(),id,revision])?==0{return Ok(IntakeOutcome::Stop)}
        let label = intent["label"]
            .as_str()
            .unwrap_or_else(|| s(&intent["action"]));
        event(
            db,
            &iso(),
            "INFO",
            &format!(
                "本地意图判断：{label}（{} 秒{}）",
                (now() - start).round_ties_even(),
                if truthy(&intent["fallback"]) {
                    "，已改交 DeepSeek"
                } else {
                    ""
                }
            ),
            row,
        )?;
        if intent["action"] == "IGNORE"
            && !store
                .get(&format!("supplement_of:{id}"))?
                .as_ref()
                .is_some_and(truthy)
        {
            db.execute("UPDATE questions SET status='IGNORED',reason=? WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![label,id,revision])?;
            return Ok(IntakeOutcome::Stop);
        }
        q["intent"] = intent;
    } else if let Some(binding) = supplied_material {
        let intent = json!({"category":3,"label":"补充","action":"PLAN","model":"rule","requested_material":binding});
        if db.execute("UPDATE questions SET intent_result=? WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![intent.to_string(),id,revision])?==0{return Ok(IntakeOutcome::Stop)}
        q["intent"] = intent;
    }
    Ok(IntakeOutcome::Plan)
}
