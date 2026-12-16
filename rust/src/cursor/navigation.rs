//! Title-checked group selection and bounded, reversible scrolling of the main conversation.
mod diagnostics;
mod history_crop;
pub(crate) mod reactions;
mod repaint;
#[cfg(test)]
pub(super) use repaint::RETRY as REPAINT_RETRY;
pub(super) const PAGE_GAP: &str = "CHAT_PAGE_DISCONTINUITY";
mod shift;
mod tall;
use super::{
    chat::{self, ParsedChat},
    controls::{self, Layout, Point},
    delivery::{Error, Result},
    desktop::{DesktopWindow, Navigation, read_view},
    fingerprint::norm_name,
    receipts::{self, ChatPage, Pages},
    sidebar,
    wecom::Frame,
};
use answer_vision::{cache::OriginalMatcher, detector::PageOcr};
use chrono::Local;
use image::RgbImage;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
pub use shift::content_shift;
pub(crate) use shift::history_content_shift;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, MutexGuard},
    time::Duration,
};

fn viewport(s: &str) -> Error {
    Error::Viewport(s.into())
}
fn err(s: &str) -> Error {
    Error::Navigation(s.into())
}
fn wait(ms: u64) {
    if ms > 0 {
        std::thread::sleep(Duration::from_millis(ms))
    }
}
fn lock(d: &DesktopWindow) -> Result<MutexGuard<'_, PageOcr>> {
    d.ocr.lock().map_err(|_| err("本地识图线程已退出"))
}
fn grab(d: &mut DesktopWindow) -> Result<Frame> {
    d.window.capture().map_err(err)
}
fn click(d: &mut DesktopWindow, f: &Frame, p: Point) -> Result<()> {
    d.window.click(f, p, false).map_err(err)
}
/// One step of finding a group: the label, the chat title read there and the sidebar column
/// (search box, chat list or search results), kept in case the group is not found (AA-052).
type Step = (&'static str, String, RgbImage);
fn step(trail: &mut Vec<Step>, label: &'static str, f: &Frame, v: &super::desktop::VerifiedView) {
    let side = controls::Rect {
        left: 0,
        top: 0,
        right: v.layout.sidebar.right,
        bottom: f.pixels.height as i32,
    };
    if side.right > 0
        && let Ok(image) = chat::frame_crop(&f.pixels, side)
    {
        trail.push((label, v.title.clone(), image));
    }
}
fn view(d: &DesktopWindow, f: &Frame) -> Result<super::desktop::VerifiedView> {
    read_view(&f.pixels, &mut *lock(d)?)
}
fn points(
    d: &DesktopWindow,
    f: &Frame,
    s: controls::Rect,
    g: &str,
    unambig: bool,
    full: bool,
) -> Result<Vec<Point>> {
    sidebar::list_matches(&f.pixels, s, &mut *lock(d)?, g, &d.groups, unambig, full)
}
fn scale(l: &Layout) -> f64 {
    (l.chat.top as f64 / 100.).clamp(1., 3.)
}
pub struct Screen {
    pub frame: Frame,
    pub layout: Layout,
    bitmap: Arc<RgbImage>,
    plain: Option<ParsedChat>,
    pub(crate) reactions: Option<[controls::Rect; 2]>,
    label_group: Option<(PathBuf, String)>,
}
impl Screen {
    pub fn signature(&self) -> String {
        use blake2::{Blake2b, Digest, digest::consts::U16};
        format!("{:x}", Blake2b::<U16>::digest(self.bitmap.as_raw()))
    }
    pub fn chat_image(&self) -> &RgbImage {
        &self.bitmap
    }
    pub fn plain_messages<'a>(&'a mut self, desktop: &DesktopWindow) -> Result<&'a ParsedChat> {
        self.parse_plain(desktop)
    }
    fn same(&self, other: &Self) -> bool {
        self.layout.chat == other.layout.chat && self.bitmap == other.bitmap
    }
    fn parse_plain<'a>(&'a mut self, d: &DesktopWindow) -> Result<&'a ParsedChat> {
        if self.plain.is_none() {
            self.plain = Some(chat::parse_group(
                &self.frame.pixels,
                &self.layout,
                &mut *lock(d)?,
                None,
                0,
                self.label_group
                    .as_ref()
                    .map(|(p, g)| (p.as_path(), g.as_str())),
            )?);
        }
        Ok(self.plain.as_ref().unwrap())
    }
    fn complete(&mut self, d: &DesktopWindow) -> Result<Vec<Value>> {
        Ok(self
            .parse_plain(d)?
            .messages
            .iter()
            .filter(|m| !m.cut && m.kind != "name")
            .map(|m| m.record())
            .collect())
    }
}
pub struct NativeNavigation {
    pub read_cursor_mode: String,
    pub cache_root: PathBuf,
    pub lookback_hours: i64,
    pub matcher: Arc<OriginalMatcher>,
    pub db_path: Option<PathBuf>,
    pub heartbeat: Option<Box<dyn FnMut() + Send>>,
    pub ack_text: String,
    pub chat_minimum: Option<(u32, u32)>,
    last_verified: Option<(String, Layout, Arc<RgbImage>)>,
    notch: HashMap<String, (f64, bool)>,
    tall_failures: HashMap<(String, String), u8>,
    not_found_cases: HashMap<String, Vec<std::time::Instant>>,
    /// The first chat screen examined since a send was last clicked, and its group.
    after_send: Option<(String, Arc<RgbImage>)>,
}
impl NativeNavigation {
    pub fn new(mode: String, root: PathBuf, hours: i64, db: Option<PathBuf>) -> Self {
        Self {
            read_cursor_mode: mode,
            cache_root: root,
            lookback_hours: hours,
            matcher: Arc::new(OriginalMatcher::default()),
            db_path: db,
            heartbeat: None,
            ack_text: "收到".into(),
            chat_minimum: None,
            last_verified: None,
            notch: HashMap::new(),
            tall_failures: HashMap::new(),
            not_found_cases: HashMap::new(),
            after_send: None,
        }
    }
    fn beat(&mut self) {
        if let Some(f) = self.heartbeat.as_mut() {
            f();
        }
    }
    // Advance after a real result, never from a timer while lookup/OCR is stuck.
    pub(super) fn photo_progress(&mut self, text: &str, retained: bool) {
        if retained || !text.trim().is_empty() {
            self.beat();
        }
    }
    pub fn messages(
        &self,
        d: &DesktopWindow,
        s: &Screen,
        previous_cursor: u8,
    ) -> Result<ParsedChat> {
        let mut check = |thumb: &RgbImage| {
            self.matcher.matches_cached_photo(
                thumb,
                &self.cache_root,
                Local::now(),
                self.lookback_hours,
            )
        };
        chat::parse_group(
            &s.frame.pixels,
            &s.layout,
            &mut *lock(d)?,
            Some(&mut check),
            previous_cursor,
            s.label_group
                .as_ref()
                .map(|(p, g)| (p.as_path(), g.as_str())),
        )
    }
    pub fn capture(&mut self, d: &mut DesktopWindow, group: &str) -> Result<Screen> {
        let frame = grab(d)?;
        let v = view(d, &frame)?;
        if !controls::title_matches(&v.title, group, &d.groups) {
            let shown = if v.title.is_empty() {
                "（标题未识别）".into()
            } else {
                v.title.chars().take(24).collect::<String>()
            };
            self.record_failure(d, group, "group_changed", None);
            return Err(viewport(&format!("GROUP_CHANGED_WHILE_READING:{shown}")));
        }
        let bitmap = Arc::new(chat::frame_crop(&frame.pixels, v.layout.chat)?);
        if let (Some(minimum), Some(path)) = (self.chat_minimum, &self.db_path) {
            let result = (|| -> Result<()> {
                let db =
                    Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
                db.busy_timeout(Duration::from_millis(100))?;
                let at = Local::now();
                super::window_size::observe(
                    &db,
                    bitmap.dimensions(),
                    minimum,
                    &at.to_rfc3339(),
                    at.timestamp_millis() as f64 / 1000.,
                )
            })();
            if let Err(e) = result {
                eprintln!("记录聊天区尺寸提醒失败：{e}");
            }
        }
        self.last_verified = Some((group.to_owned(), v.layout, bitmap.clone()));
        Ok(Screen {
            frame,
            layout: v.layout,
            bitmap,
            plain: None,
            reactions: None,
            label_group: self.db_path.as_ref().map(|p| (p.clone(), group.to_owned())),
        })
    }
    pub fn select_group(&mut self, d: &mut DesktopWindow, g: &str) -> Result<()> {
        let path = self.db_path.clone();
        super::reader::select_with_pending(path.as_deref(), g, || self.select_for_read(d, g))
    }
    pub(super) fn select_for_read(&mut self, d: &mut DesktopWindow, g: &str) -> Result<()> {
        let mut frame = grab(d)?;
        let mut v = match view(d, &frame) {
            Ok(v) => v,
            Err(e) if e.to_string() == "COMPOSER_NOT_FOUND" && d.groups.iter().any(|k| k == g) => {
                let Some((side, search)) = sidebar::empty_chat(&frame.pixels, &mut *lock(d)?)?
                else {
                    return Err(e);
                };
                let counts = sidebar::badge_counts(&frame.pixels, side, &d.groups, &mut *lock(d)?)?;
                let mut choices = points(d, &frame, side, g, true, false)?;
                if choices.len() != 1 {
                    if g.chars().any(|c| c < ' ') {
                        return Err(err("会话名称无法确认"));
                    }
                    click(d, &frame, search)?;
                    d.window.type_text(g).map_err(err)?;
                    wait(1500);
                    let result = grab(d)?;
                    let h = side.bottom;
                    let x = side.right;
                    if result.window != frame.window
                        || result.pixels.width != frame.pixels.width
                        || result.pixels.height != frame.pixels.height
                    {
                        return Err(viewport("查找群时企业微信窗口发生变化"));
                    }
                    let pane =
                        sidebar::rect(x + 4, h / 12, frame.pixels.width as i32 - 4, h - h / 12);
                    if chat::frame_crop(&result.pixels, pane)?
                        != chat::frame_crop(&frame.pixels, pane)?
                    {
                        return Err(viewport("查找群时会话区域发生变化"));
                    }
                    let y = search.1 as i32;
                    let typed = sidebar::ocr_rows(
                        &result.pixels,
                        sidebar::rect(x / 5, (y - 22).max(0), x, (y + 23).min(h)),
                        &mut *lock(d)?,
                    )?
                    .into_iter()
                    .map(|r| r.1)
                    .collect::<String>();
                    if !norm_name(&typed).contains(&norm_name(g))
                        && !controls::name_matches(&typed, g, true, 2)
                    {
                        d.window.key("escape", 1).map_err(err)?;
                        return Err(err("搜索框内没有确认目标群名"));
                    }
                    choices = points(d, &result, side, g, false, true)?;
                    if choices.len() != 1 {
                        d.window.key("escape", 1).map_err(err)?;
                        return Err(err(&format!("空白会话列表中无法确认目标群：{g}")));
                    }
                    frame = result;
                }
                let mut select = || {
                    click(d, &frame, choices[0])?;
                    wait(600);
                    let opened = grab(d)?;
                    if !controls::title_matches(&view(d, &opened)?.title, g, &d.groups) {
                        return Err(viewport("打开空白会话页后目标群标题未确认"));
                    }
                    Ok(())
                };
                if let (Some(path), Some(&Some(count))) = (&self.db_path, counts.get(g))
                    && count > 0
                {
                    let mut db = Connection::open(path)?;
                    super::reader::select_unread(&mut db, g, Some(count), select)?;
                    return Ok(());
                }
                return select();
            }
            Err(e) => return Err(e),
        };
        if controls::title_matches(&v.title, g, &d.groups) {
            return Ok(());
        }
        if d.window.retrying_group(g)? {
            // Recovery belongs to intake only. Each batch can be interrupted
            // by takeover. Discard all coordinates after moving the list.
            for _ in 0..2 {
                let side = v.layout.sidebar;
                let Some(p) =
                    sidebar::recovery_point(&frame.pixels, side, g, &d.groups, &mut *lock(d)?)?
                else {
                    break;
                };
                let list = sidebar::rect(side.right / 3, 70, side.right, side.bottom);
                let before = chat::frame_crop(&frame.pixels, list)?;
                let moved = d.window.scroll_batch(&frame, p, 8, true).map_err(err)?;
                let fresh = grab(d)?;
                let shown = view(d, &fresh)?;
                if fresh.window != frame.window
                    || shown.layout.sidebar != side
                    || shown.title != v.title
                    || fresh.pixels.width != frame.pixels.width
                    || fresh.pixels.height != frame.pixels.height
                {
                    return Err(viewport("会话列表恢复时画面变化，重新核对目标群"));
                }
                frame = fresh;
                v = shown;
                // This row may have been offscreen when the scheduler
                // scanned. Persist the newly visible badge before any click.
                let counts = sidebar::badge_counts(&frame.pixels, side, &d.groups, &mut *lock(d)?)?;
                if let (Some(path), Some(&Some(count))) = (&self.db_path, counts.get(g))
                    && count > 0
                {
                    let mut db = Connection::open_with_flags(
                        path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
                    )?;
                    super::reader::Reader::note_unread(
                        &mut db, g, count, Local::now().timestamp_millis() as f64 / 1000.,
                    )?;
                    break;
                }
                if !moved || chat::frame_crop(&frame.pixels, list)? == before {
                    break;
                }
            }
        }
        let mut trail: Vec<Step> = vec![];
        step(&mut trail, "start", &frame, &v);
        // The open conversation is not `g`, so its row is passed over; and a click or a new
        // message reorders the list, so the rows are read again before each click (AA-060).
        let mut clicked: Vec<Point> = vec![];
        for _ in 0..4 {
            let side = v.layout.sidebar;
            let found = match points(d, &frame, side, g, false, false) {
                Ok(found) => found,
                Err(e) if clicked.is_empty() => return Err(e),
                Err(_) => break,
            };
            let Some(p) = sidebar::next_row(&frame.pixels, side, &found, &clicked) else {
                break;
            };
            clicked.push(p);
            click(d, &frame, p)?;
            wait(600);
            frame = grab(d)?;
            v = view(d, &frame)?;
            step(&mut trail, "sidebar_click", &frame, &v);
            if controls::title_matches(&v.title, g, &d.groups) {
                return Ok(());
            }
        }
        let search = sidebar::search_point(&frame.pixels, v.layout.sidebar, &mut *lock(d)?)?;
        click(d, &frame, search)?;
        d.window.type_text(g).map_err(err)?;
        wait(1500);
        frame = grab(d)?;
        v = view(d, &frame)?;
        step(&mut trail, "search", &frame, &v);
        let found = points(d, &frame, v.layout.sidebar, g, false, false)?;
        if let Some(p) = sidebar::next_row(&frame.pixels, v.layout.sidebar, &found, &[]) {
            click(d, &frame, p)?;
            wait(1000);
            frame = grab(d)?;
            v = view(d, &frame)?;
            step(&mut trail, "search_click", &frame, &v);
            if controls::title_matches(&v.title, g, &d.groups) {
                return Ok(());
            }
        }
        d.window.key("escape", 1).map_err(err)?;
        if let Some(query) = sidebar::numbered_group_query(g, &d.groups) {
            frame = grab(d)?;
            v = view(d, &frame)?;
            if controls::title_matches(&v.title, g, &d.groups) {
                return Ok(());
            }
            let side = v.layout.sidebar;
            let search = sidebar::search_point(&frame.pixels, side, &mut *lock(d)?)?;
            click(d, &frame, search)?;
            d.window.type_text(&query).map_err(err)?;
            wait(900);
            let searched = grab(d)?;
            if let Ok(shown) = view(d, &searched) {
                step(&mut trail, "numbered_search", &searched, &shown);
            }
            if searched.window == frame.window
                && searched.pixels.width == frame.pixels.width
                && searched.pixels.height == frame.pixels.height
            {
                let y = search.1 as i32;
                let typed = sidebar::ocr_rows(
                    &searched.pixels,
                    sidebar::rect(side.right / 5, (y - 22).max(0), side.right, (y + 23).min(side.bottom)),
                    &mut *lock(d)?,
                )?.into_iter().map(|r| r.1).collect::<String>();
                if norm_name(&typed).contains(&query)
                    && let [point] = points(d, &searched, side, g, false, true)?.as_slice()
                {
                    click(d, &searched, *point)?;
                    wait(600);
                    frame = grab(d)?;
                    v = view(d, &frame)?;
                    step(&mut trail, "numbered_click", &frame, &v);
                    if controls::title_matches(&v.title, g, &d.groups) {
                        return Ok(());
                    }
                }
            }
            d.window.key("escape", 1).map_err(err)?;
        }
        d.window.allow_read_step().map_err(err)?;
        self.record_not_found(g, &trail, &v.title);
        Err(err(&format!(
            "GROUP_NOT_FOUND:{g}（标题读到“{}”）",
            if v.title.is_empty() {
                "未识别".to_owned()
            } else {
                v.title.chars().take(24).collect()
            }
        )))
    }
    fn scroll(&mut self, d: &mut DesktopWindow, s: &Screen, notches: i32) -> Result<bool> {
        self.scroll_batch(d, s, notches, false)
    }
    fn scroll_batch(
        &mut self, d: &mut DesktopWindow, s: &Screen, notches: i32, stop_on_failure: bool,
    ) -> Result<bool> {
        let b = s.layout.chat;
        d.window
            .scroll_batch(
                &s.frame,
                (
                    ((b.left + b.right) / 2) as f64,
                    ((b.top + b.bottom) / 2) as f64,
                ),
                notches,
                stop_on_failure,
            )
            .map_err(err)
    }
    fn continuous(
        &self,
        d: &DesktopWindow,
        old: &mut Screen,
        new: &mut Screen,
        append: bool,
    ) -> Result<bool> {
        if old.layout.chat != new.layout.chat {
            return Ok(false);
        }
        if old.same(new) {
            return Ok(true);
        }
        let (a, b) = (old.complete(d)?, new.complete(d)?);
        if receipts::overlap(&a, &b, true, true) > 0 {
            return Ok(true);
        }
        let n = if append {
            receipts::overlap(&a, &b, false, true)
        } else {
            0
        };
        Ok(n > 0 && n < b.len())
    }
    pub fn verify_view(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
        old: &mut Screen,
    ) -> Result<Screen> {
        self.verify_page(d, g, old, None)
    }
    fn verify_page(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
        old: &mut Screen,
        repaint: Option<&mut bool>,
    ) -> Result<Screen> {
        let mut new = self.capture_page(d, g, repaint)?;
        if self.read_cursor_mode == "active" && !self.continuous(d, old, &mut new, true)? {
            self.record_failure(d, g, "viewport_changed", None);
            return Err(viewport("CHAT_MOVED_WHILE_READING"));
        }
        Ok(new)
    }
    pub fn latest(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
        delivery: bool,
    ) -> Result<(Screen, BottomEvidence)> {
        self.find_latest(d, g, delivery, false, None)?
            .ok_or_else(|| viewport("未完成窗口定位"))
    }
    pub(crate) fn latest_for_read(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
    ) -> Result<(Screen, BottomEvidence)> {
        self.find_latest(d, g, false, true, None)?
            .ok_or_else(|| viewport("未完成窗口定位"))
    }
    /// Only the first intake page can give up its turn. Restore, context
    /// lookup and delivery readback retain exclusive use of the window.
    pub(super) fn begin_read(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
        due: &mut dyn FnMut() -> Result<bool>,
    ) -> Result<Option<(Screen, BottomEvidence)>> {
        self.find_latest(d, g, false, true, Some(due))
    }
    fn find_latest(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
        delivery: bool,
        intake: bool,
        mut due: Option<&mut dyn FnMut() -> Result<bool>>,
    ) -> Result<Option<(Screen, BottomEvidence)>> {
        let mut f = self.capture(d, g)?;
        let inspect_reactions = intake && self.read_cursor_mode == "shadow";
        let mut repainted = intake.then_some(false);
        let active = self.read_cursor_mode == "active";
        let mut rounds = 0;
        let mut timeouts = 0;
        let mut last_evidence = None;
        for _ in 0..if active { 3 } else { 1 } {
            let (mut same, mut stable, mut sent) = (false, false, false);
            for _ in 0..25 {
                self.beat();
                sent = self.scroll_batch(d, &f, -60, intake)?;
                timeouts = if sent { 0 } else { timeouts + 1 };
                rounds += 1;
                wait(350);
                let mut next = self.capture_page(d, g, repainted.as_mut())?;
                let same_window = f.frame.window == next.frame.window;
                same = same_window && f.same(&next);
                stable = same
                    || same_window
                        && (active || delivery)
                        && self.continuous(d, &mut f, &mut next, false)?;
                if !stable && inspect_reactions && sent && same_window
                    && f.layout.chat == next.layout.chat && f.layout.composer == next.layout.composer
                    && let Some(changes) = reactions::candidate(&f.bitmap, &next.bitmap, f.layout.chat)
                    && f.parse_plain(d).is_ok() && next.parse_plain(d).is_ok()
                    && let (Some(a), Some(b)) = (&f.plain, &next.plain)
                    && let Some(pair) = reactions::verified_motion(changes, &f.bitmap, &next.bitmap, a, b)
                {
                    next.reactions = Some(pair);
                    stable = true;
                }
                f = next;
                if timeouts >= 2 {
                    require_wheel(active || intake, sent)?;
                }
                if stable && sent || timeouts >= 2 {
                    break;
                }
                if yield_initial_read(stable, sent, rounds, &mut due)? {
                    return Ok(None);
                }
            }
            let (mut jump, mut gap) = (false, None);
            if stable && (self.read_cursor_mode != "legacy" || delivery && !same) {
                let (composer, unit) = (f.layout.composer.top, scale(&f.layout));
                if let Ok(chat) = f.parse_plain(d) {
                    jump = chat.jump;
                    gap = chat.bottom_gap(composer, unit);
                }
            }
            let ev = BottomEvidence {
                confirmed: sent && stable && !jump && gap.is_some_and(|n| (10..=60).contains(&n)),
                stable: stable && sent,
                jump,
                gap,
                rounds,
            };
            if inspect_reactions && same && ev.confirmed && let Some(parsed) = &f.plain {
                f.reactions = reactions::still(&f.bitmap, f.layout.chat, parsed);
            }
            if delivery && !same && !ev.confirmed {
                return Err(viewport("发送回读未确认最新位置，稍后重查"));
            }
            if ev.confirmed || !active {
                return Ok(Some((f, ev)));
            }
            last_evidence = Some(ev);
        }
        self.record_failure(d, g, "bottom_unconfirmed", last_evidence);
        Err(viewport("最新位置未确认，保留已读位置等待重试"))
    }
    fn per_notch(&self, g: &str, l: &Layout) -> f64 {
        self.notch.get(g).map(|k| k.0).unwrap_or(108. * scale(l))
    }
    fn observe_shift(&mut self, g: &str, old: &Screen, new: &Screen, notches: i32) -> Option<i32> {
        let shift = content_shift(&old.bitmap, old.layout.chat, &new.bitmap, new.layout.chat);
        let measured = shift.is_some_and(|v| v > 0);
        if measured || shift == Some(-1) {
            let px = if measured {
                shift.unwrap()
            } else {
                old.layout.chat.bottom - old.layout.chat.top
            } as f64
                / notches as f64;
            self.notch
                .entry(g.to_string())
                .and_modify(|entry| {
                    if measured && !entry.1 {
                        *entry = (px, true);
                    } else if measured || !entry.1 {
                        entry.0 = entry.0.max(px);
                    }
                })
                .or_insert((px, measured));
        }
        shift
    }
    pub fn older(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
        old: &mut Screen,
        page_notches: i32,
    ) -> Result<Option<Screen>> {
        self.history_page(|nav| nav.read_older(d, g, old, page_notches, None))
    }
    pub(crate) fn older_for_read(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
        old: &mut Screen,
        page_notches: i32,
    ) -> Result<Option<Screen>> {
        self.history_page(|nav| nav.read_older(d, g, old, page_notches, Some(false)))
    }
    // Only a completed window operation is a liveness signal. A stalled
    // capture or OCR must still be caught by the normal supervisor timeout.
    fn history_page<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let page = read(self)?;
        if page.is_some() {
            self.beat();
        }
        Ok(page)
    }
    fn read_older(
        &mut self,
        d: &mut DesktopWindow,
        g: &str,
        old: &mut Screen,
        page_notches: i32,
        mut repainted: Option<bool>,
    ) -> Result<Option<Screen>> {
        let page_notches = page_notches.max(1);
        let active = self.read_cursor_mode == "active";
        let base = self.verify_page(d, g, old, repainted.as_mut())?;
        let height = base.layout.chat.bottom - base.layout.chat.top;
        let known = self.notch.get(g).map(|n| n.0);
        let mut notches = if known.is_none_or(|p| p * page_notches as f64 <= height as f64 * 0.8) {
            page_notches
        } else {
            ((height as f64 * 0.6 / known.unwrap()) as i32).clamp(1, page_notches)
        };
        let mut room = None;
        let notch = self.per_notch(g, &old.layout);
        let parsed = old.parse_plain(d)?;
        let b = parsed.chat;
        if let Some(m) = parsed.messages.first() {
            if m.bounds[1] <= b.top + 2 && m.bounds[3] < b.bottom - 3 {
                let space =
                    b.bottom - 20.max(((b.bottom - b.top) as f64 * 0.06) as i32) - m.bounds[3];
                if space as f64 >= notch {
                    room = Some(space);
                    notches = notches.min((space as f64 / notch).floor() as i32).max(1);
                }
            }
        }
        let sent = self.scroll(d, &base, notches)?;
        let mut unsettled = None;
        for ms in [0, 800, 1500] {
            wait(ms);
            let mut page = self.capture_page(d, g, repainted.as_mut())?;
            if base.same(&page) {
                continue;
            }
            if repainted.is_some() && !sent && !measured_motion(&base, &page) {
                // A changed pixel can be an animation. Keep sampling until
                // movement is measurable, or retry with the same read position.
                continue;
            }
            if !active {
                let shift = self.observe_shift(g, &base, &page, notches);
                let back = if shift == Some(-1) && notches > 1 {
                    notches - (notches / 2).max(1)
                } else if let (Some(s), Some(r)) = (shift, room) {
                    if s > r + 4 {
                        (notches - 1).min(
                            ((s - r) as f64
                                / (self.per_notch(g, &page.layout) as i32).max(1) as f64)
                                .ceil() as i32,
                        )
                    } else {
                        0
                    }
                } else {
                    0
                };
                if back > 0 {
                    let corrected = self.scroll(d, &page, -back)?;
                    require_wheel(repainted.is_some(), corrected)?;
                    wait(400);
                    page = self.capture_page(d, g, repainted.as_mut())?;
                    self.observe_shift(g, &base, &page, notches - back);
                }
                return Ok(Some(page));
            }
            if self.continuous(d, old, &mut page, false)? {
                continue;
            }
            if self.continuous(d, old, &mut page, true)? {
                unsettled = Some("CHAT_PAGE_NOT_SETTLED");
                continue;
            }
            let (older, newer) = (page.complete(d)?, old.complete(d)?);
            let n = receipts::overlap(&older, &newer, false, false);
            if n > 0
                && (older.len() > n
                    || older[older.len() - n]["box"][1].as_i64().unwrap_or(0)
                        > newer[0]["box"][1].as_i64().unwrap_or(0) + 4)
            {
                return Ok(Some(page));
            }
            self.observe_shift(g, &base, &page, notches);
            unsettled = Some(PAGE_GAP);
        }
        if let Some(s) = unsettled {
            self.record_failure(d, g, "viewport_changed", None);
            return Err(viewport(s));
        }
        require_wheel(active || repainted.is_some(), sent)?;
        Ok(None)
    }
}

