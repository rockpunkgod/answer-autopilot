//! The verified-window reader, including absolute unread counts, cursor migration and multi-photo recovery.
mod context;
pub mod history;
mod material;
mod schedule;
pub mod screens;
pub mod sequence;
use super::{
    cases,
    chat::ChatMessage,
    delivery::{Error, Result},
    desktop::DesktopWindow,
    documents, fingerprint, ledger,
    navigation::{
        BottomEvidence, NativeNavigation, Screen, history_content_shift as content_shift,
        sparse_content_shift,
    },
    photo_intake, read_anchor,
    reader_data::{self, Material},
    reader_roles::{self as roles, notice, s},
    receipts, records, state,
};
use crate::{
    config::{Settings, truthy},
    store::rows,
};
use chrono::{Local, SecondsFormat, TimeDelta};
use rusqlite::{Connection, OptionalExtension, params};
pub use schedule::{ReadJob, record_read};
use sequence::{Bubble, records as as_records, wrap};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
fn now() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}
fn epoch() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn put(db: &Connection, k: &str, v: &Value) -> Result<()> {
    db.execute(
        "INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![k, v.to_string()],
    )?;
    Ok(())
}
fn activity(db: &Connection, g: &str, id: Option<i64>, what: &str) -> Result<()> {
    put(
        db,
        "activity:window",
        &json!({"what":what,"group":g,"question_id":id,"since":epoch()}),
    )
}
fn cancelled(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        Err(Error::Navigation("值守已停止".into()))
    } else {
        Ok(())
    }
}
fn snapshot(rec: &mut cases::CaseRecorder, f: &Screen) -> bool {
    use image::ImageEncoder;
    let im = f.chat_image();
    let mut buf = vec![];
    let ok = image::codecs::png::PngEncoder::new_with_quality(
        &mut buf,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Adaptive,
    )
    .write_image(
        im.as_raw(),
        im.width(),
        im.height(),
        image::ExtendedColorType::Rgb8,
    )
    .is_ok();
    rec.remember_page(ok.then_some(&buf)).is_ok() && ok
}
struct WindowHistory<'a> {
    d: &'a mut DesktopWindow,
    nav: &'a mut NativeNavigation,
    g: &'a str,
    latest: &'a mut Screen,
    older: Option<Screen>,
    visible_chat: super::controls::Rect,
    latest_visible: super::controls::Rect,
    latest_shown: screens::Shown,
    /// The older screen read last; none while the latest one is still the previous screen.
    shown: Option<screens::Shown>,
    started: bool,
    scrolled: bool,
    index: usize,
    previous: u8,
    step: i32,
    stop: &'a AtomicBool,
    archive: Option<cases::CaseRecorder>,
    home: &'a Path,
    edge: Option<image::RgbImage>,
}
impl WindowHistory<'_> {
    fn recorder(&mut self) -> Option<&mut cases::CaseRecorder> {
        if self.archive.is_none() {
            let mut recorder = cases::CaseRecorder::open(self.home).ok()?;
            snapshot(&mut recorder, self.latest);
            self.archive = Some(recorder);
        }
        self.archive.as_mut()
    }
}
impl history::History for WindowHistory<'_> {
    fn reactions(&self) -> Option<[super::controls::Rect; 2]> {
        self.latest.reactions
    }
    fn next(&mut self) -> Result<Option<history::Older>> {
        cancelled(self.stop)?;
        let last = self.older.as_mut().unwrap_or(&mut *self.latest);
        self.started = true;
        self.scrolled = true;
        let Some(mut p) = self.nav.older_for_read(self.d, self.g, last, self.step)? else {
            return Ok(None);
        };
        p.restore_history_crop(last);
        self.index += 1;
        let at = now();
        let parsed = self.nav.messages(self.d, &p, self.previous)?;
        let visible = parsed.chat;
        let shown = screens::Shown::new(&parsed.messages, visible);
        let msgs = self
            .nav
            .complete_page_messages(self.d, self.g, &p, parsed)?;
        let shown = shown.keeping(&msgs);
        let (mut rows, shift) = sequence::history_page(
            msgs,
            self.index,
            (last.chat_image(), last.layout.chat, self.visible_chat),
            (p.chat_image(), p.layout.chat, visible),
        );
        self.visible_chat = visible;
        let apart = shown.continues(self.shown.as_ref().unwrap_or(&self.latest_shown), shift);
        self.shown = Some(shown);
        if let Some(rec) = self.recorder() {
            // Page numbers restart after restore; recorder slots do not.
            let slot = rec.page_count();
            snapshot(rec, &p);
            for row in &mut rows {
                row.evidence_page = Some(slot);
            }
        }
        self.older = Some(p);
        Ok(Some(history::Older { rows, shift, apart, at }))
    }
    fn restore(&mut self) -> Result<()> {
        if self.started {
            cancelled(self.stop)?;
            self.nav.latest_for_read(self.d, self.g)?;
            self.older = None;
            self.visible_chat = self.latest_visible;
            self.shown = None;
            self.started = false;
            self.index = 0
        }
        Ok(())
    }
    fn cases(&mut self) -> Option<&mut cases::CaseRecorder> {
        self.recorder()
    }
    fn clip(&mut self) -> Result<Option<image::RgbImage>> {
        Ok(self.edge.clone())
    }
}
// A badge belongs to the current unopened batch until the actual target
// title has been verified. Keep the observation even if selection fails.
pub(super) fn select_unread(
    db: &mut Connection,
    group: &str,
    badge: Option<u32>,
    select: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    if let Some(count) = badge.filter(|&n| n > 0) {
        Reader::note_unread(db, group, count, epoch())?;
    }
    select()?;
    mark_opened(db, group)
}

