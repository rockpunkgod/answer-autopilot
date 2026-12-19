//! Native group-title verification and input actions, with the shared ONNX OCR instance.
use super::{
    controls::{self, Composer, Layout, OcrRow, Rect},
    delivery::{Error, Result},
    layout,
    pixels::Pixels,
    wecom::{Frame, Window},
};
use answer_vision::detector::PageOcr;
use image::RgbImage;
use std::sync::{Arc, Mutex};

pub struct VerifiedView {
    pub layout: Layout,
    pub title: String,
    pub composer: Composer,
}
pub fn read_view(image: &Pixels, ocr: &mut PageOcr) -> Result<VerifiedView> {
    let layout = layout::detect(image).map_err(|e| Error::Navigation(e.into()))?;
    let r = controls::title_box(&layout);
    let (w, h) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
    let mut bytes = Vec::with_capacity(w as usize * h as usize * 3);
    for y in r.top..r.bottom {
        let start = (y as usize * image.width + r.left as usize) * 3;
        bytes.extend_from_slice(&image.rgb[start..start + w as usize * 3]);
    }
    let crop = RgbImage::from_raw(w, h, bytes)
        .ok_or_else(|| Error::Navigation("标题区域无法读取".into()))?;
    let rows = ocr
        .rows(&crop, false, false)
        .map_err(|e| Error::Navigation(e.to_string()))?
        .into_iter()
        .map(|(b, text, confidence)| OcrRow {
            bounds: Rect {
                left: b[0],
                top: b[1],
                right: b[2],
                bottom: b[3],
            },
            text,
            confidence,
        })
        .collect::<Vec<_>>();
    let title = controls::read_title(&rows, &layout);
    let composer = controls::inspect_composer(image, &layout);
    Ok(VerifiedView {
        layout,
        title,
        composer,
    })
}

pub struct DesktopWindow {
    pub window: Window,
    pub ocr: Arc<Mutex<PageOcr>>,
    pub groups: Vec<String>,
    current: Option<(Frame, VerifiedView)>,
}

impl DesktopWindow {
    pub fn new(window: Window, ocr: Arc<Mutex<PageOcr>>, groups: Vec<String>) -> Self {
        Self {
            window,
            ocr,
            groups,
            current: None,
        }
    }

    pub fn inspect_current(&mut self, group: &str) -> Result<&VerifiedView> {
        self.inspect_window(group, false)
    }

    fn inspect_window(&mut self, group: &str, continuing: bool) -> Result<&VerifiedView> {
        let previous = self.current.take();
        let frame = if continuing {
            let (prior, _) = previous.as_ref().ok_or_else(|| Error::Navigation("尚未核对目标群".into()))?;
            self.window.recapture(prior)
        } else {
            self.window.capture()
        }.map_err(|e| Error::Navigation(e.into()))?;
        let mut ocr = self
            .ocr
            .lock()
            .map_err(|_| Error::Navigation("本地识图线程已退出".into()))?;
        let view = read_view(&frame.pixels, &mut ocr)?;
        if !controls::title_matches(&view.title, group, &self.groups) {
            self.current = None;
            let title: String = if view.title.is_empty() {
                "（标题未识别）".into()
            } else {
                view.title.chars().take(24).collect()
            };
            return Err(Error::Navigation(format!(
                "GROUP_CHANGED_DURING_DELIVERY:{title}"
            )));
        }
        self.current = Some((frame, view));
        Ok(&self.current.as_ref().unwrap().1)
    }

    pub fn focus_editor(&mut self) -> Result<()> {
        let (frame, view) = self
            .current
            .as_ref()
            .ok_or_else(|| Error::Navigation("尚未核对目标群".into()))?;
        self.window
            .click(frame, controls::editor_point(&view.layout), false)
            .map_err(|e| Error::Navigation(e.into()))
    }

    pub fn type_text(&mut self, text: &str) -> Result<()> {
        self.window
            .type_text(text)
            .map_err(|e| Error::Navigation(e.into()))
    }