fn measured_motion(old: &Screen, new: &Screen) -> bool {
    old.frame.window == new.frame.window
        && history_content_shift(&old.bitmap, old.layout.chat, &new.bitmap, new.layout.chat)
            .is_some_and(|shift| shift > 0)
}

fn yield_initial_read(
    stable: bool,
    sent: bool,
    rounds: usize,
    due: &mut Option<&mut dyn FnMut() -> Result<bool>>,
) -> Result<bool> {
    if !stable && sent && (2..25).contains(&rounds)
        && let Some(ready) = due
    {
        return ready();
    }
    Ok(false)
}

fn require_wheel(required: bool, sent: bool) -> Result<()> {
    if required && !sent {
        return Err(viewport("CHAT_SCROLL_UNAVAILABLE"));
    }
    Ok(())
}

#[derive(Copy, Clone, Debug)]
pub struct BottomEvidence {
    pub confirmed: bool,
    pub stable: bool,
    pub jump: bool,
    pub gap: Option<i32>,
    pub rounds: usize,
}
impl BottomEvidence {
    /// The plain screen omits cache-only images. For intake, measure the
    /// same stable frame again if the parser recovered its last full photo.
    pub(super) fn with_intake_photo(
        mut self,
        mode: &str,
        parsed: &ParsedChat,
        layout: &Layout,
    ) -> Self {
        if mode != "shadow"
            || self.confirmed
            || !self.stable
            || self.jump
            || parsed.jump
            || self.gap.is_some_and(|n| n <= 60)
        {
            return self;
        }
        let Some(last) = parsed.messages.last() else {
            return self;
        };
        if last.side == "left"
            && last.kind == "image"
            && !last.cut
            && !last.sender_cut
            && !last.sender.is_empty()
            && last.extra["_cached_photo"] == true
            && last.bounds[3] - last.bounds[1] >= 59
            && let Some(gap @ 10..=60) = parsed.bottom_gap(layout.composer.top, scale(layout))
        {
            self.gap = Some(gap);
            self.confirmed = true;
        }
        self
    }
}