fn mark_opened(db: &Connection, group: &str) -> Result<Value> {
    let key = format!("unread:{group}");
    let mut unread = ledger::kv(db, &key)?.unwrap_or_else(|| json!({}));
    if truthy(&unread) && !truthy(&unread["opened"]) {
        unread["opened"] = true.into();
        put(db, &key, &unread)?;
    }
    Ok(unread)
}

// A send or receipt lookup can also consume the visible badge before the
// next intake turn. Record only the already observed batch after title check.
pub(super) fn select_with_pending(
    path: Option<&Path>,
    group: &str,
    select: impl FnOnce() -> Result<()>,
) -> Result<()> {
    select()?;
    if let Some(path) = path {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        mark_opened(&db, group)?;
    }
    Ok(())
}

#[derive(Default)]
pub struct Reader {
    last_view: HashMap<String, String>,
    teachers: roles::TeacherMemory,
    scheduling: schedule::Schedule,
}
impl Reader {
    pub fn read_group(
        &mut self,
        db: &mut Connection,
        d: &mut DesktopWindow,
        nav: &mut NativeNavigation,
        st: &Settings,
        g: &str,
        stop: &AtomicBool,
    ) -> Result<()> {
        self.read_pass(db, d, nav, st, g, stop, false).map(drop)
    }