    pub fn click_send(&mut self) -> Result<()> {
        let (frame, view) = self
            .current
            .as_ref()
            .ok_or_else(|| Error::Navigation("尚未核对目标群".into()))?;
        let send = view
            .composer
            .send
            .filter(|_| view.composer.enabled)
            .ok_or_else(|| {
                Error::Navigation("COMPOSER_SEND_NOT_READY：已记录输入，等待发送按钮可用".into())
            })?;
        self.window
            .click(frame, send, false)
            .map_err(|e| Error::Navigation(e.into()))
    }
}

pub trait Navigation {
    fn database(&self) -> Option<&std::path::Path> {
        None
    }
    fn open_group(&mut self, window: &mut DesktopWindow, group: &str) -> Result<()>;
    /// A send was just clicked in the open group.
    fn clicked(&mut self) {}
    /// Opens at the verified bottom and lazily scrolls older frames. Each page rechecks the group.
    fn pages<'a>(
        &'a mut self,
        window: &'a mut DesktopWindow,
        group: &str,
    ) -> Result<impl super::receipts::Pages + 'a>;
}

pub struct DesktopDelivery<N> {
    pub desktop: DesktopWindow,
    pub navigation: N,
    pub paused: Arc<std::sync::atomic::AtomicBool>,
    pub stopping: Arc<std::sync::atomic::AtomicBool>,
}

fn draft_end(
    area: Rect,
    rows: &[answer_vision::detector::Row],
    body: &str,
) -> Option<controls::Point> {
    let visible: String = rows.iter().map(|r| r.1.as_str()).collect();
    if visible.is_empty() || visible != body.replace(['\r', '\n', '\u{2028}'], "") {
        return None;
    }
    caret_after(area, rows)
}

/// Whether what the editor shows is `body`, or the end of it where the editor has scrolled.
/// Read back from the screen, 432 segments sent in December differed from what was sent in 39%
/// of cases, by a space or a punctuation mark, and never in more than 2% of their letters; so
/// a draft of ours is not asked to read back character for character. It has to end as `body`
/// does, and begin as it does when all of it shows: words someone added there are not ours.
fn typed_for(visible: &str, body: &str) -> bool {
    use super::fingerprint::{sequence_ratio, text_key};
    // Letter for letter: past 200 letters the usual ratio leaves out the common ones, and an
    // English paragraph with one misread letter was taken for another text.
    let similar = |a: &str, b: &str| sequence_ratio(a, b, false);
    let (seen, whole) = (text_key(visible), text_key(body));
    let (n, all) = (seen.chars().count(), whole.chars().count());
    let end = |s: &str, k: usize| s.chars().skip(s.chars().count().saturating_sub(k)).collect::<String>();
    let begin = |s: &str, k: usize| s.chars().take(k).collect::<String>();
    if n < 12.min(all) || all == 0 || end(&seen, 6) != end(&whole, 6) {
        return false;
    }
    // Longer than what was typed, it has words of someone else between ours: erasing as much as
    // was typed would take theirs and leave the beginning of ours.
    if n > all + 1 + all / 100 {
        return false;
    }
    if n * 100 >= all * 97 {
        begin(&seen, 6) == begin(&whole, 6) && similar(&seen, &whole) >= 0.97
    } else {
        n >= 40 && similar(&seen, &end(&whole, n)) >= 0.97
    }
}

/// Whether these rows are a draft of ours. Scrolled, the editor can cut its top line in half,
/// which reads as garbage; that line then does not count. Whether it has scrolled is judged with
/// the line there, so that words put in front of a whole draft are not taken for half a line.
fn ours(rows: &[answer_vision::detector::Row], body: &str) -> bool {
    use super::fingerprint::text_key;
    let below = |cut: i32| {
        rows.iter().filter(|r| r.0[1] > cut).map(|r| r.1.as_str()).collect::<Vec<_>>().join(" ")
    };
    let all = below(i32::MIN);
    let letters = |text: &str| text_key(text).chars().count();
    typed_for(&all, body)
        || rows.iter().any(|r| r.0[1] <= 3)
            && letters(&all) * 100 < letters(body) * 97
            && typed_for(&below(3), body)
}