impl ParsedChat {
    /// Measured from the lowest drawn row. A grey notice such as a recall
    /// line can be the last row of the chat; skipping it measured from the
    /// bubble above and never confirmed the bottom (AA-181).
    fn bottom_gap(&self, composer: i32, unit: f64) -> Option<i32> {
        self.messages
            .iter()
            .rev()
            .find(|m| m.kind != "name")
            .map(|m| ((composer - m.bounds[3]) as f64 / unit).round_ties_even() as i32)
    }

    fn receipt_page(&self) -> ChatPage {
        // The short-ACK fallback counts original row offsets. Omit exactly
        // the same non-message as intake, leaving real clock rows in place.
        ChatPage {
            rows: self
                .messages
                .iter()
                .filter(|m| !m.empty_code_panel())
                .map(|m| m.record())
                .collect(),
            chat: self.chat,
        }
    }
}

#[cfg(test)]
mod panel_test;
pub struct NativePages<'a> {
    navigation: &'a mut NativeNavigation,
    desktop: &'a mut DesktopWindow,
    group: String,
    frames: Vec<Screen>,
    started_older: bool,
    step: i32,
}
impl Pages for NativePages<'_> {
    fn page(&mut self, i: usize) -> Result<Option<ChatPage>> {
        self.navigation.beat();
        if self.frames.is_empty() {
            self.navigation.select_group(self.desktop, &self.group)?;
            let (bottom, e) = self.navigation.latest(self.desktop, &self.group, true)?;
            if !e.stable {
                return Err(err("尚未定位到最新消息，稍后重新核对发送边界"));
            }
            self.frames.push(bottom);
            if self.navigation.after_send.is_none() {
                self.navigation.after_send =
                    Some((self.group.clone(), self.frames[0].bitmap.clone()));
            }
        }
        while self.frames.len() <= i {
            self.started_older = true;
            let frame = self.navigation.older(
                self.desktop,
                &self.group,
                self.frames.last_mut().unwrap(),
                self.step,
            )?;
            let Some(frame) = frame else { return Ok(None) };
            self.frames.push(frame);
        }
        let f = &self.frames[i];
        let parsed = self.navigation.messages(self.desktop, f, 0)?;
        Ok(Some(parsed.receipt_page()))
    }
    fn content_shift(&mut self, newer: usize, older: usize) -> Result<Option<i32>> {
        let a = &self.frames[newer];
        let b = &self.frames[older];
        Ok(content_shift(
            &a.bitmap,
            a.layout.chat,
            &b.bitmap,
            b.layout.chat,
        ))
    }
    fn finish(&mut self) -> Result<()> {
        if self.started_older {
            self.navigation.latest(self.desktop, &self.group, false)?;
            self.started_older = false;
        }
        Ok(())
    }
}
impl Navigation for NativeNavigation {
    fn database(&self) -> Option<&std::path::Path> {
        self.db_path.as_deref()
    }
    fn open_group(&mut self, d: &mut DesktopWindow, g: &str) -> Result<()> {
        self.select_group(d, g)
    }
    fn clicked(&mut self) {
        self.after_send = None
    }
    fn pages<'a>(&'a mut self, d: &'a mut DesktopWindow, g: &str) -> Result<impl Pages + 'a> {
        let mut step = 5;
        if let Some(p) = &self.db_path {
            let db = Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let failure: Option<String> = db
                .query_row("SELECT last_error FROM groups WHERE name=?", [g], |r| {
                    r.get(0)
                })
                .optional()?
                .flatten();
            if failure.as_deref() == Some("补读未读数时两屏之间未能连上，保留读位并缩小步幅重试")
            {
                step = 1;
            }
        }
        Ok(NativePages {
            navigation: self,
            desktop: d,
            group: g.into(),
            frames: vec![],
            started_older: false,
            step,
        })
    }
}

