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
            && ends.multiple()
            && starts.total >= h / 32
            && starts.total + ends.total >= h / 16
        {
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

const RETRY: &str = "聊天画面右侧未绘制完整，保留读位等待重绘";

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