    fn read_pass(
        &mut self,
        db: &mut Connection,
        d: &mut DesktopWindow,
        nav: &mut NativeNavigation,
        st: &Settings,
        g: &str,
        stop: &AtomicBool,
        can_yield: bool,
    ) -> Result<bool> {
        self.scheduling.animation = None;
        cancelled(stop)?;
        nav.chat_minimum = Some(st.min_chat_size());
        let key = format!("unread:{g}");
        let mut unread = select_unread(db, g, None, || nav.select_for_read(d, g))?;
        self.scheduling.current = g.into();
        let expected = unread["count"].as_u64().unwrap_or(0) as usize;
        let Some((mut frame, bottom)) = nav.begin_read(d, g, &mut || {
            cancelled(stop)?;
            Ok(can_yield
                && expected == 0
                && unread["above"].as_u64().unwrap_or(0) == 0
                && schedule::delivery_due(db, st, g, epoch())?)
        })? else {
            // Selecting the group may already have consumed the visible
            // badge. Keep its saved count, signature and read boundary.
            return Ok(false);
        };
        let sig = frame.signature();
        self.remember_observed_view(g, sig.clone());
        let mut scrolled = false;
        let group = rows(
            db,
            "SELECT initialized,error_count,last_error FROM groups WHERE name=?",
            [g],
        )?
        .into_iter()
        .next()
        .unwrap_or_else(|| json!({}));
        let calibrate = ledger::kv(db, &format!("calibrate:{g}"))?.unwrap_or(Value::Null);
        let confirmed_pair = bottom.confirmed && frame.reactions.is_some();
        let unread_count = expected.max(unread["above"].as_u64().unwrap_or(0) as usize);
        if !self.same_read(g, &sig, unread_count)
            || !truthy(&group["initialized"])
            || truthy(&calibrate)
        {
            let key_boundary = format!("read_boundary:{g}");
            let mut saved = ledger::kv(db, &key_boundary)?.unwrap_or_else(|| json!({}));
            let version = saved["version"].as_i64().unwrap_or(1);
            let previous = if version < state::PARSER_VERSION {
                version as u8
            } else {
                0
            };
            let observed = nav.messages(d, &frame, previous)?;
            let bottom = bottom.with_intake_photo(&observed, &frame.layout);
            let y = observed.chat;
            let edge = observed
                .messages
                .first()
                .filter(|m| {
                    m.cut
                        && m.side == "left"
                        && m.kind == "image"
                        && m.bounds[1] <= y.top + 2
                        && m.bounds[3] < y.bottom - 3
                })
                .and_then(|m| m.thumb.clone());
            let above = observed.unread_above.unwrap_or(0) as u64;
            if above > unread["above"].as_u64().unwrap_or(0) {
                unread["above"] = above.into();
                unread["opened"] = true.into();
                put(db, &key, &unread)?
            }
            let at = now();
            let time = epoch();
            let shown = screens::Shown::new(&observed.messages, y);
            let complete = nav.complete_page_messages(d, g, &frame, observed)?;
            let shown = shown.keeping(&complete);
            let visible = sequence::wrap_viewport(
                complete,
                0,
                (frame.chat_image(), frame.layout.chat, y),
            );
            let records = as_records(&visible);
            let mut changes = read_anchor::Changes::default();
            let (new, first, replay) = if truthy(&calibrate) {
                reader_data::reset(db, g, &records, &calibrate, &at)?;
                (visible.clone(), false, true)
            } else {
                let mut history = WindowHistory {
                    d,
                    nav,
                    g,
                    latest: &mut frame,
                    older: None,
                    visible_chat: y,
                    latest_visible: y,
                    latest_shown: shown,
                    shown: None,
                    started: false,
                    scrolled: false,
                    index: 0,
                    previous,
                    step: history::unread_step(db, g, &group["last_error"])?,
                    stop,
                    archive: None,
                    home: &st.home,
                    edge,
                };
                let input = history::Request {
                    st,
                    group: g,
                    latest: &visible,
                    at: &at,
                    epoch: time,
                    expected: expected.max(unread["above"].as_u64().unwrap_or(0) as usize),
                    signature: &sig,
                    bottom,
                    saved: &saved,
                    previous,
                    group_state: &group,
                };
                let got = history::view(db, &input, &mut history, &mut changes);
                scrolled = history.scrolled;
                if scrolled {
                    self.set_read_view(g, None);
                }
                let (mut new, first) = got?;
                let archive = history.archive.take();
                drop(history);
                nav.verify_view(d, g)?;
                // The badge counted a message the screen did not show yet (a photo still
                // loading, as on 2026-12-18 02:06). The chat is read again by itself; a
                // warning alone left that message unread for good (AA-196).
                let found = sequence::counted(&new);
                if let Some((tries, missing)) = schedule::short_read(db, g, expected, found, first)? {
                    if tries == 0 {
                        notice(db, g, None, &at, "INFO", &format!("{g}：企业微信角标显示 {expected} 条未读，按已读位置只读到 {found} 条，还差 {missing} 条，稍后自动再读"))?
                    }
                }
                d.window.finish_navigation().map_err(|e| Error::Navigation(e.into()))?;
                let recovered = material::recover(db, g, &visible, st, &at, time)?;
                new.retain(|m| !recovered.contains(&m.id()));
                let mut material = material::NativeMaterial {
                    desktop: d,
                    nav,
                    g,
                    st,
                    source: &new,
                    evidence: Some((&frame, archive)),
                    model: None,
                };
                let replay = reader_data::ingest(
                    db,
                    &mut self.teachers,
                    st,
                    g,
                    &as_records(&new),
                    first,
                    &at,
                    time,
                    &mut material,
                    &mut changes,
                )?;
                schedule::settle_owed(db, g, changes.owed.as_ref(), &at)?;
                reader_data::apply_changes(db, g, &changes, &at, time)?;
                let mut shown = material::NativeMaterial {
                    desktop: d,
                    nav,
                    g,
                    st,
                    source: &visible,
                    evidence: None,
                    model: None,
                };
                reader_data::refresh_reloaded(
                    db,
                    g,
                    &changes,
                    &records,
                    &mut shown,
                    &at,
                    time,
                )?;
                (new, first, replay)
            };
            let accepted = if first { &new } else { &visible };
            let migrate = truthy(&saved)
                && (!truthy(&saved["cursor_state"]) || version < state::PARSER_VERSION);
            if !new.is_empty() || first || migrate {
                reader_data::save_boundary(
                    db,
                    g,
                    &as_records(accepted),
                    &at,
                    &sig,
                    if !new.is_empty() || first {
                        replay
                    } else {
                        truthy(&saved["resynced"])
                    },
                )?
            } else if saved["signature"] == sig
                && saved.get("preview").is_none()
                && let Some(last) = accepted.iter().rev().find(|m| m.side != "center")
            {
                let current = reader_data::latest_on_screen(db, g)?;
                if reader_data::boundary_matches(db, g, &saved, current)?
                    && saved["tail"]
                        .as_array()
                        .and_then(|t| t.iter().find(|r| r["side"] != "center"))
                        .is_some_and(|r| {
                            r["side"] == last.side
                                && r["kind"] == last.kind
                                && r["sender"] == last.name()
                                && r["fingerprint"] == last.fingerprint
                        })
                {
                    saved["preview"] = last.text.chars().take(40).collect::<String>().into();
                    put(db, &key_boundary, &saved)?
                }
            }
            if !truthy(&group["initialized"]) && !first {
                db.execute("UPDATE groups SET initialized=1 WHERE name=?", [g])?;
            }
        }
        d.window.finish_navigation().map_err(|e| Error::Navigation(e.into()))?;
        if truthy(&unread) {
            db.execute("DELETE FROM kv WHERE key=?", [key])?;
        }
        cancelled(stop)?;
        let thumbs = st.home.join("thumbs");
        std::fs::create_dir_all(&thumbs).map_err(|e| Error::Input(e.to_string()))?;
        photo_intake::fetch_originals(db, d, nav, g, &st.home, &thumbs)?;
        photo_intake::late::after_reading(
            db,
            st,
            g,
            &thumbs,
            &mut photo_intake::LocalPhotos { nav, desktop: d },
        )?;
        cancelled(stop)?;
        records::intake::open_records(db, d, nav, g, &st.home, &thumbs, stop)?;
        if !scrolled {
            self.set_read_view(g, Some(sig));
            if confirmed_pair {
                self.scheduling.animation =
                    super::navigation::reactions::ReactionView::from_read(g, &frame);
            }
        }
        Ok(true)
    }
    pub fn fill_context(
        &mut self,
        db: &mut Connection,
        d: &mut DesktopWindow,
        nav: &mut NativeNavigation,
        st: &Settings,
        q: &Value,
        stop: &AtomicBool,
    ) -> Result<bool> {
        nav.chat_minimum = Some(st.min_chat_size());
        let g = s(q, "group_name");
        let student = s(q, "student");
        let id = q["id"].as_i64();
        activity(
            db,
            g,
            id,
            &format!("{g}：往前翻聊天记录，为 {student} 找题面"),
        )?;
        self.set_read_view(g, None);
        select_unread(db, g, None, || nav.select_for_read(d, g))?;
        self.scheduling.current = g.into();
        let (mut page, _) = nav.latest_for_read(d, g)?;
        let since =
            (Local::now() - TimeDelta::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, false);
        let mut scanned = Vec::new();
        let mut found: Vec<Bubble> = vec![];
        let mut after = false;
        let mut scrolled = false;
        let steps = context::steps(db, q)?;
        for (i, step) in steps.into_iter().enumerate() {
            cancelled(stop)?;
            if i > 0 {
                scrolled = true;
                page = match nav.older_for_read(d, g, &mut page, step.notches) {
                    Ok(Some(older)) => older,
                    Ok(None) => break,
                    Err(e) if matches!(&e, Error::Viewport(s) if s == super::navigation::PAGE_GAP) => {
                        cancelled(stop)?;
                        let when = self.scheduling.before_context_retry(db, st, q)?;
                        context::record_failure(
                            db, q, &e, when,
                            context::Failure::Disconnected(step.turn, step.notches),
                        )?;
                        return Ok(false);
                    }
                    Err(e) => return Err(e),
                };
            }
            let messages = wrap(nav.page_messages(d, g, &page, 0)?, i);
            found = context_page(db, g, student, &since, &mut scanned, messages)?;
            if step.done(&mut after, &found) {
                break;
            }
        }
        if scrolled {
            nav.latest_for_read(d, g)?;
        }
        nav.capture(d, g)?;
        d.window.finish_navigation().map_err(|e| Error::Navigation(e.into()))?;
        let mut mt = material::NativeMaterial {
            desktop: d,
            nav,
            g,
            st,
            source: &found,
            evidence: None,
            model: None,
        };
        match context::complete(
            db,
            q,
            &found,
            &mut mt,
            Path::new(st.values["wecom_cache_root"].as_str().unwrap_or_default()),
            stop,
        ) {
            Err(e @ (Error::Navigation(_) | Error::Input(_))) => {
                cancelled(stop)?;
                let when = self.scheduling.before_context_retry(db, st, q)?;
                context::record_failure(db, q, &e, when, context::Failure::Material)?;
                Ok(false)
            }
            other => other,
        }
    }
}