#[test]
fn fs_read_076_history_progress_drives_the_existing_heartbeat() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let mut nav = NativeNavigation::new("shadow".into(), PathBuf::new(), 3, None);
    let time = Arc::new(AtomicUsize::new(0));
    let observed = Arc::new(AtomicUsize::new(0));
    let (clock, last) = (time.clone(), observed.clone());
    nav.heartbeat = Some(Box::new(move || {
        last.store(clock.load(Ordering::Relaxed), Ordering::Relaxed);
    }));
    for i in 1..=120 {
        let page = nav.history_page(|_| {
            time.fetch_add(6, Ordering::Relaxed);
            assert_eq!(observed.load(Ordering::Relaxed), (i - 1) * 6);
            Ok(Some(i))
        }).unwrap();
        assert_eq!(page, Some(i));
        assert_eq!(observed.load(Ordering::Relaxed), i * 6);
    }
    time.fetch_add(601, Ordering::Relaxed);
    assert!(nav.history_page::<()>(|_| Ok(None)).unwrap().is_none());
    assert!(nav.history_page::<()>(|_| Err(Error::Navigation("offline".into()))).is_err());
    assert!(time.load(Ordering::Relaxed) - observed.load(Ordering::Relaxed) > 600);
}

#[test]
fn fs_read_146_only_completed_photo_materials_advance_the_heartbeat() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let mut nav = NativeNavigation::new("shadow".into(), PathBuf::new(), 3, None);
    let ticks = Arc::new(AtomicUsize::new(0));
    let observed = ticks.clone();
    nav.heartbeat = Some(Box::new(move || {
        observed.fetch_add(1, Ordering::Relaxed);
    }));
    for i in 1..=120 {
        nav.photo_progress("  ", false);
        assert_eq!(ticks.load(Ordering::Relaxed), i - 1);
        match i % 3 {
            0 => nav.photo_progress("Recognized", false),
            1 => nav.photo_progress("", true),
            _ => nav.photo_progress("Recognized", true),
        }
        assert_eq!(ticks.load(Ordering::Relaxed), i);
    }
    nav.photo_progress("", false);
    assert_eq!(ticks.load(Ordering::Relaxed), 120);
}
