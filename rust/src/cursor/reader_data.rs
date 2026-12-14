//! Durable intake, read-position reset and reconciliation. All question and message mutations share a transaction.
mod attribution;
mod stale;

use super::{
    delivery::{self, Result},
    documents, ledger,
    read_anchor::{self, Changes},
    reader_roles::{self as roles, TeacherMemory, notice, s},
};
use crate::{
    config::{Settings, truthy},
    intake::{StudentMessage, record_student_in_batch, report_duplicates},
    store::rows,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
pub fn first_boundary(
    view: &[Value],
    history: &[Value],
    st: &Settings,
    at: &str,
    changes: &mut Changes,
) -> usize {
    // An independently re-matched pending prefix outranks a repeated historical
    // pair inside it. Ordinary reconstructed counts still defer to real anchors.
    let resumed = changes.resumed_mixed
        && changes.confirmed_unread.as_ref().is_some_and(|r| r.end == view.len());
    let search = if resumed { &[][..] } else { history };
    for (i, _) in search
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
            // An actual stored anchor always outranks a reconstructed unread count.
            changes.confirmed_unread = None;
            return n + 1;
        }
    }
    view.iter()
        .rposition(|v| {
            v["side"] == "right" || v["side"] == "left" && roles::is_staff(st, s(v, "sender"))
        })
        .map_or(0, |i| i + 1)
}
/// A newer time label can be visible before the view has reached the end.
/// Only retry if a teacher reply would hide a still-unanswered student.
#[cfg(all(windows, feature = "native-ocr"))]
pub(super) fn needs_reply_boundary(
    db: &Connection,
    st: &Settings,
    group: &str,
    view: &[Value],
    history: &[Value],
    start: usize,
    at: &str,
) -> Result<bool> {
    if !view[start..].iter().any(|row| {
        row["side"] == "left" && roles::is_staff(st, s(row, "sender"))
    }) {
        return Ok(false);
    }
    let mut probe = Changes::default();
    probe.confirmed_unread = Some(start..view.len());
    let end = first_boundary(view, history, st, at, &mut probe);
    let Some(range) = probe.confirmed_unread else {
        return Ok(false);
    };
    Ok(!stale::unanswered(db, st, group, view, range, end, at)?.is_empty())
}

