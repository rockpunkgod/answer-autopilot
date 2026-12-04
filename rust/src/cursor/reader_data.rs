//! Durable intake, read-position reset and reconciliation. All question and message mutations share a transaction.
use super::{
    delivery::{self, Result},
    documents, ledger,
    read_anchor::{self, Changes},
    reader_roles::{self as roles, TeacherMemory, notice, s},
};
use crate::{
    config::{Settings, truthy},
    intake::{StudentMessage, record_student},
    store::rows,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};
pub fn first_boundary(
    view: &[Value],
    history: &[Value],
    st: &Settings,
    at: &str,
    changes: &mut Changes,
) -> usize {
    for (i, _) in history
        .iter()
        .enumerate()
        .filter(|(_, r)| r["side"] != "center")
        .take(12)
    {
        if let Some(n) = read_anchor::anchor(
            view,
            &history[i..],
            at,
            st.values["ack_text"].as_str().unwrap_or(""),
            false,
            true,
            changes,
        ) {
            return n + 1;
        }
    }
    view.iter()
        .rposition(|v| {
            v["side"] == "right" || v["side"] == "left" && roles::is_staff(st, s(v, "sender"))
        })
        .map_or(0, |i| i + 1)
}
pub trait Material {
    fn photo(&mut self, db: &Connection, index: usize) -> Result<(String, Option<String>)>;
    fn save_thumb(&mut self, index: usize, id: i64);
    fn teacher_ack(&mut self, text: &str) -> Option<bool>;
}
fn quote(m: &Value) -> Option<String> {
    let q = &m["extra"]["quote"];
    q.as_object()
        .filter(|o| !o.is_empty())
        .map(|_| json!({"sender":s(q,"sender"),"text":s(q,"text")}).to_string())
}
pub fn ingest(
    db: &mut Connection,
    memory: &mut TeacherMemory,
    st: &Settings,
    g: &str,
    view: &[Value],
    first: bool,
    at: &str,
    epoch: f64,
    material: &mut impl Material,
    changes: &mut Changes,
) -> Result<bool> {
    let mut skip = 0;
    let mut old = 0;
    let mut replay = false;
    let mut has_history = false;
    let bodies = roles::ours(db, g, st)?;
    if first {
        let history = rows(
            db,
            "SELECT side,kind,sender,fingerprint,text,seen_at FROM messages WHERE group_name=? AND role NOT IN ('context','record','recalled') ORDER BY id DESC LIMIT 600",
            [g],
        )?;
        old = first_boundary(view, &history, st, at, changes);
        has_history = !history.is_empty();
        if has_history {
            skip = old;
            old = 0;
            replay = !view[skip..].iter().any(|m| m["side"] != "center");
            if skip != 0 {
                notice(
                    db,
                    g,
                    None,
                    at,
                    "INFO",
                    &format!("{g}：重新定位，跳过画面中 {skip} 条历史记录"),
                )?
            }
        }
    }
    for m in &view[skip..] {
        if m["side"] == "left" && m["sender_cut"] != true && !s(m, "sender").is_empty() {
            roles::canonical(db, g, s(m, "sender"), false)?;
        }
    }
    let local = truthy(&st.values["local_intent_enabled"]);
    for (i, m) in view.iter().enumerate().skip(skip) {
        let side = s(m, "side");
        let kind = s(m, "kind");
        let fp = s(m, "fingerprint");
        let mut sender = if side == "left" {
            roles::canonical(db, g, s(m, "sender"), m["sender_cut"] == true)?
        } else {
            String::new()
        };
        let mut text = s(m, "text").to_owned();
        let mut reply_quote = m["extra"]["quote"].clone();
        if i - skip >= old
            && side == "left"
            && kind == "text"
            && m["sender_cut"] != true
            && roles::is_staff(st, &sender)
            && let Some((student, reply, quote)) =
                roles::staff_student_reply(db, st, g, &sender, &text, &reply_quote, at)?
        {
            sender = student;
            text = reply;
            reply_quote = quote;
        }
        let role = match side {
            "right"
                if bodies.iter().any(|body| delivery::is_ours(fp, body))
                    && !(kind == "text" && roles::ack_copy(db, g, st, fp)?) =>
            {
                "self"
            }
            "right" => "human",
            "center" => "system",
            _ if sender.is_empty() => "unattributed",
            _ if roles::is_staff(st, &sender) => "staff",
            _ if i - skip < old => "old",
            _ => "student",
        };
        let mut path = None;
        let picture = kind == "image" && matches!(role, "student" | "unattributed");
        if picture {
            (text, path) = material.photo(db, i)?;
        } else if role == "student" && truthy(&m["extra"]["file"]) {
            text = documents::message_text(
                &m["extra"]["file"],
                Path::new(st.values["wecom_cache_root"].as_str().unwrap_or_default()),
                epoch,
            )
        }
        let quoted = reply_quote.as_object().filter(|o| !o.is_empty()).map(|_| {
            json!({"sender":s(&reply_quote,"sender"),"text":s(&reply_quote,"text")}).to_string()
        });
        let mid = if role == "student" {
            record_student(
                db,
                &StudentMessage {
                    group: g,
                    sender: &sender,
                    kind,
                    text: &text,
                    image_path: path.as_deref(),
                    fingerprint: fp,
                    quoted_json: quoted.as_deref(),
                },
                local,
                epoch,
                at,
            )?
            .1
        } else {
            let teacher = matches!(role, "human" | "staff") && kind == "text";
            let ack = if teacher && local {
                material.teacher_ack(&text)
            } else {
                None
            };
            let tx = db.transaction()?;
            if teacher {
                memory.reply(&tx, g, &text, &m["extra"]["quote"], ack, epoch, at)?;
            }
            tx.execute("INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,image_path,role,question_id,seen_at,quote) VALUES(?,?,?,?,?,?,?,?,NULL,?,?)",params![g,side,sender,kind,fp,text,path,role,at,quoted])?;
            let mid = tx.last_insert_rowid();
            if !first && role == "self" && kind == "text" && quoted.is_none() {
                delivery::remember_ack_readback(&tx, g, view, i, mid, at)?;
            }
            tx.commit()?;
            mid
        };
        if picture {
            material.save_thumb(i, mid)
        }
        if role == "unattributed" {
            notice(
                db,
                g,
                None,
                at,
                "WARN",
                &format!("{g}：消息 {mid} 的发送者未识别，已保留内容待确认，未归为老师或学生"),
            )?
        }
    }
    if first {
        db.execute("UPDATE groups SET initialized=1 WHERE name=?", [g])?;
        let act = if has_history {
            "重建已读位置"
        } else {
            "首次读取"
        };
        notice(
            db,
            g,
            None,
            at,
            "INFO",
            &format!("{g}：{act}，新增 {} 条消息记录", view.len() - skip),
        )?
    }
    Ok(replay)
}
pub fn reset(
    db: &mut Connection,
    g: &str,
    view: &[Value],
    request: &Value,
    at: &str,
) -> Result<()> {
    let tx = db.transaction()?;
    for m in view {
        let sender = if m["side"] == "left" {
            roles::canonical(&tx, g, s(m, "sender"), m["sender_cut"] == true)?
        } else {
            String::new()
        };
        tx.execute("INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,image_path,role,question_id,seen_at,quote) VALUES(?,?,?,?,?,?,NULL,?,NULL,?,?)",params![g,s(m,"side"),sender,s(m,"kind"),s(m,"fingerprint"),s(m,"text"),if m["side"]=="center"{"system"}else{"old"},at,quote(m)])?;
    }
    let mut skipped = vec![];
    if truthy(&request["skip_open"]) {
        for q in rows(
            &tx,
            "SELECT id FROM questions WHERE group_name=? AND status IN ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED','SENDING')",
            [g],
        )? {
            let id = q["id"].as_i64().unwrap_or_default();
            skipped.push(id.to_string());
            tx.execute("UPDATE questions SET status='SKIPPED' WHERE id=?", [id])?;
            for k in ["delivery_pending", "delivery_retry", "delivery_hold"] {
                tx.execute("DELETE FROM kv WHERE key=?", [format!("{k}:{id}")])?;
            }
        }
    }
    tx.execute("DELETE FROM kv WHERE key=?", [format!("calibrate:{g}")])?;
    tx.execute(
        "UPDATE groups SET initialized=1,error_count=0,retry_at=0,last_error=NULL WHERE name=?",
        [g],
    )?;
    let n = view.iter().filter(|m| m["side"] != "center").count();
    let more = if skipped.is_empty() {
        String::new()
    } else {
        format!("；已跳过未发完的题 #{}", skipped.join("、#"))
    };
    notice(
        &tx,
        g,
        None,
        at,
        "INFO",
        &format!(
            "{g}：已按人工要求校准已读位置，当前画面 {n} 条消息都算已读，之后的新消息才收题{more}"
        ),
    )?;
    tx.commit()?;
    Ok(())
}
pub(super) fn recollect(
    db: &rusqlite::Transaction<'_>,
    g: &str,
    q: &Value,
    at: &str,
    epoch: f64,
) -> Result<()> {
    let id = q["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
    crate::intake::recollect(db, id, s(q, "status"), g, s(q, "student"), epoch, at)?;
    Ok(())
}
pub fn apply_changes(
    db: &mut Connection,
    g: &str,
    changes: &Changes,
    at: &str,
    epoch: f64,
) -> Result<()> {
    let mut unique = BTreeSet::new();
    for mid in changes.recalled.iter().filter(|id| unique.insert(**id)) {
        let tx = db.transaction()?;
        let Some(row) = rows(
            &tx,
            "SELECT id, role,sender,question_id FROM messages WHERE id=? AND group_name=?",
            params![mid, g],
        )?
        .into_iter()
        .next() else {
            continue;
        };
        if row["role"] == "recalled" {
            continue;
        }
        let id = row["question_id"].as_i64();
        tx.execute(
            "UPDATE messages SET role='recalled',question_id=NULL WHERE id=?",
            [mid],
        )?;
        let mut note = String::new();
        if let Some(q) = rows(&tx, "SELECT * FROM questions WHERE id=?", [id])?
            .into_iter()
            .next()
            .filter(|q| roles::open(s(q, "status")))
        {
            let any = tx
                .query_row(
                    "SELECT 1 FROM messages WHERE question_id=? LIMIT 1",
                    [id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if any {
                recollect(&tx, g, &q, at, epoch)?;
                note = format!("，已从 #{} 里去掉，重新作答", q["id"])
            } else {
                tx.execute(
                    "UPDATE questions SET status='IGNORED',reason='学生已撤回' WHERE id=?",
                    [id],
                )?;
                note = format!("，#{} 只有这一条，已不作答", q["id"])
            }
        }
        let name = s(&row, "sender");
        notice(
            &tx,
            g,
            id,
            at,
            "INFO",
            &format!(
                "{g}：{} 撤回了一条消息{note}",
                if name.is_empty() { "本账号" } else { name }
            ),
        )?;
        tx.commit()?;
    }
    for (mid, fp) in changes
        .reloaded
        .iter()
        .map(|(i, s)| (*i, s))
        .collect::<std::collections::BTreeMap<_, _>>()
    {
        db.execute(
            "UPDATE messages SET fingerprint=? WHERE id=? AND group_name=?",
            params![fp, mid, g],
        )?;
        notice(
            db,
            g,
            None,
            at,
            "INFO",
            &format!("{g}：一张图片记录时还没加载完，已按加载后的样子更新（消息 {mid}）"),
        )?
    }
    Ok(())
}
pub fn save_boundary(
    db: &mut Connection,
    g: &str,
    messages: &[Value],
    at: &str,
    signature: &str,
    resynced: bool,
) -> Result<()> {
    let newest=db.query_row("SELECT COALESCE(MAX(id),0) FROM messages WHERE group_name=? AND role NOT IN ('context','record','recalled')",[g],|r|r.get::<_,i64>(0))?;
    let Some(last) = messages.iter().rev().find(|m| m["side"] != "center") else {
        return Ok(());
    };
    let tail=messages.iter().rev().take(32).map(|m|json!({"side":m["side"],"kind":m["kind"],"fingerprint":m["fingerprint"],"sender":m["sender"],"text":if m["side"]=="center"{s(m,"text")}else{""},"seen_at":at,"cut":m["cut"]==true,"sender_cut":m["sender_cut"]==true})).collect::<Vec<_>>();
    let state = super::state::captured(messages, at, &ledger::recent(db, g, 60)?);
    let preview = s(last, "text").chars().take(40).collect::<String>();
    let tx = db.transaction()?;
    ledger::put(
        &tx,
        &format!("read_boundary:{g}"),
        &json!({"version":super::state::PARSER_VERSION,"tail":tail,"last_id":newest,"cursor_state":state,"signature":signature,"resynced":resynced,"preview":preview}),
    )?;
    tx.commit()?;
    Ok(())
}