// Only use the last complete OCR line of the draft. The crop excludes
// the toolbar, send button and lower controls. Do not guess on a cut line.
fn caret_after(area: Rect, rows: &[answer_vision::detector::Row]) -> Option<controls::Point> {
    let [left, top, right, bottom] = rows.last()?.0;
    let width = area.right - area.left;
    let height = area.bottom - area.top;
    if left < 0
        || top <= 0
        || right <= left
        || right >= width
        || bottom <= top
        || bottom >= height
        // Two boxes of one line can end a pixel apart.
        || rows.iter().any(|r| r.0[3] > bottom + (bottom - top) / 2)
    {
        return None;
    }
    let x = right + ((bottom - top) / 2).clamp(4, 20);
    if x >= width - 12 {
        return None;
    }
    Some((
        f64::from(area.left + x),
        f64::from(area.top + (top + bottom) / 2),
    ))
}

impl<N> DesktopDelivery<N> {
    fn draft_rows(&self) -> Option<(Rect, Vec<answer_vision::detector::Row>)> {
        let (frame, view) = self.desktop.current.as_ref()?;
        let mut r = view.layout.composer;
        let scale = (f64::from(view.layout.chat.top) / 100.0).clamp(1.0, 3.0);
        r.top += (34.0 * scale).round() as i32;
        r.bottom -= (38.0 * scale).round() as i32;
        let image = super::chat::frame_crop(&frame.pixels, r).ok()?;
        let rows = self
            .desktop
            .ocr
            .lock()
            .ok()?
            .rows(&image, false, false)
            .ok()?;
        Some((r, rows))
    }
}

#[test]
fn fs_delivery_049_draft_caret_requires_complete_text_and_clear_trailing_space() {
    let area = Rect {
        left: 150,
        top: 700,
        right: 750,
        bottom: 800,
    };
    let mut rows = vec![
        ([10, 4, 104, 23], String::from("First line"), 0.99),
        ([10, 30, 78, 50], String::from("末行"), 0.99),
    ];
    let body = "First line\n末行";
    assert_eq!(draft_end(area, &rows, body), Some((238., 740.)));
    assert!(draft_end(area, &rows, "Firstline末行").is_none());
    assert!(draft_end(area, &rows[1..], body).is_none());
    for last in [
        [10, 30, 78, 100],
        [10, 30, 593, 50],
        [10, -2, 55, 10],
        [10, 12, 50, 18],
    ] {
        rows[1].0 = last;
        assert!(draft_end(area, &rows, body).is_none());
    }
}

