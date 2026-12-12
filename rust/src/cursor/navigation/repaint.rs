//! On some failed paints a vertical strip of the client is blank or still
//! contains pieces of the previous chat. Never reuse pixels from a prior read.
use super::{Screen, viewport};
use crate::cursor::delivery::Result;
use image::RgbImage;

#[derive(Clone, Copy, Default)]
struct Bands {
    total: usize,
    last: usize,
    band: usize,
    separated: bool,
}

impl Bands {
    fn observe(&mut self, y: usize) {
        self.total += 1;
        if y > self.last + 24 {
            self.separated |= self.band >= 5;
            self.band = 0;
        }
        self.band += 1;
        self.last = y;
    }
    fn multiple(self) -> bool {
        self.separated && self.band >= 3
    }
}

fn blue(p: &[u8]) -> bool {
    p[2] >= 240 && p[1] > p[0] && p[2].saturating_sub(p[0]) >= 32
}

// Four-row sampling can miss short gaps in a tall ghost or overcount
// sparse stripes. Verify the actual coverage in this candidate column and
// two separated reverse edges. A one-row stroke may split a 12-row patch.
fn crossed_seam(image: &RgbImage, x: usize, bg: [u8; 3], long_returns: bool) -> bool {
    let mut coverage = 0;
    let mut adjacent = 0;
    let mut previous = false;
    let mut reverse = 0;
    let mut first_end = None;
    let (mut start, mut last) = (0, 0);
    let mut window = 0u16;
    let mut qualified = false;
    let mut pair = false;
    for (y, row) in image
        .as_raw()
        .chunks_exact(image.width() as usize * 3)
        .enumerate()
    {
        let pixels = row.as_chunks::<3>().0;
        let leading = pixels[x - 1] == bg && blue(&pixels[x]);
        if leading {
            coverage += 1;
            adjacent += u32::from(previous);
        }
        previous = leading;
        if long_returns {
            reverse += u32::from(blue(&pixels[x - 1]) && pixels[x] == bg);
            continue;
        }
        if pair
            || !pixels[x - 12..x].iter().all(|p| blue(p))
            || !pixels[x..x + 12].iter().all(|&p| p == bg)
        {
            continue;
        }
        if y > last + 2 {
            if qualified {
                first_end.get_or_insert(last);
            }
            start = y;
            window = 0;
            qualified = false;
        }
        // Twelve matching rows in a span of at most thirteen pixels.
        window = (window << (y - last).min(2) | 1) & 0x1fff;
        last = y;
        qualified |= window.count_ones() >= 12;
        pair = qualified && first_end.is_some_and(|end| start > end + 24);
    }
    let h = image.height();
    if long_returns {
        // Preserve partial strips, but require actual coverage on both sides.
        coverage >= h.div_ceil(8) && coverage + reverse >= h.div_ceil(4) && adjacent * 2 >= coverage
    } else {
        pair && coverage >= h.div_ceil(2) && adjacent * 2 >= coverage
    }
}

#[derive(Clone, Copy, Default)]
struct Stretches {
    last: usize,
    run: usize,
    bands: usize,
    end: usize,
    rows: usize,
}

impl Stretches {
    fn observe(&mut self, y: usize) {
        self.run = if y == self.last + 1 { self.run + 1 } else { 1 };
        self.last = y;
        if self.run < 5 {
            return;
        }
        if self.run == 5 {
            if self.bands == 0 || y - 4 > self.end + 24 {
                self.bands += 1;
                self.end = y;
            }
            self.rows += 4;
        } else if self.end + 1 == y {
            // Extend only a counted band. An intervening short fragment
            // must not move the separation point for the next full band.
            self.end = y;
        }
        self.rows += 1;
    }
}

