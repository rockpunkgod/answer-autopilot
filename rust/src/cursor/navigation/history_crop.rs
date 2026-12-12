//! A blank band between messages can be mistaken for the header separator.
use super::{Screen, chat, content_shift};
use std::sync::Arc;

impl Screen {
    /// Both frames have already passed the group-title check. Only a change
    /// confined to the top of the chat can be a misplaced separator. Re-read
    /// the full current pixels instead of synthesizing any missing bubbles.
    pub(crate) fn restore_history_crop(&mut self, previous: &Screen) {
        let (prior, now) = (previous.layout.chat, self.layout.chat);
        if now.top <= prior.top
            || now.left != prior.left
            || now.right != prior.right
            || now.bottom != prior.bottom
            || previous.frame.window != self.frame.window
            || previous.layout.composer != self.layout.composer
        {
            return;
        }
        let (a, b) = (&previous.frame.pixels, &self.frame.pixels);
        if (a.width, a.height, a.scale_x, a.scale_y) != (b.width, b.height, b.scale_x, b.scale_y) {
            return;
        }
        let header = previous.layout.header;
        let (Ok(old_header), Ok(new_header)) =
            (chat::frame_crop(a, header), chat::frame_crop(b, header))
        else {
            return;
        };
        if old_header != new_header {
            return;
        }
        let Ok(full) = chat::frame_crop(b, prior) else {
            return;
        };
        if !matches!(content_shift(&previous.bitmap, prior, &full, prior), Some(d) if d > 6) {
            return;
        }
        self.layout.chat = prior;
        self.layout.header = header;
        self.layout.background = previous.layout.background;
        self.bitmap = Arc::new(full);
        self.plain = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::{
        chat::ChatMessage,
        controls::{Layout, Rect},
        pixels::Pixels,
        reader::sequence::{fresh_join, history_page, wrap},
        wecom::Frame,
    };
    use image::{Rgb, RgbImage};
    use serde_json::json;

    fn page(top: i32, shift: i32) -> Screen {
        let chat = Rect {
            left: 20,
            top,
            right: 340,
            bottom: 1000,
        };
        let layout = Layout {
            chat,
            header: Rect {
                top: 0,
                bottom: top - 1,
                ..chat
            },
            composer: Rect {
                top: 1003,
                bottom: 1120,
                ..chat
            },
            background: [243; 3],
            sidebar: Rect::default(),
        };
        let image = RgbImage::from_fn(360, 1120, |x, y| {
            let line = (y as i32 - shift) as u32;
            let hash = line.wrapping_mul(2_654_435_761) ^ (x / 4).wrapping_mul(374_761_393);
            let v = if y < 120 {
                243
            } else {
                (hash ^ (hash >> 17)) as u8
            };
            Rgb([v; 3])
        });
        let pixels = Pixels {
            width: 360,
            height: 1120,
            scale_x: 1.,
            scale_y: 1.,
            rgb: image.into_raw(),
        };
        Screen {
            bitmap: Arc::new(chat::frame_crop(&pixels, chat).unwrap()),
            frame: Frame { window: 1, pixels },
            layout,
            plain: None,
            reactions: None,
            label_group: None,
        }
    }

    #[test]
    fn fs_read_071_recrop_history_only_with_same_header_and_measured_scroll() {
        let previous = page(120, 0);
        let rows = |dy| {
            (0..5)
                .map(|i| {
                    let y = 124 + dy + i * 130;
                    let text = format!("合成的历史消息长段落编号{i}");
                    ChatMessage {
                        side: "left",
                        kind: "text",
                        sender: if dy == 0 && i == 0 { "" } else { "甲" }.into(),
                        text: text.clone(),
                        fingerprint: text,
                        bounds: [40, y, 300, y + 65],
                        cut: false,
                        sender_cut: false,
                        thumb: None,
                        extra: json!({}),
                    }
                })
                .collect::<Vec<_>>()
        };
        for (top, dy) in [(409, 167), (535, 61)] {
            let mut next = page(top, dy);
            let r = previous.layout.chat;
            assert_eq!(
                content_shift(&previous.bitmap, r, &next.bitmap, next.layout.chat),
                None
            );
            next.restore_history_crop(&previous);
            assert_eq!(next.layout.chat, r);
            let prior = wrap(rows(0), 0);
            let (older, shift) =
                history_page(rows(dy), 1, (&previous.bitmap, r, r), (&next.bitmap, r, r));
            assert_eq!(shift, Some(dy));
            let joined = fresh_join(older.clone(), &prior, &prior, shift).unwrap();
            assert_eq!(joined.len(), 5);
            assert_eq!(joined[0].name(), "甲");
            assert_eq!(prior[0].name(), "甲");
            // The next frame includes a real second copy of the same text
            // in a different slot. Keep both copies, with no extra count.
            let mut third = rows(dy + 130);
            third.pop();
            third.insert(0, rows(dy).remove(0));
            let batch = fresh_join(wrap(third, 2), &older, &joined, Some(130)).unwrap();
            assert_eq!(batch.len(), 6);
            assert_eq!(batch[0].fingerprint, batch[1].fingerprint);
            assert_ne!(batch[0].id(), batch[1].id());
        }
        for case in 0..7 {
            let mut other = page(409, if case == 0 { 0 } else { 167 });
            match case {
                0 => (),
                1 => other.frame.window += 1,
                2 => other.layout.composer.top += 1,
                3 => other.frame.pixels.rgb[3 * (360 * 60 + 100)] ^= 1,
                4 => other.layout.chat.left -= 1,
                5 => other.frame.pixels.scale_y = 1.5,
                _ => other.frame.pixels.rgb[3 * 360 * 120..].fill(255),
            }
            let before = other.layout.chat;
            other.restore_history_crop(&previous);
            assert_eq!(other.layout.chat, before, "case {case}");
        }
    }
}