/// Ticket 903: our own draft was not recognised, and the segment waited forty minutes.
#[test]
fn fs_delivery_066_our_draft_is_recognised_as_the_screen_reads_it() {
    let body = "合成讲解第一句：这一页后半部分的印刷字同样小得看不清，第29题的题干和A到D四个选项都要再核对一遍。第二句说明，这两题先不猜答案，等确认清楚再讲。";
    // Another colon, a lost space, a comma read as a full stop.
    let read = body.replace('：', ":").replace('，', ", ").replacen('。', ".", 1);
    assert!(typed_for(body, body) && typed_for(&read, body));
    // One letter in ninety misread; the lines joined by spaces.
    assert!(typed_for(&body.replace("核对", "校对"), body));
    // A paragraph of English, with the misread letter where little else is rare around it.
    let essay = "The rain had stopped before the last bus came, and the two sisters stood at the gate and looked at the lane that led to their old school. Neither of them said a word at first. Then the older one laughed, took her hand and told her that the best days are the ones that nobody plans at all.";
    for (at, _) in essay.match_indices("the ") {
        let misread = format!("{}{}{}", &essay[..at], "tbe ", &essay[at + 4..]);
        assert!(typed_for(&misread, essay), "{at}");
    }
    // A teacher put a remark into the middle of it.
    let middle = essay.len() / 2;
    let remark = format!("{} not C as I said {}", &essay[..middle], &essay[middle..]);
    assert!(!typed_for(&remark, essay));
    // Scrolled: the editor shows only the end of a long segment.
    let long = format!("{}{body}", "前面还有很长的一段合成讲解，编辑框里放不下。".repeat(8));
    assert!(typed_for(body, &long));
    assert!(!typed_for("等确认清楚再讲。", &long), "too little to tell");
    // Words added at either end, another segment, or an unfinished one are not ours.
    for other in [format!("{body}老师补一句"), format!("老师补一句{body}"), body.chars().take(40).collect(), "另一段合成讲解，内容完全不同，也有四十个字以上，用来确认不会被当成同一段草稿。".into(), String::new()] {
        assert!(!typed_for(&other, body), "{other}");
    }
    assert!(typed_for("＠学生甲 收到", "＠学生甲 收到") && !typed_for("", ""));

    // The line the editor cuts in half reads as garbage, and does not count. Words in front of a
    // whole draft are not such a line.
    let row = |top: i32, text: &str| ([10, top, 600, top + 18], text.to_owned(), 0.9);
    let scrolled = [row(0, "一月上丿口十八丁丨丷土木亠厂冂几"), row(24, body)];
    assert!(ours(&scrolled, &long) && !typed_for(&format!("{} {body}", scrolled[0].1), &long));
    assert!(!ours(&[row(0, "老师补一句"), row(24, body)], body));
    assert!(!ours(&[row(12, "一月上丿口十八丁丨丷土木亠厂冂几"), row(36, body)], &long));
    // Two boxes of the last line that end two pixels apart: the caret goes behind the right one.
    let area = Rect { left: 150, top: 700, right: 750, bottom: 800 };
    let last = [([10, 30, 90, 52], "前半".to_owned(), 0.9), ([96, 30, 180, 50], "后半".to_owned(), 0.9)];
    assert_eq!(caret_after(area, &last), Some((340., 740.)));
}