fn context_page(
    db: &Connection, group: &str, student: &str, since: &str,
    scanned: &mut Vec<(String, Bubble)>, page: Vec<Bubble>,
) -> Result<Vec<Bubble>> {
    let evidence: Vec<_> = page.iter().filter(|m| m.extra["sender_alias"].is_string())
        .map(|m| m.message.record()).collect();
    roles::remember_aliases(db, group, &evidence)?;
    for m in page {
        if !m.cut && m.side == "left" && matches!(m.kind, "image" | "text") {
            scanned.push((roles::canonical(db, group, m.name(), m.name_cut())?, m));
        }
    }
    // Evidence on a later page can identify a photo already seen on the way back.
    let names = roles::history_names(db, group, student)?;
    let known = rows(
        db,
        "SELECT m.kind,m.side,m.fingerprint FROM messages m JOIN questions q ON q.id=m.question_id WHERE q.group_name=? AND q.student IN (SELECT value FROM json_each(?)) AND q.created_at>=?",
        params![group, json!(names).to_string(), since],
    )?;
    let mut found: Vec<Bubble> = Vec::new();
    for (_, m) in scanned.iter().filter(|(sender, _)| names.contains(sender)) {
        let row = m.record();
        if !known.iter().any(|r| receipts::same(&row, r))
            && !found.iter().any(|b| receipts::same(&row, &b.record()))
        {
            found.push(m.clone());
        }
    }
    Ok(found)
}

