//! Native state transitions for one due receipt or answer paragraph.
//! The window adapter verifies every captured group title and supplies confirmed chat observations.
use super::{
    fingerprint::{shared_run, text_key},
    journal::{self, Advance, AdvanceResult, Recovery},
    ledger::{self, kv, put},
    queue,
};
use crate::segments;
mod ack_readback;
pub(super) use ack_readback::{recorded as recorded_ack, remember as remember_ack_readback};
use chrono::{Local, SecondsFormat, TimeZone};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::fmt;

#[derive(Debug)]
pub enum Error {
    Database(rusqlite::Error),
    Input(String),
    Navigation(String),
    Viewport(String),
    Withdrawn(String),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(e) => write!(f, "{e}"),
            Self::Input(s) | Self::Navigation(s) | Self::Viewport(s) | Self::Withdrawn(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for Error {}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Database(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;
/// A send was clicked and its bubble could not be confirmed in the same turn.
pub const UNCONFIRMED: &str = "已提交，等待目标群新气泡回读";
fn nav(s: &str) -> Error {
    Error::Navigation(s.to_owned())
}
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

pub struct Settings<'a> {
    pub limit: i64,
    pub reply_prefix: &'a str,
    pub ack_text: &'a str,
    pub answer_delay: f64,
    pub segment_interval: f64,
}
#[derive(Clone, Copy)]
pub struct Composer {
    pub blank: bool,
    pub enabled: bool,
}

pub struct Found {
    pub receipt: Option<bool>,
    pub after_anchor: bool,
}

pub trait WindowDelivery {
    fn now(&self) -> f64;
    fn now_iso(&self) -> String;
    fn paused(&self) -> bool;
    fn read_boundary(&mut self, group: &str, body: &str, db: &Connection) -> Result<Value>;
    fn recover(&mut self, group: &str, body: &str, before: &Value) -> Result<Option<bool>>;
    fn find_sent(&mut self, group: &str, body: &str, db: &Connection) -> Result<Found>;
    /// Captures, validates the requested group title, and recognizes the editor and send button.
    fn inspect(&mut self, group: &str, open_group: bool) -> Result<Composer>;
    /// Exact editor image from the most recent title-verified inspection.
    fn draft_digest(&self) -> Option<String> {
        None
    }
    fn draft_text_matches(&self, _body: &str) -> bool {
        false
    }
    /// Whether the editor shows any text, read from its pixels at the most recent
    /// inspection; None when it cannot be read. A grey send button looks the same
    /// for an empty editor and for text WeCom has not yet enabled it for.
    fn draft_present(&self) -> Option<bool> {
        None
    }
    fn focus_draft_end(&mut self, _body: &str) -> Result<bool> {
        Ok(false)
    }
    /// Whether the editor holds what was typed for `body`, as far as the screen can tell:
    /// enough to take it back, never enough to send it.
    fn draft_is_ours(&self, _body: &str) -> bool {
        false
    }
    /// Puts the caret after such a draft. False when it is not ours or its end is not clear.
    fn focus_own_draft_end(&mut self, _body: &str) -> Result<bool> {
        Ok(false)
    }
    fn focus_editor(&mut self) -> Result<()>;
    fn type_text(&mut self, body: &str) -> Result<()>;
    fn erase_typed(&mut self, _count: usize) -> Result<()> {
        Err(nav("当前窗口不支持退格清稿"))
    }
    fn click_send(&mut self) -> Result<()>;
    fn wait(&mut self, millis: u64);
    fn auto_make_up(&mut self, _db: &Connection, _row: &Value) -> Result<()> {
        Ok(())
    }
}

pub(crate) fn event(db: &Connection, at: &str, level: &str, body: &str, row: &Value) -> Result<()> {
    let clipped: String = body.chars().take(2000).collect();
    db.execute(
        "INSERT INTO events(at,level,text,question_id,group_name) VALUES(?,?,?,?,?)",
        params![at, level, clipped, row["id"].as_i64(), row["group_name"].as_str()],
    )?;
    db.execute(
        "DELETE FROM events WHERE id < (SELECT MAX(id)-5000 FROM events)",
        [],
    )?;
    Ok(())
}

pub(crate) fn prefix(setting: &str, name: &str) -> Result<String> {
    if super::fingerprint::is_visual_sender(name) {
        return Ok(String::new());
    }
    if super::fingerprint::is_blank_sender(name) {
        return render_prefix(setting, "");
    }
    render_prefix(setting, &super::reader_roles::mention_name(name))
}

fn render_prefix(setting: &str, name: &str) -> Result<String> {
    let mut out = String::new();
    let mut i = setting.chars().peekable();
    while let Some(ch) = i.next() {
        match ch {
            '{' if i.peek() == Some(&'{') => {
                i.next();
                out.push('{');
            }
            '}' if i.peek() == Some(&'}') => {
                i.next();
                out.push('}');
            }
            '{' => {
                if !i.by_ref().take(5).eq("name}".chars()) {
                    return Err(Error::Input("无效的答疑称呼格式".into()));
                }
                out.push_str(name);
            }
            '}' => return Err(Error::Input("无效的答疑称呼格式".into())),
            _ => out.push(ch),
        }
    }
    Ok(out)
}

pub(super) fn is_ours(key: &str, body: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    let (a, b) = (key.chars().count(), body.chars().count());
    if b <= 8 && a > b + 10 {
        return false;
    }
    let need = 2.max(
        12.min(if b > 4 { b - 1 } else { b })
            .min(2.max(a.saturating_sub(2))),
    );
    shared_run(&key.chars().take(200).collect::<String>(), body) >= need
}

fn since(at: f64) -> Option<String> {
    let sec = (at - 5.0).floor() as i64;
    Local
        .timestamp_opt(sec, 0)
        .single()
        .map(|d| d.to_rfc3339_opts(SecondsFormat::Secs, false))
}

fn reader_recorded(db: &Connection, group: &str, body: &str, pending: &Value) -> Result<bool> {
    let Some(reader_after_id) = pending["reader_after_id"].as_i64().filter(|id| *id >= 0) else {
        // A legacy checkpoint can still be confirmed from its viewport boundary.
        return Ok(false);
    };
    let target = text_key(body);
    let at = pending["at"].as_f64().unwrap_or_default();
    if target.chars().count() < 20 || at == 0.0 {
        return Ok(false);
    }
    let other: Vec<_> = ledger::recent(db, group, 60)?
        .iter()
        .map(|v| text_key(s(v, "text")))
        .filter(|k| !k.is_empty() && *k != target)
        .collect();
    let mut st = db.prepare(
        "SELECT text FROM messages
         WHERE group_name=? AND id>? AND side='right' AND kind='text' AND role='self' AND seen_at>=?
         ORDER BY id DESC LIMIT 40",
    )?;
    let observations = st.query_map(params![group, reader_after_id, since(at)], |row| {
        row.get::<_, Option<String>>(0)
    })?;
    for got in observations {
        let key = text_key(&got?.unwrap_or_default());
        let mine = shared_run(&key, &target);
        if is_ours(&key, &target) && other.iter().all(|o| mine > shared_run(&key, o)) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn recorded_evidence(
    db: &mut Connection,
    ui: &mut impl WindowDelivery,
    row: &Value,
    body: &str,
    pending: &Value,
    mut found: Option<bool>,
    repeated: bool,
) -> Result<Recovery> {
    let group = s(row, "group_name");
    let q = row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
    // A text-only search cannot identify a second identical paragraph.
    // A verified boundary absence outranks a match in unrelated history.
    if !repeated && found.is_none() {
        found = ui.find_sent(group, body, db)?.receipt;
    }
    let recorded = found != Some(true)
        && (recorded_ack(db, group, s(row, "student"), body, pending)?
            || reader_recorded(db, group, body, pending)?);
    let result = journal::settle(db, q, pending, found, recorded, ui.now())?;
    let index = pending["index"].as_i64().unwrap_or(0) + 1;
    match result {
        Recovery::Wait if found == Some(false) => {
            return Err(nav(
                "发送结果待恢复：群里还没看到这一条，稍后再核对一次，仍没有就重发",
            ));
        }
        Recovery::Wait => {
            return Err(nav(
                "发送结果待恢复：缺少目标群新增气泡，保留当前段等待回读",
            ));
        }
        Recovery::SkipAck => {
            event(
                db,
                &ui.now_iso(),
                "WARN",
                &format!(
                    "{group}：给 {} 的“收到” 10 分钟仍无法确认，不再补发，讲解照常",
                    s(row, "student")
                ),
                row,
            )?;
            // Left in the editor, it would hold up every paragraph after it.
            if ui.inspect(group, true).is_ok_and(|state| !state.blank) || ui.draft_is_ours(body) {
                let _ = clear_own_draft(db, ui, group, q, body);
            }
            queue::yielded(db, group, 0.0, ui.now())?;
        }
        Recovery::Retry => {
            let note = if found == Some(false) {
                format!(
                    "{group}：#{q} 这条（{}…）两次核对都不在群里，按未发出处理",
                    body.chars().take(16).collect::<String>()
                )
            } else {
                format!("{group}：#{q} 第 {index} 段 10 分钟仍无法确认是否发出，按未发出补发")
            };
            event(db, &ui.now_iso(), "WARN", &note, row)?;
        }
        _ => (),
    }
    Ok(result)
}

fn advance(db: &mut Connection, q: i64, intent: &mut Value, which: Advance) -> Result<()> {
    match journal::advance(db, q, intent, which)? {
        AdvanceResult::Updated(value) => {
            *intent = value;
            Ok(())
        }
        AdvanceResult::Withdrawn(status) => Err(Error::Withdrawn(status)),
    }
}

fn submit(
    db: &mut Connection,
    ui: &mut impl WindowDelivery,
    row: &Value,
    body: &str,
    intent: &mut Value,
    posted: &mut bool,
    held: bool,
) -> Result<()> {
    let group = s(row, "group_name");
    let q = row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
    let mut state = ui.inspect(group, true)?;
    // With the button still grey the editor looks blank; text of ours in it is not gone.
    if (*posted || held)
        && state.blank
        && (ui.draft_present() != Some(true) || held && !ui.draft_is_ours(body))
    {
        return Err(nav("已记录输入的草稿已移出，等待目标群气泡回读"));
    }
    // A draft this ticket left behind is sent as it stands only if it still reads exactly as
    // typed. Otherwise it is taken back: the picture of the editor changes with the window, and
    // the screen reads two drafts in five with another space or comma. It is not typed again
    // in the same breath. Someone may have sent it just before the Backspaces, which then find
    // an empty editor too, so the next attempt reads the group first.
    let left = *posted || intent["retry_draft"].as_str().is_some_and(|s| !s.is_empty());
    if left
        && (!state.blank || held)
        && !(ui.draft_text_matches(body) && (*posted || ui.draft_digest().as_deref() == intent["retry_draft"].as_str()))
        && clear_own_draft(db, ui, group, q, body)?
    {
        return Err(nav("COMPOSER_DRAFT_CLEARED：已清掉上次没发出去的草稿，核对群里没有后重新输入"));
    }
    let mut reuse = None;
    if !*posted && !state.blank && state.enabled
        && let Some(expected) = intent["retry_draft"].as_str().filter(|s| !s.is_empty())
        && ui.draft_digest().as_deref() == Some(expected)
    {
        // A click may have been interrupted. Only consider the original draft.
        *posted = true;
        reuse = Some(expected.to_owned());
    }
    if !*posted {
        // A grey button makes the editor look blank. Where this ticket left a draft, whatever can
        // be read there is taken for it, or for words of someone else: nothing is typed behind it.
        if !state.blank || held || left && ui.draft_present() == Some(true) {
            return Err(nav(
                "COMPOSER_DRAFT_PRESERVED：输入框已有草稿或未找到发送按钮",
            ));
        }
        ui.focus_editor()?;
        if !ui.inspect(group, false)?.blank {
            return Err(nav("COMPOSER_DRAFT_PRESERVED：取得焦点时输入框已变化"));
        }
        ui.type_text(body)?;
        advance(db, q, intent, Advance::Typed)?;
    }
    // Text this attempt typed gets ten more seconds: WeCom can be slow to show it.
    let typed_now = !*posted;
    let deadline = ui.now()
        + 3.0
        + body.chars().count() as f64 / 150.0
        + if typed_now { 10.0 } else { 0.0 };
    while !state.enabled {
        state = ui.inspect(group, false)?;
        if !state.enabled {
            if ui.now() >= deadline {
                // A long draft left behind cannot be read back whole, so a later
                // attempt could never send it. Take back what this attempt typed.
                if typed_now && take_back_typed(db, ui, group, q, body)? {
                    return Err(nav(
                        "COMPOSER_SEND_NOT_READY：发送按钮迟迟不可用，已删掉刚输入的这段，核对群里没有后重新输入",
                    ));
                }
                // The draft of an earlier attempt would wait for this button without end. The
                // record keeps saying typed, so the group is read before it is typed again.
                if !typed_now {
                    if clear_own_draft(db, ui, group, q, body)? {
                        return Err(nav("COMPOSER_DRAFT_CLEARED：发送按钮迟迟不可用，已清掉上次的草稿，核对群里没有后重新输入"));
                    }
                    if ui.draft_present() == Some(true) {
                        return Err(nav("COMPOSER_DRAFT_PRESERVED：发送按钮迟迟不可用，输入框里的草稿不能确认是自己的"));
                    }
                }
                return Err(nav("COMPOSER_SEND_NOT_READY：已记录输入，等待发送按钮可用"));
            }
            ui.wait(200);
        }
    }
    if *posted {
        // A prepared entry proves typing once succeeded, not what is in the
        // editor now. Read the whole draft and recheck the pixels after OCR.
        let expected = reuse.or_else(|| ui.draft_digest())
            .filter(|digest| !digest.is_empty() && ui.draft_text_matches(body))
            .ok_or_else(|| nav("COMPOSER_DRAFT_PRESERVED：无法确认输入框内仍是完整原稿"))?;
        let current = ui.inspect(group, false)?;
        if current.blank || !current.enabled || ui.draft_digest().as_deref() != Some(&expected) {
            return Err(nav("COMPOSER_DRAFT_PRESERVED：恢复发送前草稿已变化"));
        }
    }
    if ui.paused() {
        return Err(nav("发送已暂停，保留输入框"));
    }
    advance(db, q, intent, Advance::Submitting(ui.draft_digest()))?;
    for _ in 0..3 {
        match ui.click_send() {
            // Nothing was clicked. Find the button again in the window as it is now, as long as
            // it would still send this draft; the title is checked on the way.
            Err(Error::Navigation(message)) if message.starts_with("WECOM_WINDOW_RESIZED") => {
                ui.wait(400);
                if ui.paused() || !ui.inspect(group, false)?.enabled || !ui.draft_is_ours(body) {
                    return Err(Error::Navigation(message));
                }
            }
            result => return result,
        }
    }
    ui.click_send()
}

/// Takes back a draft an earlier attempt of this ticket typed and could not send. Backspaces from its end erase as much as was typed and no more, so words someone put in
/// front of it stay, and the draft then counts as theirs. True once the editor is empty.
fn clear_own_draft(
    db: &mut Connection,
    ui: &mut impl WindowDelivery,
    group: &str,
    q: i64,
    body: &str,
) -> Result<bool> {
    if ui.paused() || !ui.draft_is_ours(body) || !ui.focus_own_draft_end(body)? {
        return Ok(false);
    }
    ui.inspect(group, false)?;
    if ui.paused() || !ui.draft_is_ours(body) {
        return Ok(false);
    }
    let units = body.replace("\r\n", "\n").replace('\n', "\u{2028}").encode_utf16().count();
    ui.erase_typed(units)?;
    let deadline = ui.now() + 3.0 + body.chars().count() as f64 / 150.0;
    loop {
        let state = ui.inspect(group, false)?;
        if state.blank && ui.draft_present() != Some(true) {
            break;
        }
        if ui.now() >= deadline {
            return Ok(false);
        }
        ui.wait(200);
    }
    let row = json!({"id": q, "group_name": group});
    event(
        db,
        &ui.now_iso(),
        "INFO",
        &format!("{group}：#{q} 已清掉上次没发出去的这段草稿"),
        &row,
    )?;
    Ok(true)
}

/// Before any click the caret is still at the end of what this attempt typed, so
/// that many Backspaces erase exactly it. Only text the editor actually shows is
/// taken back: a teacher may have sent the draft meanwhile. The record still says
/// typed, so the next attempt reads the group back before typing it again.
/// Returns true once the editor shows no text; otherwise the draft stays.
fn take_back_typed(
    db: &mut Connection,
    ui: &mut impl WindowDelivery,
    group: &str,
    q: i64,
    body: &str,
) -> Result<bool> {
    if ui.paused() || ui.inspect(group, false).is_err() || ui.paused() {
        return Ok(false);
    }
    if ui.draft_present() != Some(true) {
        return Ok(false);
    }
    let units = body.replace("\r\n", "\n").replace('\n', "\u{2028}").encode_utf16().count();
    ui.erase_typed(units)?;
    let deadline = ui.now() + 3.0 + body.chars().count() as f64 / 150.0;
    loop {
        ui.inspect(group, false)?;
        match ui.draft_present() {
            Some(false) => break,
            _ if ui.now() >= deadline => return Ok(false),
            _ => ui.wait(200),
        }
    }
    let row = json!({"id": q, "group_name": group});
    event(
        db,
        &ui.now_iso(),
        "INFO",
        &format!("{group}：#{q} 发送按钮迟迟不可用，已删掉刚输入的这段，核对群里没有后重新输入"),
        &row,
    )?;
    Ok(true)
}

fn clean_withdrawn_draft(
    db: &Connection, ui: &mut impl WindowDelivery, row: &Value, group: &str, body: &str, posted: bool,
) -> Result<()> {
    // Only this invocation's successful type_text leaves the caret at the end.
    // inspect(false) verifies the current title without navigating or refocusing.
    let cleared = if !posted && !ui.paused() && ui.inspect(group, false).is_ok() && !ui.paused() {
        let units = body.replace("\r\n", "\n").replace('\n', "\u{2028}").encode_utf16().count();
        let _ = ui.erase_typed(units);
        ui.inspect(group, false).is_ok_and(|state| state.blank)
    } else {
        false
    };
    let q = &row["id"];
    if cleared {
        event(db, &ui.now_iso(), "INFO", &format!("{group}：#{q} 已清掉输入框里没发出的这段"), row)
    } else {
        event(db, &ui.now_iso(), "WARN", &format!("{group}输入框里还留着 #{q} 没发出的草稿，请老师手动删掉，不要按回车"), row)
    }
}

fn finish(db: &mut Connection, ui: &mut impl WindowDelivery, row: &Value) -> Result<()> {
    let q = row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if journal::interrupted(&tx, q)? || kv(&tx, &journal::pending_key(q))?.is_some() {
        return Ok(());
    }
    if tx.execute("UPDATE questions SET status='SENT',sent_at=?,ack_state=CASE WHEN ack_state='DUE' THEN 'SKIPPED' ELSE ack_state END WHERE id=? AND updated_at IS ? AND status IN ('ANSWERED','SENDING')",
        params![ui.now_iso(),q,row["updated_at"].as_f64()])?==0{return Ok(());}
    if !s(row, "plan").is_empty() {
        put(&tx, &format!("photo_coverage:{q}"), &true.into())?;
    }
    let key = format!("delivered_before:{q}");
    if let Some(before) = kv(&tx, &key)?
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty())
    {
        tx.execute("UPDATE questions SET answer=? || char(10) || char(10) || COALESCE(answer,'') WHERE id=?",params![before,q])?;
        tx.execute("DELETE FROM kv WHERE key=?", [key])?;
    }
    tx.commit()?;
    event(
        db,
        &ui.now_iso(),
        "INFO",
        &format!(
            "{}：已把回答发给 {}",
            s(row, "group_name"),
            s(row, "student")
        ),
        row,
    )?;
    if let Err(e) = ui.auto_make_up(db, row) {
        eprintln!("auto make-up for #{q} failed: {e}");
    }
    Ok(())
}

/// A recovered draft may predate the current focus. Never backspace until
/// its full text, target, caret position and unchanged pixels are verified.
fn withdraw_interrupted_draft<W: WindowDelivery>(
    db: &mut Connection,
    ui: &mut W,
    row: &Value,
    pending: &Value,
) -> Result<()> {
    let q = row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
    let group = s(row, "group_name");
    let typed = [&pending["draft_digest"], &pending["retry_draft"]]
        .into_iter()
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()));
    if pending["composer_posted"] == true || typed.is_some() {
        let body = s(pending, "text");
        let clear = |ui: &mut W| -> Result<bool> {
            let state = ui.inspect(group, true)?;
            // A grey button looks like an empty editor; text in it is not gone.
            if state.blank && ui.draft_present() != Some(true) {
                return Ok(true);
            }
            let digest = ui.draft_digest().filter(|s| !s.is_empty());
            if !state.blank && digest.is_none() || ui.paused() {
                return Ok(false);
            }
            // Unchanged to the pixel, or ours as far as the screen reads (see `submit`). An
            // attempt stopped before the click left no picture to compare with.
            let verified = if digest.is_some() && typed == digest.as_deref() && ui.focus_draft_end(body)? {
                ui.inspect(group, false)?.enabled && ui.draft_digest() == digest
            } else if ui.draft_is_ours(body) && ui.focus_own_draft_end(body)? {
                ui.inspect(group, false)?;
                ui.draft_is_ours(body)
            } else {
                false
            };
            if !verified
                || kv(db, &journal::pending_key(q))?.as_ref() != Some(pending)
                || !journal::interrupted(db, q)?
            {
                return Ok(false);
            }
            let units = body
                .replace("\r\n", "\n")
                .replace('\n', "\u{2028}")
                .encode_utf16()
                .count();
            if ui.paused() {
                return Ok(false);
            }
            ui.erase_typed(units)?;
            Ok(ui.inspect(group, false)?.blank && ui.draft_present() != Some(true))
        };
        if !matches!(clear(ui), Ok(true)) {
            let warn = format!("composer_draft_warned:{q}");
            if db.execute(
                "INSERT OR IGNORE INTO kv(key,value) VALUES(?,'true')",
                [warn],
            )? != 0
            {
                event(
                    db,
                    &ui.now_iso(),
                    "WARN",
                    &format!(
                        "{group}：#{q} 已收到补充，未能核实旧草稿或清空结果，保留记录。请核对输入框，不要按回车"
                    ),
                    row,
                )?;
            }
            return Err(nav("COMPOSER_DRAFT_PRESERVED：补充后等待核对原草稿"));
        }
    }
    journal::clear_withdrawn(db, q, pending)?;
    Ok(())
}

fn interrupt(
    db: &mut Connection,
    ui: &mut impl WindowDelivery,
    row: &Value,
    parts: &[String],
    done: usize,
) -> Result<()> {
    let q = row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !journal::interrupted(&tx, q)? || kv(&tx, &journal::pending_key(q))?.is_some() {
        return Ok(());
    }
    let key = format!("delivered_before:{q}");
    let prior = kv(&tx, &key)?
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let delivered = std::iter::once(prior.as_str())
        .chain(parts.iter().take(done).map(String::as_str))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !delivered.is_empty() {
        put(&tx, &key, &delivered.into())?;
    }
    if tx.execute("UPDATE questions SET status='COLLECTING',kind=NULL,targets=NULL,reason=NULL,answer=NULL,answer_messages=NULL,plan=NULL,summary=NULL,check_note=NULL,search_result=NULL,intent_result=NULL,context_plan=NULL,grading=NULL,sent_segments=0,send_started_at=NULL,context_searched=0,attempts=0,next_try_at=0,last_error=NULL,updated_at=? WHERE id=? AND status='SENDING' AND updated_at IS ? AND COALESCE(sent_segments,0)=?",params![ui.now(),q,row["updated_at"].as_f64(),done as i64])? == 0 {
        return Ok(());
    }
    for k in [
        "interrupt",
        "incomplete",
        "delivery_confirmed",
        "delivery_retry",
        "delivery_pending",
        "composer_draft_warned",
        "late",
    ] {
        tx.execute("DELETE FROM kv WHERE key=?", [format!("{k}:{q}")])?;
    }
    put(&tx, &format!("deadline_from:{q}"), &ui.now().into())?;
    tx.commit()?;
    event(
        db,
        &ui.now_iso(),
        "INFO",
        &format!(
            "{}：已停下 #{q} 还没发的 {} 段（已发 {done} 段），合上 {} 补发的内容重新作答",
            s(row, "group_name"),
            parts.len().saturating_sub(done),
            s(row, "student")
        ),
        row,
    )
}

fn legacy_boundary(db: &Connection, group: &str, q: i64) -> Result<Value> {
    let mut st=db.prepare("SELECT side,kind,sender,fingerprint FROM screen_messages WHERE group_name=? AND id<=(SELECT MAX(id) FROM screen_messages WHERE question_id=? AND group_name=? AND role='student') AND side IN ('left','right') AND role NOT IN ('context','record','recalled') ORDER BY id DESC LIMIT 4")?;
    let mut rows = st
        .query_map(params![group, q, group], |r| {
            Ok(
                json!({"side":r.get::<_,Option<String>>(0)?,"kind":r.get::<_,Option<String>>(1)?,
        "sender":r.get::<_,Option<String>>(2)?,"fingerprint":r.get::<_,Option<String>>(3)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    Ok(json!({"version":2,"tail":rows}))
}

pub fn send_due(
    db: &mut Connection,
    ui: &mut impl WindowDelivery,
    group: &str,
    settings: &Settings<'_>,
    requested: Option<&Value>,
) -> Result<()> {
    if ui.paused() {
        return Ok(());
    }
    let mut jobs = queue::jobs(
        db,
        &[group.to_owned()],
        ui.now(),
        settings.answer_delay,
        false,
    )?;
    let Some(job) = jobs.remove(group) else {
        return Ok(());
    };
    let row = &job["row"];
    let kind = s(&job, "kind");
    let answer = kind == "answer";
    if requested.is_some_and(|old| old["row"]["id"] != row["id"] || old["kind"] != kind) {
        return Ok(());
    }
    let q = row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
    let done = row["sent_segments"].as_u64().unwrap_or(0) as usize;
    let key = journal::pending_key(q);
    let pending = kv(db, &key)?.unwrap_or(Value::Null);
    let existing = !pending.is_null();
    let student = s(row, "student");
    let names = if !existing && done == 0 {
        super::reader_roles::history_names(db, group, student)?
    } else {
        Vec::new()
    };
    let addressed = names.iter().find(|n| super::reader_roles::mention_name(n) != n.as_str());
    let prefix = prefix(settings.reply_prefix, addressed.map_or(student, String::as_str))?;
    let mut parts: Vec<String> = if answer {
        serde_json::from_value(
            segments::answer_messages(row, settings.limit)
                .map_err(|e| Error::Input(e.to_string()))?,
        )
        .map_err(|e| Error::Input(e.to_string()))?
    } else {
        vec![]
    };
    let frozen = !s(row, "answer_messages").is_empty();
    let first_answer = answer && row["status"] == "ANSWERED" && done == 0 && !existing;
    let mut freeze = first_answer && !frozen;
    if freeze {
        parts = segments::freeze_messages(
            &parts.into_iter().map(|p| (false, p)).collect::<Vec<_>>(),
            &prefix,
            settings.limit,
        )
        .map_err(|e| Error::Input(e.into()))?;
    } else if first_answer && frozen && names.len() > 1 && addressed.is_some() {
        // Writing and workbench edits may have frozen the old salutation before this read.
        let old = [render_prefix(settings.reply_prefix, student)?, self::prefix(settings.reply_prefix, student)?];
        if let Some(first) = parts.first_mut()
            && let Some(body) = old.iter().filter(|p| *p != &prefix).find_map(|p| first.strip_prefix(p))
        {
            *first = format!("{prefix}{body}");
            freeze = true;
        }
    }
    if existing && (pending["kind"] != kind || pending["index"] != done as u64) {
        return Err(nav("发送记录与当前游标不一致，保留记录待核对"));
    }
    if answer
        && !existing
        && row["status"] == "SENDING"
        && journal::interrupted(db, q)?
    {
        interrupt(db, ui, row, &parts, done)?;
        queue::yielded(db, group, 0.0, ui.now())?;
        return Ok(());
    }
    if answer && done >= parts.len() {
        if existing {
            return Err(nav("待回读段超出当前段数，保留原发送记录"));
        }
        finish(db, ui, row)?;
        queue::yielded(db, group, 0.0, ui.now())?;
        return Ok(());
    }
    let body = if existing {
        let text = s(&pending, "text");
        if answer && frozen && parts[done] != text {
            return Err(nav("当前段正文已经更改，保留现有草稿"));
        }
        text.to_owned()
    } else if answer && (freeze || frozen) {
        parts[done].clone()
    } else {
        let text = if !answer {
            format!("{prefix}{}", settings.ack_text)
        } else if done == 0 {
            format!("{prefix}{}", parts[done])
        } else {
            parts[done].clone()
        };
        text.chars().take(settings.limit.max(0) as usize).collect()
    };
    let mut pending = if !existing
        && answer
        && row["status"] == "SENDING"
        && kv(db, &journal::confirmed_key(q))?.is_none_or(|v| v != done as u64)
    {
        let before = legacy_boundary(db, group, q)?;
        let Some(adopted) = journal::adopt_legacy(db, row, &body, &before, ui.now())? else {
            return Ok(());
        };
        adopted
    } else {
        pending
    };
    let mut expected = (!pending.is_null()).then_some(&pending);
    let repeated = answer && done > 0 && {
        let key = text_key(&body);
        parts[..done].iter().any(|t| key == text_key(t))
    };
    let mut found = Some(false);
    let mut posted =
        existing && pending["phase"] == "prepared" && pending["composer_posted"] == true;
    // This segment's draft was still in the editor when the last attempt gave up. If it is gone
    // now, whoever was asked to clear it may have sent it instead: the group is read before it
    // is typed again (ticket 903 had the segment twice).
    let left = existing
        && pending["phase"] == "prepared"
        && !posted
        && pending["retry_draft"].as_str().is_some_and(|s| !s.is_empty());
    let mut in_editor = false;
    if posted || left {
        found = ui.recover(group, &body, &pending["before"])?;
        if found != Some(true)
            && ui.inspect(group, true)?.blank
            && (ui.draft_present() != Some(true) || left && !ui.draft_is_ours(&body))
        {
            // The draft could have been sent or cleared while we were away.
            // Check reader evidence and require the usual retry settlement.
            match recorded_evidence(db, ui, row, &body, &pending, found, repeated)? {
                Recovery::Confirmed => found = Some(true),
                Recovery::Retry => {
                    found = Some(false);
                    posted = false;
                    expected = None;
                }
                _ => return Ok(()),
            }
        }
    } else if !pending.is_null() && pending["phase"] != "prepared" {
        // The editor before the group: a draft seen here and sent by hand a moment later is
        // either read back below or missed by `submit`, and never typed a second time. Nothing
        // on the window is asked for between settling the record and writing the next one, so
        // an error cannot lose what is known of the draft.
        if pending["composer_posted"] == true {
            let state = ui.inspect(group, true)?;
            in_editor = !state.blank || ui.draft_is_ours(&body);
        }
        let legacy = answer && pending["legacy"] == true;
        // A legacy boundary precedes all paragraphs. A repeated paragraph
        // cannot be distinguished from an earlier one by that boundary.
        found = if legacy && repeated {
            None
        } else {
            ui.recover(group, &body, &super::ack_claim::boundary(&pending, student))?
        };
        if found != Some(true) {
            match recorded_evidence(db, ui, row, &body, &pending, found, repeated)? {
                Recovery::Confirmed => found = Some(true),
                Recovery::Retry => {
                    found = Some(false);
                    expected = None;
                }
                _ => return Ok(()),
            }
        }
    }
    // The draft is still in the editor: nobody has sent it since the boundary of the last
    // attempt, which therefore stays the one to look behind. So it is when the group was just
    // found twice without the segment after a click that missed.
    let held = found != Some(true)
        && if left {
            expected.is_some()
        } else {
            !posted && expected.is_none() && in_editor
        };
    let clicked = found != Some(true);
    if clicked {
        if answer && journal::interrupted(db, q)? {
            if !pending.is_null() {
                withdraw_interrupted_draft(db, ui, row, &pending)?;
            }
            interrupt(db, ui, row, &parts, done)?;
            queue::yielded(db, group, 0.0, ui.now())?;
            return Ok(());
        }
        let before = if (posted || held) && pending["before"].as_object().is_some_and(|o| !o.is_empty()) {
            pending["before"].clone()
        } else {
            ui.read_boundary(group, &body, db)?
        };
        let tail = before["tail"].as_array().and_then(|p| p.last());
        if !answer
            && !super::fingerprint::is_blank_sender(student)
            && tail.is_some_and(|o| {
                o["side"] == "right" && o["kind"] == "text" && o["fingerprint"] == text_key(&body)
            })
            && !super::ack_claim::claimed_tail(db, group, &body, &before)?
        {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE questions SET ack_state='SENT',ack_at=? WHERE id=?",
                params![ui.now(), q],
            )?;
            tx.execute(
                "DELETE FROM kv WHERE key IN (?,?)",
                params![key, format!("delivery_retry:{q}")],
            )?;
            tx.commit()?;
            event(
                db,
                &ui.now_iso(),
                "INFO",
                &format!(
                    "{group}：群里最新一条已经是给 {} 的“收到”，不再重复发，讲解照常",
                    s(row, "student")
                ),
                row,
            )?;
            queue::yielded(db, group, 0.0, ui.now())?;
            return Ok(());
        }
        let Some(mut intent) = journal::prepare_current(
            db,
            row,
            &journal::Intent {
                kind,
                text: &body,
                before: &before,
                posted,
                retry_draft: if pending["phase"] == "submitting" && pending["composer_posted"] == true {
                    pending["draft_digest"].as_str()
                } else {
                    pending["retry_draft"].as_str()
                },
                freeze: freeze.then_some(parts.as_slice()),
                epoch: ui.now(),
                iso: &ui.now_iso(),
            },
            expected,
        )?
        else {
            return Ok(());
        };
        let sent = submit(db, ui, row, &body, &mut intent, &mut posted, held);
        match sent {
            Err(Error::Withdrawn(status)) => {
                clean_withdrawn_draft(db, ui, row, group, &body, posted)?;
                journal::clear_withdrawn(db, q, &intent)?;
                if status == "INTERRUPTED" {
                    interrupt(db, ui, row, &parts, done)?;
                    queue::yielded(db, group, 0.0, ui.now())?;
                    return Ok(());
                }
                let status = match status.as_str() {
                    "SKIPPED" => "跳过",
                    "IGNORED" => "判为非问题",
                    "HUMAN" => "标为人工已答",
                    "GONE" => "删除",
                    "SENT" => "标为已发",
                    _ => "改了状态",
                };
                let part = if answer {
                    format!("第 {} 段", done + 1)
                } else {
                    "“收到”".into()
                };
                event(
                    db,
                    &ui.now_iso(),
                    "INFO",
                    &format!("{group}：#{q} 已{status}，{part}已停止提交"),
                    row,
                )?;
                queue::yielded(db, group, 0.0, ui.now())?;
                return Ok(());
            }
            Err(Error::Input(message)) if !answer && intent["phase"] != "submitting" => {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if !journal::fail_ack(&tx, q, &intent)? {
                    return Ok(());
                }
                tx.commit()?;
                event(
                    db,
                    &ui.now_iso(),
                    "WARN",
                    &format!("给 {} 回“收到”失败：{message}", s(row, "student")),
                    row,
                )?;
                queue::yielded(db, group, 0.0, ui.now())?;
                return Ok(());
            }
            Err(Error::Navigation(message)) if message.starts_with("COMPOSER_DRAFT_PRESERVED") => {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if tx.execute("INSERT OR IGNORE INTO kv(key,value) VALUES(?,'true')",
                    [format!("composer_draft_warned:{q}")])? != 0 {
                    event(&tx, &ui.now_iso(), "WARN", &format!("{group}：#{q} 输入框里有草稿挡住发送，需要老师清空，不要按回车"), row)?;
                }
                tx.commit()?;
                return Err(Error::Navigation(message));
            }
            result => result?,
        }
        let recovered = ui.recover(group, &body, &super::ack_claim::boundary(&intent, student))?;
        let confirmed = if recovered.is_none() && !repeated {
            ui.find_sent(group, &body, db)?.receipt
        } else {
            recovered
        };
        if confirmed != Some(true) {
            return Err(nav(UNCONFIRMED));
        }
        pending = intent;
    }
    if journal::confirm_at(db, row, &pending, clicked, &ui.now_iso(), ui.now())?
        == journal::Confirmation::Superseded
    {
        return Ok(());
    }
    let note = if answer {
        format!("已发出第 {}/{} 段", done + 1, parts.len())
    } else {
        "已发出“收到”".into()
    };
    event(db, &ui.now_iso(), "INFO", &note, row)?;
    if answer && journal::interrupted(db, q)? {
        interrupt(db, ui, row, &parts, done + 1)?;
        queue::yielded(db, group, 0.0, ui.now())?;
        return Ok(());
    }
    if answer && done + 1 == parts.len() {
        finish(db, ui, row)?;
    }
    queue::yielded(
        db,
        group,
        if answer {
            settings.segment_interval
        } else {
            0.0
        },
        ui.now(),
    )?;
    Ok(())
}