impl<N: Navigation> super::delivery::WindowDelivery for DesktopDelivery<N> {
    fn now(&self) -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }
    fn now_iso(&self) -> String {
        chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
    }
    fn paused(&self) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        self.paused.load(Acquire)
            || self.stopping.load(Acquire)
            || self.navigation.database().is_some_and(|p| {
                let db = rusqlite::Connection::open_with_flags(
                    p,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                );
                db.map_or(true, |db| {
                    super::ledger::kv(&db, "paused")
                        .map_or(true, |v| v.as_ref().is_some_and(crate::config::truthy))
                        || crate::overview::holder(&db, self.now()).map_or(true, |h| !h.is_null())
                })
            })
    }
    fn read_boundary(
        &mut self,
        group: &str,
        _body: &str,
        db: &rusqlite::Connection,
    ) -> Result<serde_json::Value> {
        use super::receipts::Pages;
        let mut source = self.navigation.pages(&mut self.desktop, group)?;
        let page = source
            .page(0)?
            .ok_or_else(|| Error::Navigation("尚未定位到最新消息，稍后重新核对发送边界".into()))?;
        super::receipts::capture_boundary(db, group, &page)
    }
    fn recover(
        &mut self,
        group: &str,
        body: &str,
        before: &serde_json::Value,
    ) -> Result<Option<bool>> {
        use super::receipts::Pages;
        let mut source = self.navigation.pages(&mut self.desktop, group)?;
        let found = super::receipts::recover(&mut source, body, before)?;
        source.finish()?;
        Ok(found)
    }
    fn find_sent(
        &mut self,
        group: &str,
        body: &str,
        db: &rusqlite::Connection,
    ) -> Result<super::delivery::Found> {
        use super::receipts::Pages;
        let mut source = self.navigation.pages(&mut self.desktop, group)?;
        let found = super::receipts::find_sent(db, group, &mut source, body, 12)?;
        source.finish()?;
        Ok(found)
    }
    fn inspect(&mut self, group: &str, open_group: bool) -> Result<super::delivery::Composer> {
        if open_group {
            self.navigation.open_group(&mut self.desktop, group)?;
        }
        let state = self.desktop.inspect_window(group, !open_group)?.composer;
        Ok(super::delivery::Composer {
            blank: state.blank,
            enabled: state.enabled,
        })
    }
    fn draft_digest(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        let (frame, view) = self.desktop.current.as_ref()?;
        if !view.composer.enabled || view.composer.blank {
            return None;
        }
        let pixels = &frame.pixels;
        let r = view.layout.composer;
        let mut hash = Sha256::new();
        hash.update((r.right - r.left).to_le_bytes());
        hash.update((r.bottom - r.top).to_le_bytes());
        for y in r.top..r.bottom {
            let start = (y as usize * pixels.width + r.left as usize) * 3;
            hash.update(pixels.rgb.get(start..start + (r.right - r.left) as usize * 3)?);
        }
        Some(format!("{:x}", hash.finalize()))
    }
    fn draft_text_matches(&self, body: &str) -> bool {
        // A scrolled draft can have the same visible tail as another message.
        let Some((_, rows)) = self.draft_rows() else { return false };
        let visible = rows.into_iter().map(|(_, text, _)| text).collect::<String>();
        let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        !visible.is_empty() && compact(&visible) == compact(body)
    }
    fn draft_present(&self) -> Option<bool> {
        let (_, rows) = self.draft_rows()?;
        // A lone mark is the cursor or the edge of a button, not a draft.
        Some(rows.iter().any(|(_, text, _)| !super::fingerprint::text_key(text).is_empty()))
    }
    fn focus_draft_end(&mut self, body: &str) -> Result<bool> {
        let Some((area, rows)) = self.draft_rows() else { return Ok(false) };
        let Some(point) = draft_end(area, &rows, body) else { return Ok(false) };
        let Some((frame, _)) = self.desktop.current.as_ref() else { return Ok(false) };
        self.desktop.window.click(frame, point, false)
            .map_err(|e| Error::Navigation(e.into()))?;
        Ok(true)
    }
    fn draft_is_ours(&self, body: &str) -> bool {
        self.draft_rows().is_some_and(|(_, rows)| ours(&rows, body))
    }
    fn focus_own_draft_end(&mut self, body: &str) -> Result<bool> {
        let Some((area, rows)) = self.draft_rows() else { return Ok(false) };
        if !ours(&rows, body) {
            return Ok(false);
        }
        let Some(point) = caret_after(area, &rows) else { return Ok(false) };
        let Some((frame, _)) = self.desktop.current.as_ref() else { return Ok(false) };
        self.desktop.window.click(frame, point, false)
            .map_err(|e| Error::Navigation(e.into()))?;
        Ok(true)
    }
    fn focus_editor(&mut self) -> Result<()> {
        self.desktop.focus_editor()
    }
    fn type_text(&mut self, body: &str) -> Result<()> {
        self.desktop.type_text(body)
    }
    fn erase_typed(&mut self, count: usize) -> Result<()> {
        self.desktop.window.key("back", count).map_err(|e| Error::Navigation(e.into()))
    }
    fn click_send(&mut self) -> Result<()> {
        self.desktop.click_send()?;
        self.navigation.clicked();
        Ok(())
    }
    fn wait(&mut self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    fn auto_make_up(&mut self, db: &rusqlite::Connection, row: &serde_json::Value) -> Result<()> {
        if let Some(home) = self.navigation.database().and_then(std::path::Path::parent) {
            super::writing_followup::auto_make_up(
                db,
                row,
                &crate::config::Settings::load(home),
                &self.now_iso(),
                self.now(),
            )?;
        }
        Ok(())
    }
}