#[cfg(test)]
#[test]
fn fs_read_048_alias_context_pages() {
    let store = crate::store::Store::open(Path::new(":memory:")).unwrap();
    let db = store.connection();
    let message = |name: &str, text: &str, alias: Option<&str>| ChatMessage {
        side: "left", sender: name.into(), kind: "text", text: text.into(),
        fingerprint: text.into(), bounds: [0; 4], thumb: None, cut: false, sender_cut: false,
        extra: json!({"sender_alias":alias}),
    };
    let first = wrap(vec![
        message("甲", "甲先问上段的转折。", None),
        message("乙", "乙问另一本练习。", None),
        message("甲Q", "再看末段的动词。", None),
    ], 0);
    let mut scanned = Vec::new();
    assert!(context_page(db, "合成群", "甲C", "", &mut scanned, first).unwrap().is_empty());
    let mut photo = message("甲💭", "", Some("甲Q"));
    photo.kind = "image";
    photo.fingerprint = "f".repeat(64);
    let next = wrap(vec![message("甲💭", "同一篇合成材料。", Some("甲C")),
        photo, message("甲💭", "请看印好的题目。", Some("甲"))], 1);
    let found = context_page(db, "合成群", "甲C", "", &mut scanned, next).unwrap();
    assert_eq!(found.iter().map(|m| m.name()).collect::<Vec<_>>(), ["甲","甲Q","甲💭","甲💭","甲💭"]);
    assert!(found.iter().any(|m| m.kind == "image"));
}