pub trait Material {
    fn photo(&mut self, db: &Connection, index: usize) -> Result<(String, Option<String>)>;
    fn save_thumb(&mut self, index: usize, id: i64);
    fn teacher_ack(&mut self, text: &str) -> Option<bool>;
    fn unattributed(&mut self, _index: usize, _mid: i64) {}
    fn unread_nickname(&mut self, _index: usize, _mid: i64) {}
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
    roles::remember_aliases(db, g, view)?;
    let mut skip = 0;
    let mut old = 0;
    let mut replay = false;
    let mut has_history = false;
    let mut restored = BTreeSet::new();
    let outgoing = roles::outgoing(db, g, st)?;
    if first {
        let history = rows(
            db,
            "SELECT side,kind,sender,fingerprint,text,seen_at,quote FROM screen_messages WHERE group_name=? AND role NOT IN ('context','record','recalled') ORDER BY id DESC LIMIT 600",
            [g],
        )?;
        old = first_boundary(view, &history, st, at, changes);
        has_history = !history.is_empty();
        if has_history {
            skip = old;
            old = 0;
            if let Some(confirmed) = changes.confirmed_unread.take() {
                restored = stale::unanswered(db, st, g, view, confirmed, skip, at)?;
            }
            // A selectively restored row is behind the saved on-screen tail.
            // It must never become an alternative anchor for skipped replies.
            replay = !view[skip..].iter().any(|m| m["side"] != "center");
            let omitted = skip - restored.len();
            if omitted != 0 {
                notice(
                    db,
                    g,
                    None,
                    at,
                    "INFO",
                    &format!("{g}：重新定位，跳过画面中 {omitted} 条历史记录"),
                )?
            }
        }
    }
    let added = view.len() - skip + restored.len();
    let masked;
    let view = if let Some(&first_pending) = restored.first() {
        // Keep the original indices used for OCR crops and thumbnails. Exclude
        // completed conversations from attribution as well as ticket creation.
        let mut selected = view.to_vec();
        for (i, row) in selected.iter_mut().enumerate().take(skip).skip(first_pending) {
            if !restored.contains(&i) {
                *row = Value::Null;
            }
        }
        skip = first_pending;
        masked = selected;
        &masked[..]
    } else {
        view
    };
    let mut attribution =
        attribution::Attribution::inspect(db, g, st, view, skip, skip + old, material)?;
    roles::remember_rejected(
        db,
        g,
        attribution.reasons.keys().map(|&i| s(&view[i], "sender")),
    )?;
    for (i, m) in view.iter().enumerate().skip(skip) {
        if m["side"] == "left"
            && m["sender_cut"] != true
            && !s(m, "sender").is_empty()
            && !attribution.reasons.contains_key(&i)
        {
            roles::canonical(db, g, s(m, "sender"), false)?;
        }
    }
    let local = truthy(&st.values["local_intent_enabled"]);
    let mut duplicates = BTreeMap::new();
    for (i, m) in view.iter().enumerate().skip(skip) {
        if m.is_null() {
            continue;
        }
        let side = s(m, "side");
        let kind = s(m, "kind");
        let fp = s(m, "fingerprint");
        let reason = attribution.reasons.get(&i);
        let mut sender = if side == "left" && reason.is_none() {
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
                if outgoing.contains(fp)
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
            (text, path) = attribution
                .photos
                .remove(&i)
                .unwrap_or_else(|| material.photo(db, i))?;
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
            record_student_in_batch(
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
                &mut duplicates,
            )?
            .1
        } else {
            // A generic ACK can also fit a different waiting student's ticket.
            // Only the submitted blank recipient's anchored readback can claim it.
            let shared_ack = role == "human"
                && side == "right"
                && kind == "text"
                && quoted.is_none()
                && fp == super::fingerprint::text_key(st.values["ack_text"].as_str().unwrap_or(""))
                && roles::pending_blank_ack(db, g, &text)?;
            let contested = role == "human"
                && side == "right"
                && kind == "text"
                && quoted.is_none()
                && super::ack_claim::reserved(db, g, &text)?;
            let teacher = !shared_ack
                && !contested
                && matches!(role, "human" | "staff")
                && kind == "text";
            let ack = if teacher && roles::teacher_ack_text(st, &text) {
                Some(true)
            } else if teacher && local {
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
            if !first && (role == "self" || shared_ack) && kind == "text" && quoted.is_none() {
                let confirmed =
                    delivery::remember_ack_readback(&tx, g, view, i, mid, at, shared_ack)?;
                if shared_ack && confirmed {
                    tx.execute("UPDATE messages SET role='self' WHERE id=?", [mid])?;
                }
            }
            tx.commit()?;
            mid
        };
        if picture {
            material.save_thumb(i, mid)
        }
        // The first message under a nickname the parser could not read keeps its
        // frame, so the line can be read offline without anyone sending a picture.
        if role == "student"
            && super::fingerprint::is_visual_sender(&sender)
            && db
                .query_row(
                    "SELECT 1 FROM messages WHERE group_name=? AND sender=? AND id<? LIMIT 1",
                    params![g, sender, mid],
                    |_| Ok(()),
                )
                .optional()?
                .is_none()
            && super::cases::claim_shadow_report(db, g, epoch).unwrap_or(false)
        {
            material.unread_nickname(i, mid);
        }
        if role == "unattributed" {
            if super::cases::claim_shadow_report(db, g, epoch).unwrap_or(false) {
                material.unattributed(i, mid);
            }
            let detail = reason.map_or(String::new(), |why| format!("（{why}）"));
            notice(
                db,
                g,
                None,
                at,
                "WARN",
                &format!(
                    "{g}：消息 {mid} 的发送者未识别{detail}，已保留内容待确认，未归为老师或学生"
                ),
            )?
        }
    }
    report_duplicates(db, g, at, &duplicates)?;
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
            &format!("{g}：{act}，新增 {added} 条消息记录"),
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
    roles::remember_aliases(&tx, g, view)?;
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
    tx.execute(
        "DELETE FROM kv WHERE key IN (?,?)",
        [format!("calibrate:{g}"), format!("anchor_retries:{g}")],
    )?;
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
/// A photo recorded while it was still loading got the original matched to its placeholder, and
/// the reload above only refreshes its fingerprint (ticket 477: the prompt photo was stored as a
/// copy of the next photo). Now that it has loaded, match its original and text again from the
/// loaded picture. `shown` are the rows `material` indexes; only a single image carrying the
/// reloaded fingerprint is trusted, and only photos of open tickets change. The loaded thumbnail
/// replaces the placeholder and the one-time original lookups start over, so a lookup that finds
/// nothing now is retried from the real picture; an original matched only to the placeholder is
/// dropped. A ticket already past collecting is answered again, as when the student adds a
/// message (AA-053).
pub fn refresh_reloaded(
    db: &mut Connection,
    g: &str,
    changes: &Changes,
    shown: &[Value],
    material: &mut impl Material,
    at: &str,
    epoch: f64,
) -> Result<()> {
    // The verified visible page also contains rows before the saved unread boundary.
    roles::remember_aliases(db, g, shown)?;
    const ROW: &str = "SELECT m.role,m.image_path,m.question_id,q.status,q.student \
        FROM messages m LEFT JOIN questions q ON q.id=m.question_id \
        WHERE m.id=? AND m.group_name=? AND m.kind='image'";
    let changeable = |row: &Value| {
        matches!(s(row, "role"), "student" | "unattributed")
            && (row["question_id"].is_null() || roles::open(s(row, "status")))
    };
    let reloaded = changes
        .reloaded
        .iter()
        .map(|(id, fp)| (*id, fp.as_str()))
        .collect::<std::collections::BTreeMap<_, _>>();
    for (mid, fp) in reloaded {
        let hits = shown
            .iter()
            .enumerate()
            .filter(|(_, m)| m["kind"] == "image" && s(m, "fingerprint") == fp)
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        let [index] = hits.as_slice() else { continue };
        if !rows(db, ROW, params![mid, g])?
            .first()
            .is_some_and(changeable)
        {
            continue;
        }
        let (text, path) = material.photo(db, *index)?;
        // Reading the original can take a while; check the ticket again under the write lock.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(row) = rows(&tx, ROW, params![mid, g])?
            .into_iter()
            .next()
            .filter(changeable)
        else {
            continue;
        };
        tx.execute(
            "DELETE FROM kv WHERE key IN (?,?)",
            params![
                format!("original_upgrade:{mid}"),
                format!("original_tries:{mid}")
            ],
        )?;
        if row["image_path"].as_str() != path.as_deref() {
            tx.execute(
                "UPDATE messages SET image_path=?,text=? WHERE id=? AND group_name=?",
                params![path, text, mid, g],
            )?;
            let id = row["question_id"].as_i64();
            let mut note = String::new();
            if let Some(id) = id.filter(|_| s(&row, "status") != "COLLECTING") {
                recollect(
                    &tx,
                    g,
                    &json!({"id":id,"status":s(&row, "status"),"student":s(&row, "student")}),
                    at,
                    epoch,
                )?;
                note = format!("，#{id} 重新作答");
            }
            let found = if path.is_some() {
                "重新找回了原图并重新识别"
            } else {
                "没找到对应原图，先按缩略图识别，稍后再找"
            };
            notice(
                &tx,
                g,
                id,
                at,
                "INFO",
                &format!("{g}：一张图片加载完成后{found}（消息 {mid}）{note}"),
            )?;
        }
        tx.commit()?;
        material.save_thumb(*index, mid);
    }
    Ok(())
}
pub(crate) fn latest_on_screen(db: &Connection, group: &str) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT COALESCE(MAX(id),0) FROM screen_messages
         WHERE group_name=? AND role NOT IN ('context','record','recalled')",
        [group],
        |r| r.get(0),
    )
}