// A foreign strip can cover almost all of the right-hand bubbles, leaving
// only narrow gaps between them. Check both sides of the seam: three cuts
// all the way to the margin, and multiple blue bands sharing a far edge.
fn interrupted_strip(image: &RgbImage, x: usize, margin: usize, bg: [u8; 3]) -> bool {
    let w = image.width() as usize;
    let mut right_edges = vec![Stretches::default(); w - margin];
    let mut cuts = Stretches::default();
    for (y, row) in image.as_raw().chunks_exact(w * 3).enumerate() {
        let pixels = row.as_chunks::<3>().0;
        if pixels[x] == bg
            && pixels[x - 12..x].iter().all(|p| blue(p))
            && pixels[x..].iter().all(|&p| p == bg)
        {
            cuts.observe(y);
        } else if blue(&pixels[x])
            && pixels[x - 12..x].iter().all(|&p| p == bg)
            && pixels[x..x + 12].iter().all(|p| blue(p))
            && let Some(end) = pixels[margin..]
                .iter()
                .rposition(|&p| p != bg)
                .map(|edge| margin + edge + 1)
            && end < w
            && end >= x + 24
            && pixels[end - 12..end].iter().all(|p| blue(p))
            && !pixels[x + 12..end - 12].contains(&bg)
        {
            right_edges[end - margin - 1].observe(y);
        }
    }
    cuts.bands >= 3
        && right_edges
            .iter()
            .any(|b| b.bands >= 2 && b.rows >= (image.height() as usize).div_ceil(40).max(15))
}

/// Sample horizontal seams inside the right third, excluding the normal chat
/// margin. A matching right edge alone is ordinary right alignment.
pub(super) fn damaged(image: &RgbImage, bg: [u8; 3]) -> bool {
    let (w, h) = (image.width() as usize, image.height() as usize);
    if w < 360 || h < 240 || blue(&bg) {
        return false;
    }
    let from = w * 2 / 3;
    let end = w - (w / 24).max(64);
    let mut edges = vec![(Bands::default(), Bands::default()); end - from];
    let lines = || image.as_raw().chunks_exact(w * 3);
    for (y, line) in lines().enumerate().step_by(4) {
        for (n, (starts, ends)) in edges.iter_mut().enumerate() {
            let i = (from + n) * 3;
            let a = &line[i - 3..i];
            let b = &line[i..i + 3];
            if a == bg && blue(b) {
                starts.observe(y);
            } else if b == bg && blue(a) {
                ends.observe(y);
            }
        }
    }
    edges.iter().enumerate().any(|(n, (starts, ends))| {
        // A stale strip crosses the same seam in both directions. Neither a
        // narrow text bubble nor a column of identical short replies suffices.
        if starts.multiple()
            && starts.total >= h / 32
            && starts.total + ends.total >= h / 16
            && ends.total >= 4
            && crossed_seam(image, from + n, bg, ends.multiple())
        {
            return true;
        }
        if starts.total >= 3 && ends.total >= 3 && interrupted_strip(image, from + n, end, bg) {
            return true;
        }
        // A missing strip cuts several bubbles at the exact same column,
        // followed by solid background all the way to the edge on every row.
        ends.separated
            && ends.band >= 5
            && ends.total >= (h / 64).max(10)
            && lines().all(|line| line.as_chunks::<3>().0[from + n..].iter().all(|&p| p == bg))
    })
}

pub(in crate::cursor) const RETRY: &str = "聊天画面右侧未绘制完整，保留读位等待重绘";

impl super::NativeNavigation {
    pub(super) fn capture_page(
        &mut self,
        d: &mut super::DesktopWindow,
        group: &str,
        attempted: Option<&mut bool>,
    ) -> Result<Screen> {
        let page = self.capture(d, group)?;
        check_page(page, attempted, |bad| {
            self.beat();
            d.window.request_repaint(&bad.frame).map_err(viewport)?;
            super::wait(160);
            self.capture(d, group)
        })
    }
}

// Intake shares one repaint across the reference, new page and any scroll
// correction. Delivery uses its unchanged captures for ledger readback.
fn check_page(
    page: Screen,
    attempted: Option<&mut bool>,
    recapture: impl FnOnce(&Screen) -> Result<Screen>,
) -> Result<Screen> {
    match attempted {
        Some(tried) => refresh(page, tried, recapture),
        None => Ok(page),
    }
}

