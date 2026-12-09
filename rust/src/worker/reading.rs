use super::*;
use crate::{
    cursor::ledger::event_timestamp_value,
    intake_text::{question_numbers, quoted_text},
    segments::summary_items,
};
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};
static RESEND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("清楚|清晰|看得清|重拍|重发|补发|再发|补全|这张|完整").unwrap());
pub(super) static WRITING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)作文|写作|应用文|续写|批改.{0,3}(信|文章)|Para(?:graph)?\s*[12]\s*[:：]|Dear\b[\s\S]*\bYours\b").unwrap()
});
fn merge(store: &mut Store, row: &Value, earlier: i64, time: f64) -> WorkResult<bool> {
    let id = qid(row)?;
    let tx = store
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A skipped order or a newly received revision takes precedence over a stale model response.
    let current=tx.execute("UPDATE questions SET status='IGNORED',reason=? WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![format!("并入 #{earlier}"),id,row["updated_at"].as_f64()])?;
    if current == 0 {
        return Ok(true);
    }
    let reopened=tx.execute("UPDATE questions SET status='READY',kind=NULL,targets=NULL,reason=NULL,answer=NULL,plan=NULL,summary=NULL,check_note=NULL,answer_messages=NULL,sent_segments=0,sent_at=NULL,send_started_at=NULL,ack_state='PENDING',ack_at=NULL,attempts=0,next_try_at=0,last_error=NULL,intent_result=NULL,updated_at=? WHERE id=? AND group_name=? AND student=? AND kind='确认批改' AND status IN ('SENT','HUMAN')",params![time,earlier,s(&row["group_name"]),s(&row["student"])])?;
    if reopened == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE messages SET question_id=? WHERE question_id=?",
        params![earlier, id],
    )?;
    for key in ["delivery_confirmed", "delivery_pending", "delivery_retry"] {
        tx.execute("DELETE FROM kv WHERE key=?", [format!("{key}:{earlier}")])?;
    }
    put(&tx, &format!("marks_confirmed:{earlier}"), &true.into())?;
    let prev = json!({"id":earlier,"group_name":row["group_name"]});
    event(
        &tx,
        &iso(),
        "INFO",
        &format!(
            "{}：{} 确认改好的答案是对的，接着讲 #{earlier}",
            s(&row["group_name"]),
            s(&row["student"])
        ),
        &prev,
    )?;
    tx.commit()?;
    Ok(true)
}
pub(super) fn read_words(
    store: &mut Store,
    st: &Settings,
    row: &Value,
    q: &mut Value,
    model: &impl LocalModel,
    time: f64,
) -> WorkResult<bool> {
    let source = items(&q["history"])
        .iter()
        .rev()
        .find(|h| matches!(s(&h["status"]), "SENT" | "HUMAN"))
        .filter(|h| event_timestamp_value(&h["at"]).is_some_and(|at| time - at < 21600.))
        .cloned();
    let src = source.as_ref().unwrap_or(&Value::Null);
    let mut pending = BTreeSet::new();
    let mut sent = BTreeSet::new();
    for (number, _, words) in summary_items(s(&src["summary"]), false, false, false)? {
        if let Ok(n) = number.parse::<u32>() {
            if words.contains("待定") {
                pending.insert(n);
            } else {
                sent.insert(n);
            }
        }
    }
    let confirms = src["kind"] == "确认批改";
    let ask = confirms.then(|| {
        st.values["marks_confirm_text"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("题号旁边后来写的答案，是你对过参考答案以后改的吗？")
    });
    let own = items(&q["parts"]).iter().filter(|p| p["role"] != "context");
    let mut text = vec![];
    let mut photos = false;
    for p in own {
        if p["kind"] == "image" {
            photos = true
        }
        if p["kind"] == "text" && !quoted_text(s(&p["text"]))? {
            text.push(s(&p["text"]))
        }
    }
    let words = text.join(" ");
    let words = words.trim();
    let blank = BTreeSet::new();
    let mut reading = Value::Null;
    if truthy(&st.values["local_intent_enabled"]) && !words.is_empty() {
        match local_intent::reuse::read_for_intake(
            q,
            model,
            &parsed(&row["intent_result"])["reading"],
            if photos { &pending } else { &blank },
            ask,
        ) {
            Ok(v) => reading = v,
            Err(err) => event(
                store.connection(),
                &iso(),
                "WARN",
                &format!("本地解析学生原话不可用，按规则处理（{err}）"),
                row,
            )?,
        }
    }
    if truthy(&reading) {
        q["reading"] = reading.clone();
        if confirms
            && reading["confirms"] == "yes"
            && q["context_plan"]["marking_reply_to"].is_null()
            && merge(store, row, qid(src)?, time)?
        {
            return Ok(true);
        }
    }
    if !pending.is_empty() && photos && !confirms {
        let resend = words.is_empty()
            || if truthy(&reading) {
                reading["resend"] == true
            } else {
                RESEND.is_match(words) && question_numbers(words)?.is_subset(&pending)
            };
        if resend {
            let context = parsed(&src["context_plan"]);
            let whole = matches!(s(&context["scope"]), "all_batch" | "remaining_batch");
            let delivered = if whole {
                sent.difference(&pending).copied().collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            q["resend"] = json!({"numbers":pending,"question_id":src["id"],"kind":s(&src["kind"]),"whole":whole,"delivered":delivered});
            let nums = pending
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join("、");
            let prefix = if whole {
                format!("这批照片是补发的：上次要整批讲，第 {nums} 题所在的那篇这次全讲")
            } else {
                format!("这批照片是补发的清晰版：接着讲上次没讲完的第 {nums} 题")
            };
            event(
                store.connection(),
                &iso(),
                "INFO",
                &format!("{prefix}（#{}）", src["id"]),
                row,
            )?;
        }
    }
    if truthy(&reading) {
        let mut notes = Vec::new();
        if truthy(&reading["skip"]) {
            notes.push(format!(
                "已懂不讲 {}",
                items(&reading["skip"])
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("、")
            ))
        }
        if truthy(&reading["find_wrong"]) {
            notes.push("要找出做错的题".into())
        }
        if reading["writing"] == false && WRITING.is_match(words) {
            notes.push("问的不是写作".into())
        }
        if !notes.is_empty() {
            event(
                store.connection(),
                &iso(),
                "INFO",
                &format!("本地解析学生原话：{}", notes.join("；")),
                row,
            )?;
        }
    }
    Ok(false)
}