/// An older client could save the id of an imported attachment along with a
/// genuine screen capture. Only reuse that capture while no later chat row exists.
pub(crate) fn boundary_matches(
    db: &Connection,
    group: &str,
    saved: &Value,
    latest: i64,
) -> rusqlite::Result<bool> {
    let Some(mid) = saved["last_id"].as_i64() else {
        return Ok(false);
    };
    if mid <= latest || latest == 0 {
        return Ok(mid == latest);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages m JOIN kv k ON k.key='cache_photo_part:'||m.id
         WHERE m.id=? AND m.group_name=? AND m.kind='image' AND m.role='student')",
        params![mid, group],
        |r| r.get(0),
    )
}

pub fn save_boundary(
    db: &mut Connection,
    g: &str,
    messages: &[Value],
    at: &str,
    signature: &str,
    resynced: bool,
) -> Result<()> {
    let newest = latest_on_screen(db, g)?;
    let Some(last) = messages.iter().rev().find(|m| m["side"] != "center") else {
        return Ok(());
    };
    let tail = messages.iter().rev().take(32).map(|m| {
        let mut row = json!({"side":m["side"],"kind":m["kind"],"fingerprint":m["fingerprint"],"sender":m["sender"],"text":if m["side"]=="center"{s(m,"text")}else{""},"seen_at":at,"cut":m["cut"]==true,"sender_cut":m["sender_cut"]==true});
        super::read_quote::remember(m, &mut row);
        row
    }).collect::<Vec<_>>();
    let state = super::state::captured(messages, at, &ledger::recent(db, g, 60)?);
    let preview = s(last, "text").chars().take(40).collect::<String>();
    let tx = db.transaction()?;
    tx.execute("DELETE FROM kv WHERE key=?", [format!("anchor_retries:{g}")])?;
    ledger::put(
        &tx,
        &format!("read_boundary:{g}"),
        &json!({"version":super::state::PARSER_VERSION,"tail":tail,"last_id":newest,"cursor_state":state,"signature":signature,"resynced":resynced,"preview":preview}),
    )?;
    tx.commit()?;
    Ok(())
}
#[cfg(test)]
mod reload_tests {
    use super::*;
    use crate::store::Store;

