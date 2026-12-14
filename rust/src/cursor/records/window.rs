use super::{
    Entry, Result, Row, body_top, crop, err, loading,
    pages::{Page, assemble, page_shift},
    parse_record, pending_photo, photo_regions,
};
use crate::cursor::{
    cases::CaseRecorder,
    chat::{ChatMessage, frame_crop},
    desktop::DesktopWindow,
    ledger,
    navigation::Screen,
    sidebar::rect,
    wecom::{self, Frame, Window, WindowId},
};
use answer_vision::detector::PageOcr;
use image::{ImageEncoder, RgbImage};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// A screenshot the record reader looked at, with what it measured there, so a failed read can be
/// examined offline (AA-045).
pub struct Trace {
    pub image: RgbImage,
    pub detail: Value,
}
const TRACE_LIMIT: usize = 32;
fn keep(trace: &mut Vec<Trace>, image: &RgbImage, detail: Value) {
    if trace.len() >= TRACE_LIMIT {
        // Keep the opening pages and the latest ones.
        trace.remove(4);
    }
    trace.push(Trace {
        image: image.clone(),
        detail,
    });
}
/// Write the screenshots of a failed record read to the local case folder, never to the repository.
pub fn save_failure(
    data: &Path,
    g: &str,
    step: i32,
    error: &str,
    trace: &[Trace],
) -> io::Result<Option<PathBuf>> {
    if trace.is_empty() {
        return Ok(None);
    }
    let mut cases = CaseRecorder::open(data)?;
    for t in trace {
        let mut png = vec![];
        let ok = image::codecs::png::PngEncoder::new_with_quality(
            &mut png,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        )
        .write_image(
            t.image.as_raw(),
            t.image.width(),
            t.image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .is_ok();
        cases.remember_page(ok.then_some(&png))?;
    }
    let pages = trace.iter().map(|t| t.detail.clone()).collect::<Vec<_>>();
    cases.record(
        g,
        "record_window_failed",
        &json!({"note":error,"pages":pages,"decision":{"step":step}}),
    )
}

pub type ScrollPosition = ((i32, i32, u32), i32);
/// The captured popup, its visible scrollbar and its own scroll wheel. Replay can leave the real desktop untouched.
pub trait RecordWindow {
    fn alive(&mut self) -> bool;
    fn heartbeat(&mut self);
    fn elapsed(&self) -> Duration;
    fn wait(&mut self, ms: u64);
    fn capture(&mut self) -> Result<(RgbImage, Vec<Row>)>;
    fn position(&mut self) -> Option<ScrollPosition>;
    fn scroll(&mut self, point: (f64, f64), notches: i32) -> Result<bool>;
}

pub fn read_pages(window: &mut impl RecordWindow, step: i32) -> Result<Vec<Entry>> {
    read_pages_traced(window, step, &mut vec![])
}
/// Same as `read_pages`, keeping every accepted screenshot and its measurements in `trace`.
pub fn read_pages_traced(
    window: &mut impl RecordWindow,
    step: i32,
    trace: &mut Vec<Trace>,
) -> Result<Vec<Entry>> {
    let end = window.elapsed() + Duration::from_secs(180);
    let mut pages: Vec<Page> = vec![];
    let mut header = None;
    let mut stationary = 0;
    let (mut area, mut offset) = (0u64, 0);
    let mut prev: Option<ScrollPosition> = None;
    let mut scale: Option<f64> = None;
    while pages.len() < 96 && window.elapsed() < end {
        let mut found = None;
        let mut latest: Option<RgbImage> = None;
        for _ in 0..if pages.is_empty() { 20 } else { 8 } {
            window.heartbeat();
            if !window.alive() {
                return Err(err("转发详情窗口已关闭或读取已中断"));
            }
            if window.elapsed() >= end {
                return Err(err("转发记录读取超时，未保存不完整记录"));
            }
            window.wait(800);
            let (shot, rows) = window.capture()?;
            if header.is_none() {
                if rows.is_empty() {
                    continue;
                }
                header = Some(body_top(&rows));
            }
            let top = header.unwrap();
            if top < 0 || top >= shot.height() as i32 {
                return Err(err("转发记录缺少正文区域"));
            }
            let view = crop(&shot, [0, top, shot.width() as i32, shot.height() as i32]);
            let (tiles, _) = photo_regions(&view, 0, false)?;
            let loading = tiles.iter().any(|&[x, y, r, b]| {
                (r - x).max(b - y) <= 142
                    && y > 2
                    && b < view.height() as i32 - 2
                    && pending_photo(&crop(&view, [x + 1, y + 1, r - 1, b - 1]))
            });
            latest = Some(shot);
            if !loading {
                found = Some((view, rows));
                break;
            }
        }
        let Some((view, rows)) = found else {
            if let Some(shot) = &latest {
                keep(trace, shot, json!({"page":pages.len(),"loading":true}));
            }
            return Err(err("转发记录图片加载超时，未保存不完整记录"));
        };
        let shot = latest.expect("an accepted page has its screenshot");
        let top = header.unwrap();
        let point = (
            (view.width() / 2) as f64,
            (top + view.height() as i32 / 2) as f64,
        );
        let pos = window.position();
        if pages.is_empty() && pos.is_some_and(|(range, p)| p > range.0) {
            keep(
                trace,
                &shot,
                json!({"page":0,"header":top,"position":pos,"rewind":true}),
            );
            if !window.scroll(point, 6)? {
                return Err(err("转发记录向开头翻页超时"));
            }
            continue;
        }
        let delta = pos
            .zip(prev)
            .and_then(|((a, p), (b, q))| (a == b).then_some(p - q));
        if delta.is_none() {
            scale = None
        }
        let expected = delta.zip(scale).map(|(v, s)| v as f64 * s);
        let mut shift = None;
        let mut measured = Value::Null;
        if let Some(last) = pages.last() {
            shift = page_shift(&last.image, &view, None)?;
            let plain = shift;
            let mut with_expected = Value::Null;
            if (shift.is_none() || shift == Some(0) && delta.is_some_and(|d| d != 0))
                && expected.is_some()
            {
                shift = page_shift(&last.image, &view, expected)?;
                with_expected = json!({ "shift": shift });
            }
            if let Some(p) = shift.filter(|&p| p > 0) {
                if let Some(d) = delta {
                    scale = (d > 0).then(|| p as f64 / d as f64);
                }
            }
            if shift == Some(0) && delta.is_some_and(|d| d != 0) {
                shift = None;
            }
            measured = json!({"plain":plain,"with_expected":with_expected,"chosen":shift});
        }
        keep(
            trace,
            &shot,
            json!({"page":pages.len(),"header":top,"position":pos,"delta":delta,"expected":expected,
                "scale":scale,"shift":measured,"stationary":stationary}),
        );
        if !pages.is_empty() && shift.is_none() {
            return Err(err("转发记录翻页无法唯一衔接，保留卡片按较小步长重读"));
        }
        prev = pos;
        if shift == Some(0) {
            stationary += 1;
            if stationary >= 2 {
                if pos.is_some_and(|(r, p)| i64::from(p) < i64::from(r.1) - i64::from(r.2) + 1) {
                    return Err(err("转发记录停在中途，未保存不完整记录"));
                }
                let (document, rows) = assemble(&pages)?;
                let entries = parse_record(&document, &rows, Some(0), true)?;
                if loading(&entries) {
                    return Err(err("转发记录仍含未加载的图片"));
                }
                if !window.alive() || window.elapsed() >= end {
                    return Err(err("转发记录读取中断或超时，未保存不完整记录"));
                }
                return Ok(entries);
            }
        } else {
            stationary = 0;
            offset += shift.unwrap_or(0);
            area += u64::from(view.width()) * u64::from(view.height());
            if area > 48_000_000 {
                return Err(err("转发记录超过本次读取容量，未保存不完整记录"));
            }
            let local = rows
                .into_iter()
                .filter(|r| r.0[1] + r.0[3] >= 2 * top)
                .map(|(b, s, c)| ([b[0], b[1] - top, b[2], b[3] - top], s, c))
                .collect();
            pages.push(Page {
                offset,
                image: view,
                rows: local,
            });
        }
        if !window.alive() {
            return Err(err("转发详情窗口已关闭或读取已中断"));
        }
        if !window.scroll(point, if stationary > 0 { -1 } else { -step })? {
            return Err(err("转发记录翻页超时，未保存不完整记录"));
        }
    }
    Err(err("转发记录读取达到翻页或时间上限，未保存不完整记录"))
}
struct Popup<'a> {
    viewer: Window,
    handle: WindowId,
    stop: &'a AtomicBool,
    ocr: Arc<Mutex<PageOcr>>,
    current: Option<Frame>,
    start: Instant,
    beat: &'a mut dyn FnMut(),
}
impl RecordWindow for Popup<'_> {
    fn alive(&mut self) -> bool {
        !self.stop.load(Ordering::Acquire) && wecom::record_windows().contains(&self.handle)
    }
    fn heartbeat(&mut self) {
        (self.beat)()
    }
    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
    fn wait(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn capture(&mut self) -> Result<(RgbImage, Vec<Row>)> {
        if !self.alive() {
            return Err(err("转发详情窗口已关闭或读取已中断"));
        }
        let shot = self.viewer.capture().map_err(err)?;
        if shot.window != self.handle {
            return Err(err("转发详情窗口已变化"));
        }
        let image = frame_crop(
            &shot.pixels,
            rect(0, 0, shot.pixels.width as i32, shot.pixels.height as i32),
        )?;
        let rows = self
            .ocr
            .lock()
            .map_err(|_| err("本地识图线程已退出"))?
            .rows(&image, false, false)
            .map_err(|e| err(&e.to_string()))?;
        self.current = Some(shot);
        Ok((image, rows))
    }
    fn position(&mut self) -> Option<ScrollPosition> {
        wecom::scroll_info(self.handle)
    }
    fn scroll(&mut self, p: (f64, f64), n: i32) -> Result<bool> {
        if !self.alive() {
            return Err(err("转发详情窗口已关闭或读取已中断"));
        }
        self.viewer
            .scroll(
                self.current.as_ref().ok_or_else(|| err("转发详情未截图"))?,
                p,
                n,
            )
            .map_err(err)
    }
}
fn save_handles(db: &mut Connection, handles: &[WindowId]) -> Result<()> {
    let tx = db.transaction()?;
    ledger::put(&tx, "record_windows:ours", &json!(handles))?;
    tx.commit()?;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub fn read_record(
    db: &mut Connection,
    d: &mut DesktopWindow,
    s: &Screen,
    card: &ChatMessage,
    step: i32,
    stop: &AtomicBool,
    beat: &mut dyn FnMut(),
    g: &str,
    data: &Path,
) -> Result<Vec<Entry>> {
    let owned = ledger::kv(db, "record_windows:ours")?
        .and_then(|v| serde_json::from_value::<BTreeSet<isize>>(v).ok())
        .unwrap_or_default();
    for h in wecom::record_windows() {
        if owned.contains(&h) {
            wecom::close_window(h)
        }
    }
    save_handles(db, &[])?;
    std::thread::sleep(Duration::from_millis(400));
    let already = wecom::record_windows().into_iter().collect::<BTreeSet<_>>();
    let [l, t, r, _] = card.bounds;
    d.window
        .click(&s.frame, (((l + r) / 2) as f64, (t + 12) as f64), true)
        .map_err(err)?;
    let mut appeared = vec![];
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(500));
        appeared = wecom::record_windows()
            .into_iter()
            .filter(|h| !already.contains(h))
            .collect();
        if !appeared.is_empty() {
            break;
        }
    }
    let mut sorted = appeared.clone();
    sorted.sort();
    save_handles(db, &sorted)?;
    let Some(&handle) = appeared.first() else {
        return Err(err(
            "聊天记录窗口没有打开（若同一条记录已被人打开，企业微信不会再开新窗口）",
        ));
    };
    let mut window = Popup {
        viewer: Window::fixed(handle),
        handle,
        stop,
        ocr: d.ocr.clone(),
        current: None,
        start: Instant::now(),
        beat,
    };
    let mut trace = vec![];
    let result = read_pages_traced(&mut window, step, &mut trace);
    let still = wecom::record_windows();
    for h in appeared {
        if still.contains(&h) {
            wecom::close_window(h)
        }
    }
    std::thread::sleep(Duration::from_millis(400));
    save_handles(db, &[])?;
    let failure = match &result {
        Err(e) => Some(e.to_string()),
        Ok(entries) if entries.is_empty() => Some("聊天记录窗口里没读出内容".into()),
        Ok(_) => None,
    };
    if let Some(reason) = failure {
        // Evidence only: a failed save must not change how the card itself is handled.
        let _ = save_failure(data, g, step, &reason, &trace);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Replay {
        pages: Vec<(RgbImage, Vec<Row>)>,
        shown: usize,
    }
    impl RecordWindow for Replay {
        fn alive(&mut self) -> bool {
            true
        }
        fn heartbeat(&mut self) {}
        fn elapsed(&self) -> Duration {
            Duration::ZERO
        }
        fn wait(&mut self, _: u64) {}
        fn capture(&mut self) -> Result<(RgbImage, Vec<Row>)> {
            Ok(self.pages[self.shown.min(self.pages.len() - 1)].clone())
        }
        fn position(&mut self) -> Option<ScrollPosition> {
            None
        }
        fn scroll(&mut self, _: (f64, f64), _: i32) -> Result<bool> {
            self.shown += 1;
            Ok(true)
        }
    }

    fn noise(seed: u32) -> RgbImage {
        let mut state = seed;
        RgbImage::from_fn(400, 500, |_, _| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = (state >> 24) as u8;
            image::Rgb([v, v, v])
        })
    }

    #[test]
    fn fs_read_058_record_pages_at_minimum_overlap_preserve_both_photos() {
        // The left 200 columns are empty. Both photos cross a page seam and
        // the last two rows of each viewport are fixed window decoration.
        let mut document = RgbImage::from_pixel(400, 1040, image::Rgb([255; 3]));
        let spans = [(90, 510), (570, 935)];
        for (top, bottom) in spans {
            let texture = noise(top);
            for y in top..bottom {
                for x in 210..380 {
                    let v = texture.get_pixel(x, y - top)[0].min(235);
                    document.put_pixel(x, y, image::Rgb([v; 3]));
                }
            }
        }
        let mut pages = vec![];
        for offset in [0, 320, 640] {
            let shot = RgbImage::from_fn(400, 459, |x, y| match y {
                0..59 => image::Rgb([255; 3]),
                457.. => image::Rgb([60; 3]),
                _ => *document.get_pixel(x, offset + y - 59),
            });
            let mut rows = vec![([20, 10, 200, 54], "聊天记录".into(), 0.99)];
            for (y, label) in [(25, "甲@微信 12:00"), (530, "乙@微信 12:01")] {
                if (offset..offset + 400).contains(&y) {
                    let top = (y - offset + 59) as i32;
                    rows.push(([20, top, 190, top + 18], label.into(), 0.99));
                }
            }
            pages.push((shot, rows));
        }
        let mut trace = vec![];
        let mut window = Replay { pages, shown: 0 };
        let entries = read_pages_traced(&mut window, 3, &mut trace).unwrap();
        assert_eq!(trace.len(), 5);
        for (page, shift) in trace[1..].iter().zip([320, 320, 0, 0]) {
            assert_eq!(page.detail["shift"]["chosen"], shift);
        }
        assert_eq!(entries.len(), 2);
        for ((entry, (top, bottom)), sender) in entries.iter().zip(spans).zip(["甲", "乙"]) {
            let expected = crop(&document, [211, top as i32 + 1, 379, bottom as i32 - 1]);
            assert_eq!(entry.sender, sender);
            assert!(entry.crop.as_ref() == Some(&expected));
        }
        // Repeated bands still have several possible offsets and must not be joined.
        let stripes = |start: u32| {
            RgbImage::from_fn(400, 400, |_, y| {
                image::Rgb([((y + start) % 20 * 10) as u8; 3])
            })
        };
        assert_eq!(page_shift(&stripes(0), &stripes(4), None).unwrap(), None);
    }

    // AA-176: a forwarded record scrolled by a fraction of a pixel. Its photos
    // landed one row off from its text and a photo's frame edge was anti-aliased
    // anew, so no whole-pixel offset fitted every row and the record was not read.
    #[test]
    fn fs_read_160_record_page_scrolled_by_a_fraction_still_joins() {
        let document = noise(160);
        let page = |shot: &dyn Fn(u32) -> image::Rgb<u8>| {
            RgbImage::from_fn(400, 400, |x, y| {
                let image::Rgb(p) = shot(y);
                let v = (u32::from(p[0]) / 2 + x / 50 * 7) as u8;
                image::Rgb([v; 3])
            })
        };
        // A blank band between messages, as at the bottom of a real screen.
        let row = |y: u32| {
            if (370..=420).contains(&y) {
                image::Rgb([120; 3])
            } else {
                *document.get_pixel(0, y)
            }
        };
        let first = page(&|y| row(y));
        // Photos above row 150 moved 51 rows, text below it 52; row 250 is drawn
        // half a row off.
        let second = page(&|y| match y {
            0..150 => row(y + 51),
            250 => {
                let (a, b) = (row(y + 52)[0], row(y + 53)[0]);
                image::Rgb([((u16::from(a) + u16::from(b)) / 2) as u8; 3])
            }
            _ => row(y + 52),
        });
        assert_eq!(page_shift(&first, &second, None).unwrap(), Some(52));
        // Without that row both 51 and 52 fit, each with the other part one row off:
        // one alignment, taken where fewer rows are off.
        let split = page(&|y| row(y + if y < 150 { 51 } else { 52 }));
        assert_eq!(page_shift(&first, &split, None).unwrap(), Some(52));
        // A whole-pixel scroll keeps its exact offset.
        let exact = page(&|y| row(y + 40));
        assert_eq!(page_shift(&first, &exact, None).unwrap(), Some(40));
        assert_eq!(page_shift(&first, &first, None).unwrap(), Some(0));
        // A page that did not move but was redrawn slightly is still where it was,
        // so the end of the record is found.
        let mut redrawn = first.clone();
        for x in 0..400 {
            let image::Rgb(p) = *redrawn.get_pixel(x, 200);
            redrawn.put_pixel(x, 200, image::Rgb(p.map(|v| v.saturating_add(3))));
        }
        assert_eq!(page_shift(&first, &redrawn, None).unwrap(), Some(0));
        // Separate alignments still cannot be joined.
        let stripes = |start: u32| {
            RgbImage::from_fn(400, 400, |_, y| image::Rgb([((y + start) % 20 * 10) as u8; 3]))
        };
        assert_eq!(page_shift(&stripes(0), &stripes(4), None).unwrap(), None);
    }

    #[test]
    fn aa_045_failed_record_read_keeps_its_screenshots_locally() {
        let mut window = Replay {
            pages: [1, 2]
                .map(|seed| {
                    (
                        noise(seed),
                        vec![([20, 10, 200, 30], "记录标题".into(), 0.9)],
                    )
                })
                .into(),
            shown: 0,
        };
        let mut trace = vec![];
        let Err(error) = read_pages_traced(&mut window, 3, &mut trace) else {
            panic!("unrelated pages must not be joined");
        };
        let error = error.to_string();
        assert!(error.contains("无法唯一衔接"), "{error}");
        assert_eq!(trace.len(), 2);
        assert_eq!(trace[1].detail["page"], 1);
        assert!(trace[1].detail["shift"]["plain"].is_null());
        assert!(trace[1].detail["shift"]["chosen"].is_null());

        let data = tempfile::tempdir().unwrap();
        let folder = save_failure(data.path(), "测试", 3, &error, &trace)
            .unwrap()
            .expect("case folder");
        assert!(folder.starts_with(data.path().join("cursor-cases")));
        let case = CaseRecorder::load(&folder).unwrap();
        assert_eq!(case["kind"], "record_window_failed");
        assert_eq!(case["group"], "测试");
        assert_eq!(case["note"], error.as_str());
        assert_eq!(case["pages"].as_array().unwrap().len(), 2);
        assert_eq!(case["decision"]["step"], 3);
        for (i, t) in trace.iter().enumerate() {
            let saved = image::open(folder.join("frames").join(format!("{i:02}.png")))
                .unwrap()
                .to_rgb8();
            assert_eq!(saved, t.image);
        }
        // Nothing seen means nothing written.
        assert_eq!(
            save_failure(data.path(), "测试", 3, &error, &[]).unwrap(),
            None
        );
    }
}