/// The callback must recheck the title and capture a whole new frame. A
/// failed repaint uses the existing viewport retry, never a guessed boundary.
pub(super) fn refresh(
    current: Screen,
    attempted: &mut bool,
    recapture: impl FnOnce(&Screen) -> Result<Screen>,
) -> Result<Screen> {
    if !damaged(&current.bitmap, current.layout.background) {
        return Ok(current);
    }
    if *attempted {
        return Err(viewport(RETRY));
    }
    *attempted = true;
    let fresh = recapture(&current).map_err(|e| match e {
        crate::cursor::delivery::Error::Navigation(s) => viewport(&s),
        other => other,
    })?;
    let (a, b) = (&current.frame.pixels, &fresh.frame.pixels);
    if current.frame.window != fresh.frame.window
        || current.layout.chat != fresh.layout.chat
        || current.layout.header != fresh.layout.header
        || current.layout.composer != fresh.layout.composer
        || (a.width, a.height, a.scale_x, a.scale_y) != (b.width, b.height, b.scale_x, b.scale_y)
        || damaged(&fresh.bitmap, fresh.layout.background)
    {
        return Err(viewport(RETRY));
    }
    Ok(fresh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::{
        controls::{Layout, Rect},
        pixels::Pixels,
        wecom::Frame,
    };
    use image::{Rgb, RgbImage};
    use std::sync::Arc;

    const BG: [u8; 3] = [245, 247, 250];
    const BLUE: [u8; 3] = [201, 231, 255];

    #[test]
    fn fs_read_083_opposite_edges_verify_two_short_returns_at_full_resolution() {
        // A nearly solid ghost covers more than half the rows. Its two
        // short gaps each expose the abrupt end of a real bubble.
        let fixture = |offset: u32, first: u32, second: u32, width: u32, dense: bool| {
            RgbImage::from_fn(800, 600, |x, y| {
                let opposite = (80 + offset..80 + offset + first).contains(&y)
                    || (364 + offset..364 + offset + second).contains(&y);
                let blue = if opposite {
                    (680 - width..680).contains(&x)
                } else {
                    (680..784).contains(&x)
                        && ((10..74).contains(&y)
                            || (160..240).contains(&y)
                            || dense && (390..580).contains(&y))
                };
                Rgb(if blue { BLUE } else { BG })
            })
        };
        for offset in 0..4 {
            assert!(damaged(&fixture(offset, 12, 18, 140, true), BG));
            assert!(damaged(&fixture(offset, 18, 12, 140, true), BG));
        }
        for im in [
            fixture(0, 12, 0, 140, true),
            fixture(0, 11, 18, 140, true),
            fixture(0, 12, 18, 11, true),
            fixture(0, 12, 18, 140, false),
        ] {
            assert!(!damaged(&im, BG));
        }
    }

    #[test]
    fn fs_read_084_verify_broken_returns_and_reject_sparse_sampling_aliases() {
        let fixture = |segments: &[(u32, u32)], sparse: bool| {
            RgbImage::from_fn(800, 600, |x, y| {
                let opposite = segments.iter().any(|&(a, b)| (a..b).contains(&y));
                let blue = if opposite {
                    (540..680).contains(&x)
                } else {
                    (680..784).contains(&x)
                        && ((10..74).contains(&y)
                            || (160..240).contains(&y)
                            || (390..580).contains(&y))
                        && (!sparse || y % 4 == 0)
                };
                Rgb(if blue { BLUE } else { BG })
            })
        };
        for n in 0..4 {
            let bands = [
                (76 + n, 88 + n),
                (314 + n, 320 + n),
                (321 + n, 327 + n),
                (328 + n, 334 + n),
            ];
            assert!(damaged(&fixture(&bands, false), BG));
        }
        let two = [(76, 88), (140, 158)];
        assert!(damaged(&fixture(&two, false), BG));
        assert!(damaged(
            &fixture(&[(76, 88), (108, 120), (140, 158)], false),
            BG
        ));
        assert!(!damaged(&fixture(&two, true), BG));
        assert!(!damaged(&fixture(&[(76, 94), (140, 152)], true), BG));
        assert!(!damaged(
            &fixture(&[(76, 88), (140, 146), (148, 154)], false),
            BG
        ));
        assert!(!damaged(&fixture(&[(76, 140)], false), BG));
    }

    #[test]
    fn fs_read_085_actual_seam_coverage_is_independent_of_sample_phase() {
        // 301 rows, but only 74 of the 150 sampled rows in one phase.
        for n in 0..4 {
            let frame = RgbImage::from_fn(800, 600, |x, y| {
                let y = y + n;
                let left =
                    (540..680).contains(&x) && ((76..88).contains(&y) || (310..328).contains(&y));
                let right = (680..784).contains(&x)
                    && ((9..74).contains(&y) || (161..239).contains(&y) || (389..547).contains(&y));
                Rgb(if left || right { BLUE } else { BG })
            });
            assert!(damaged(&frame, BG), "offset {n}");
        }
    }

    #[test]
    fn fs_read_086_three_short_cuts_reach_the_edge_across_one_foreign_strip() {
        let fixture = |phase: u32,
                       fills: &[(u32, u32)],
                       cuts: usize,
                       ragged: bool,
                       clutter: bool,
                       stripes: bool| {
            RgbImage::from_fn(800, 600, |x, y| {
                let z = y + phase;
                let border = if ragged { 780 - z % 20 } else { 784 };
                let leading = (680..border).contains(&x)
                    && fills.iter().any(|&(a, b)| (a..b).contains(&z))
                    && (!stripes || z.is_multiple_of(4));
                let trailing = (450..680).contains(&x)
                    && [122, 300, 502]
                        .into_iter()
                        .take(cuts)
                        .any(|top| (top..top + 5).contains(&z));
                Rgb(if leading || trailing {
                    BLUE
                } else if clutter && x == 765 {
                    [10; 3]
                } else {
                    BG
                })
            })
        };
        for phase in 0..4 {
            for pairs in [
                &[(36, 46), (76, 86)][..],
                &[(36, 46), (56, 61), (76, 86)][..],
            ] {
                assert!(
                    damaged(&fixture(phase, pairs, 3, false, false, false), BG),
                    "phase {phase}, bands {pairs:?}"
                );
            }
            let minimum = [(36, 46), (216, 226)];
            assert!(damaged(
                &fixture(phase, &minimum, 3, false, false, false),
                BG
            ));
            for fill in [
                &[(36, 46), (216, 226), (392, 402), (556, 566)],
                &[(0, 104), (150, 276), (335, 468), (530, 590)],
            ] {
                assert!(
                    damaged(&fixture(phase, fill, 3, false, false, false), BG),
                    "phase {phase}"
                );
            }
        }
        let fill = &[(36, 46), (216, 226), (392, 402), (556, 566)];
        for gap_end in [783, 768] {
            let mut split = fixture(0, fill, 3, false, false, false);
            for y in 0..split.height() {
                for x in 692..gap_end {
                    split.put_pixel(x, y, Rgb(BG));
                }
            }
            assert!(!damaged(&split, BG));
        }
        for (cuts, ragged, clutter, stripes) in [
            (2, false, false, false),
            (3, true, false, false),
            (3, false, true, false),
            (3, false, false, true),
        ] {
            assert!(!damaged(
                &fixture(0, fill, cuts, ragged, clutter, stripes),
                BG
            ));
        }
    }

    fn screen(kind: &str) -> Screen {
        let image = RgbImage::from_fn(800, 480, |x, y| {
            let band = (32..88).contains(&y) || (144..220).contains(&y) || (284..336).contains(&y);
            let full = (280..784).contains(&x) && band;
            let drawn = match kind {
                "blank" => full && x < 680,
                "single" => full && x < 680 && y < 100,
                "short" => x >= 680 && full,
                "panel" => {
                    (600..764).contains(&x) && (40..240).contains(&y)
                        || (410..600).contains(&x) && (260..300).contains(&y)
                }
                "stale" if x >= 680 => x < 784 && y % 100 > 26,
                "partial" if x >= 680 => {
                    x < 784 && ((232..276).contains(&y) || (364..412).contains(&y))
                }
                _ => full,
            };
            Rgb(if kind == "new" && x < 190 && (380..430).contains(&y) {
                [250; 3]
            } else if drawn {
                BLUE
            } else {
                BG
            })
        });
        Screen {
            frame: Frame {
                window: 11,
                pixels: Pixels {
                    width: 800,
                    height: 480,
                    scale_x: 1.,
                    scale_y: 1.,
                    rgb: image.as_raw().clone(),
                },
            },
            layout: Layout {
                chat: Rect {
                    left: 0,
                    top: 0,
                    right: 800,
                    bottom: 480,
                },
                header: Rect::default(),
                sidebar: Rect::default(),
                composer: Rect::default(),
                background: BG,
            },
            bitmap: Arc::new(image),
            plain: None,
            reactions: None,
            label_group: None,
        }
    }

    #[test]
    fn fs_read_094_intake_scroll_timeout_is_not_the_end_of_history() {
        use super::super::{measured_motion, require_wheel};
        use crate::cursor::delivery::Error;
        assert!(matches!(
            require_wheel(true, false),
            Err(Error::Viewport(code)) if code == "CHAT_SCROLL_UNAVAILABLE"
        ));
        assert!(require_wheel(true, true).is_ok());
        assert!(require_wheel(false, false).is_ok());
        let mut base = screen("normal");
        let mut page = screen("normal");
        let sample = |x: u32, y: u32| Rgb([(((x / 26 + 13) * (y + 17) + y * y) % 239) as u8; 3]);
        base.bitmap = Arc::new(RgbImage::from_fn(800, 480, sample));
        page.bitmap = base.bitmap.clone();
        Arc::make_mut(&mut page.bitmap).put_pixel(225, 240, Rgb([250; 3]));
        assert!(!base.same(&page));
        assert!(!measured_motion(&base, &page));
        page.bitmap = Arc::new(RgbImage::from_fn(800, 480, |x, y| {
            if y < 36 { Rgb(BG) } else { sample(x, y - 36) }
        }));
        // The same pattern repeats every 239 rows. Both 36 and 275 match,
        // so a timed-out wheel cannot be accepted on that evidence alone.
        assert!(!measured_motion(&base, &page));
        let distinct = |x: u32, y: u32| {
            let seed = ((x / 26 + 13) * (y + 17) + y * y).wrapping_mul(0x9e37_79b9);
            Rgb([(seed >> 24) as u8; 3])
        };
        base.bitmap = Arc::new(RgbImage::from_fn(800, 480, distinct));
        page.bitmap = Arc::new(RgbImage::from_fn(800, 480, |x, y| {
            if y < 36 { Rgb(BG) } else { distinct(x, y - 36) }
        }));
        assert!(measured_motion(&base, &page));
        page.frame.window += 1;
        assert!(!measured_motion(&base, &page));
    }

    #[test]
    fn fs_read_087_history_rechecks_before_measuring_shift_and_leaves_receipts_untouched() {
        use crate::cursor::delivery::Error;
        for damaged_at in 0..3 {
            let mut tried = false;
            let mut count = 0;
            for step in 0..3 {
                let sample = if step == damaged_at {
                    "stale"
                } else {
                    "normal"
                };
                let fresh = check_page(screen(sample), Some(&mut tried), |_| {
                    count += 1;
                    Ok(screen("normal"))
                })
                .unwrap();
                assert!(fresh.same(&screen("normal")));
            }
            assert_eq!(count, 1);
            assert!(matches!(
                check_page(screen("partial"), Some(&mut tried), |_| panic!(
                    "second repaint"
                )),
                Err(Error::Viewport(_))
            ));
        }
        assert!(matches!(
            check_page(screen("stale"), Some(&mut false), |_| Ok(screen("blank"))),
            Err(Error::Viewport(_))
        ));
        let raw = check_page(screen("stale"), None, |_| {
            panic!("receipt must not repaint")
        })
        .unwrap();
        assert!(raw.same(&screen("stale")));
    }

    #[test]
    fn fs_read_080_repaint_damaged_strips_once_and_recheck_the_whole_frame() {
        for kind in ["normal", "short", "single", "new", "panel"] {
            let mut tried = false;
            let original = screen(kind);
            let signature = original.signature();
            let fresh = refresh(original, &mut tried, |_| panic!("{kind} is intact")).unwrap();
            assert!(!tried);
            assert_eq!(signature, fresh.signature());
        }
        for kind in ["blank", "stale", "partial"] {
            let mut tried = false;
            let fresh = refresh(screen(kind), &mut tried, |_| Ok(screen("new"))).unwrap();
            assert!(tried);
            assert!(fresh.same(&screen("new")));
            assert!(!fresh.same(&screen("normal")));
            assert!(matches!(
                refresh(screen(kind), &mut tried, |_| panic!("second repaint")),
                Err(crate::cursor::delivery::Error::Viewport(_))
            ));
            for mismatch in [
                "still broken",
                "window",
                "layout",
                "scale",
                "title",
                "capture",
            ] {
                let mut tried = false;
                let result = refresh(screen(kind), &mut tried, |_| {
                    let mut page = screen("normal");
                    match mismatch {
                        "still broken" => return Ok(screen(kind)),
                        "window" => page.frame.window += 1,
                        "layout" => page.layout.chat.top += 1,
                        "scale" => page.frame.pixels.scale_y = 1.5,
                        "title" => return Err(viewport("GROUP_CHANGED_WHILE_READING")),
                        "capture" => {
                            return Err(crate::cursor::delivery::Error::Navigation(
                                "PRINTWINDOW_FAILED".into(),
                            ));
                        }
                        _ => unreachable!(),
                    }
                    Ok(page)
                });
                assert!(tried);
                assert!(
                    matches!(result, Err(crate::cursor::delivery::Error::Viewport(_))),
                    "{kind}/{mismatch}"
                );
            }
        }
    }
}