    const AT: &str = "2026-01-15T09:00:21+09:00";
    /// Finds `original` for whichever shown photo it is asked about; `meanwhile` runs while it
    /// reads, as another thread would.
    struct Cache {
        original: Option<&'static str>,
        meanwhile: Option<&'static str>,
        asked: Vec<usize>,
        thumbs: Vec<(usize, i64)>,
    }
    impl Material for Cache {
        fn photo(&mut self, db: &Connection, index: usize) -> Result<(String, Option<String>)> {
            self.asked.push(index);
            if let Some(sql) = self.meanwhile {
                db.execute(sql, [])?;
            }
            Ok((
                format!("text read from shown photo {index}"),
                self.original.map(Into::into),
            ))
        }
        fn save_thumb(&mut self, index: usize, id: i64) {
            self.thumbs.push((index, id));
        }
        fn teacher_ack(&mut self, _: &str) -> Option<bool> {
            None
        }
    }
    fn cache(original: Option<&'static str>) -> Cache {
        Cache {
            original,
            meanwhile: None,
            asked: vec![],
            thumbs: vec![],
        }
    }
    fn store() -> Store {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let db = store.connection();
        for (id, status) in [(1, "COLLECTING"), (2, "SENT"), (3, "CLASSIFIED")] {
            db.execute("INSERT INTO questions(id,group_name,student,kind,created_at,status,answer) VALUES(?,'Example group','Learner','读后续写','2026-01-15T09:00:00+09:00',?,'old answer')", params![id, status]).unwrap();
        }
        for (id, q, path) in [
            // 10 was recorded while loading and got the next photo's original.
            (10, 1, Some("originals/second.jpg")),
            (11, 1, Some("originals/second.jpg")),
            (12, 2, Some("originals/sent.jpg")),
            (13, 3, Some("originals/second.jpg")),
            (14, 1, None),
        ] {
            db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,text,image_path,fingerprint,seen_at) VALUES(?,?,'Example group','Learner','left','student','image','text of the second page',?,'loading','2026-01-15T09:00:00+09:00')", params![id, q, path]).unwrap();
            // The placeholder already used up the one-time lookups.
            for key in ["original_upgrade", "original_tries"] {
                db.execute(
                    "INSERT INTO kv(key,value) VALUES(?,'1')",
                    [format!("{key}:{id}")],
                )
                .unwrap();
            }
        }
        store
    }
    fn reloaded(pairs: &[(i64, &str)]) -> Changes {
        let mut changes = Changes::default();
        changes
            .reloaded
            .extend(pairs.iter().map(|(id, fp)| (*id, fp.to_string())));
        changes
    }

    #[test]
    fn fs_read_047_aliases_on_already_read_rows() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let db = store.connection_mut();
        let g = "合成群";
        let row = |ocr: &str, name: &str| json!({"kind":"text","side":"left","sender":name,
            "fingerprint":"合成文字","text":"合成文字","extra":{"sender_alias":ocr}});
        let mut material = cache(None);
        let page = [row("甲C", "甲💭")];
        refresh_reloaded(db, g, &Changes::default(), &page, &mut material, AT, 0.).unwrap();
        assert_eq!(roles::history_names(db, g, "甲C").unwrap(), ["甲💭", "甲C"]);
        let changed = db.total_changes();
        refresh_reloaded(db, g, &Changes::default(), &page, &mut material, AT, 0.).unwrap();
        assert_eq!(db.total_changes(), changed);
        assert_eq!(db.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0)).unwrap(), 0);

        let anchor = json!({"kind":"text","side":"right","fingerprint":"右侧合成回复",
            "text":"右侧合成回复"});
        reset(db, g, &[row("甲Q", "甲💭"), anchor.clone()], &Value::Null, AT).unwrap();
        let home = tempfile::tempdir().unwrap();
        let replay = ingest(db, &mut TeacherMemory::default(), &Settings::load(home.path()), g,
            &[row("甲", "甲💭"), anchor], true, AT, 0., &mut material, &mut Changes::default()).unwrap();
        assert!(replay);
        for name in ["甲", "甲C", "甲Q", "甲💭"] {
            assert_eq!(roles::history_names(db, g, name).unwrap(), ["甲💭", "甲", "甲C", "甲Q"]);
        }
        let many: Vec<_> = (0..310).map(|i| row(&format!("名{i}Q"), &format!("名{i}💭"))).collect();
        roles::remember_aliases(db, g, &many).unwrap();
        let aliases = ledger::kv(db, &format!("sender_aliases:{g}")).unwrap().unwrap();
        assert_eq!(aliases.as_object().unwrap().len(), 300);
    }
    fn shown(fingerprints: &[&str]) -> Vec<Value> {
        fingerprints
            .iter()
            .map(|fp| json!({"kind":"image","side":"left","sender":"Learner","fingerprint":fp}))
            .collect()
    }
    fn refresh(db: &mut Connection, pairs: &[(i64, &str)], fps: &[&str], material: &mut Cache) {
        refresh_reloaded(
            db,
            "Example group",
            &reloaded(pairs),
            &shown(fps),
            material,
            AT,
            0.0,
        )
        .unwrap();
    }
    fn message(db: &Connection, id: i64) -> (Option<String>, String) {
        db.query_row(
            "SELECT image_path,text FROM messages WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }
    fn ticket(db: &Connection, id: i64) -> (String, Option<String>) {
        db.query_row(
            "SELECT status,answer FROM questions WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }
    fn markers(db: &Connection, id: i64) -> i64 {
        db.query_row(
            "SELECT count(*) FROM kv WHERE key IN (?,?)",
            params![
                format!("original_upgrade:{id}"),
                format!("original_tries:{id}")
            ],
            |r| r.get(0),
        )
        .unwrap()
    }
    fn notes(db: &Connection) -> Vec<String> {
        let mut stmt = db.prepare("SELECT text FROM events ORDER BY id").unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn fs_read_028_photo_recorded_while_loading_gets_its_own_original_after_it_loads() {
        let mut store = store();
        let mut material = cache(Some("originals/first.jpg"));
        let db = store.connection_mut();
        refresh(
            db,
            &[(10, "prompt"), (12, "sent-photo"), (10, "prompt")],
            &["prompt", "second", "sent-photo"],
            &mut material,
        );
        assert_eq!(
            message(db, 10),
            (
                Some("originals/first.jpg".into()),
                "text read from shown photo 0".into()
            )
        );
        assert_eq!(message(db, 11).0.as_deref(), Some("originals/second.jpg"));
        // A sent ticket's photo is history and stays as it was.
        assert_eq!(message(db, 12).0.as_deref(), Some("originals/sent.jpg"));
        assert_eq!(markers(db, 12), 2);
        assert_eq!(material.asked, vec![0]);
        assert_eq!(material.thumbs, vec![(0, 10)]);
        // The corrected photo may still be upgraded later; its neighbour keeps its own state.
        assert_eq!(markers(db, 10), 0);
        assert_eq!(markers(db, 11), 2);
        // Still collecting: the corrected page is simply read when the ticket settles.
        assert_eq!(
            ticket(db, 1),
            ("COLLECTING".into(), Some("old answer".into()))
        );
        let notes = notes(db);
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].contains("重新找回了原图") && notes[0].contains("消息 10"),
            "{notes:?}"
        );
    }

    #[test]
    fn fs_read_029_answer_drafted_from_the_wrong_page_is_redone() {
        let mut store = store();
        let mut material = cache(Some("originals/first.jpg"));
        let db = store.connection_mut();
        refresh(db, &[(13, "prompt")], &["prompt"], &mut material);
        assert_eq!(message(db, 13).0.as_deref(), Some("originals/first.jpg"));
        assert_eq!(ticket(db, 3), ("COLLECTING".into(), None));
    }

    #[test]
    fn fs_read_030_unsure_or_unchanged_reloads_leave_the_record_alone() {
        let mut store = store();
        let db = store.connection_mut();
        // Two shown photos carry the reloaded fingerprint: which one it is cannot be told.
        let mut twins = cache(Some("originals/first.jpg"));
        refresh(db, &[(10, "prompt")], &["prompt", "prompt"], &mut twins);
        assert!(twins.asked.is_empty() && twins.thumbs.is_empty());
        assert_eq!(markers(db, 10), 2);
        // The loaded photo leads to the same original: only the loaded thumbnail is kept and the
        // lookups may run again from it.
        let mut same = cache(Some("originals/second.jpg"));
        refresh(db, &[(10, "prompt")], &["prompt"], &mut same);
        assert_eq!(same.thumbs, vec![(0, 10)]);
        assert_eq!(markers(db, 10), 0);
        assert_eq!(
            message(db, 10),
            (
                Some("originals/second.jpg".into()),
                "text of the second page".into()
            )
        );
        // A photo still without an original stays without one until the lookup finds it.
        let mut none = cache(None);
        refresh(db, &[(14, "prompt")], &["prompt"], &mut none);
        assert_eq!(none.thumbs, vec![(0, 14)]);
        assert_eq!(markers(db, 14), 0);
        assert_eq!(message(db, 14).0, None);
        assert!(notes(db).is_empty());
    }

    #[test]
    fn fs_read_031_original_matched_only_to_the_placeholder_is_dropped() {
        let mut store = store();
        let mut material = cache(None);
        let db = store.connection_mut();
        refresh(db, &[(10, "prompt")], &["prompt"], &mut material);
        assert_eq!(
            message(db, 10),
            (None, "text read from shown photo 0".into())
        );
        assert_eq!(material.thumbs, vec![(0, 10)]);
        assert_eq!(markers(db, 10), 0);
        let notes = notes(db);
        assert!(notes[0].contains("没找到对应原图"), "{notes:?}");
    }

    #[test]
    fn fs_read_032_ticket_sent_while_the_original_is_read_is_left_alone() {
        let mut store = store();
        let mut material = cache(Some("originals/first.jpg"));
        material.meanwhile = Some("UPDATE questions SET status='SENDING' WHERE id=1");
        let db = store.connection_mut();
        refresh(db, &[(10, "prompt")], &["prompt"], &mut material);
        assert_eq!(material.asked, vec![0]);
        assert!(material.thumbs.is_empty());
        assert_eq!(message(db, 10).0.as_deref(), Some("originals/second.jpg"));
        assert_eq!(markers(db, 10), 2);
        assert_eq!(ticket(db, 1).0, "SENDING");
        assert!(notes(db).is_empty());
    }
}
