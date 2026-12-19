//! Whether two screens follow each other when no message is whole on both of them (AA-201).
use crate::cursor::{chat::ChatMessage, controls::Rect, fingerprint::norm_name};

/// One message as a screen showed it, whole or cut by the screen edge.
#[derive(Clone)]
struct Outline {
    side: &'static str,
    kind: &'static str,
    sender: Option<String>,
    bounds: [i32; 4],
}

/// Everything one screen showed. The rows handed on leave out a message the screen edge cuts,
/// so between two photos that are each taller than half the screen there are screens with no
/// row at all: whatever the scroll step, the reader took them for a gap and read the group
/// again without end (测试1群, 2026-12-19: photos 681 pixels high in a chat of 981).
#[derive(Clone)]
pub struct Shown {
    visible: Rect,
    seen: Vec<Outline>,
    kept: Vec<Outline>,
}

fn outlines(messages: &[ChatMessage]) -> Vec<Outline> {
    messages
        .iter()
        .map(|m| Outline {
            side: m.side,
            kind: m.kind,
            sender: (!m.sender.is_empty() && !m.sender_cut).then(|| norm_name(&m.sender)),
            bounds: m.bounds,
        })
        .collect()
}

impl Shown {
    /// `seen` is what the screen was parsed into, `kept` the rows handed on from it.
    pub fn new(seen: &[ChatMessage], visible: Rect) -> Self {
        // The time labels between the messages come and go with the recognition: two screens
        // are not told apart by one, but one that both hand on is theirs in common.
        let mut seen = outlines(seen);
        seen.retain(|m| m.side != "center");
        Self { visible, seen, kept: vec![] }
    }
    pub fn keeping(mut self, kept: &[ChatMessage]) -> Self {
        self.kept = outlines(kept);
        self
    }

    /// `a` on this screen and `b` on the newer one, `down` pixels further up there, are one
    /// message: the edges both screens show agree, and an edge one of them hides is out of
    /// sight there.
    fn same(&self, a: &Outline, b: &Outline, down: i32) -> bool {
        a.sender.as_ref().zip(b.sender.as_ref()).is_none_or(|(x, y)| x == y) && self.placed(a, b, down)
    }
    fn placed(&self, a: &Outline, b: &Outline, down: i32) -> bool {
        let near = |x: i32, y: i32| (x - y).abs() <= 6;
        let [al, at, ar, ab] = a.bounds;
        let [bl, bt, br, bb] = b.bounds;
        let (bt, bb) = (bt + down, bb + down);
        a.side == b.side
            && a.kind == b.kind
            && near(al, bl)
            && near(ar, br)
            && if b.bounds[1] <= self.visible.top + 2 { at <= bt + 6 } else { near(at, bt) }
            && if ab >= self.visible.bottom - 3 { bb >= ab - 6 } else { near(ab, bb) }
    }

    fn keeps(&self, m: &Outline) -> bool {
        self.kept.iter().any(|k| k.bounds == m.bounds && k.kind == m.kind)
    }

    /// True when this screen continues `newer` upwards by the measured `shift` and the two have
    /// no whole message in common, only ones that at least one of them cuts. One of those has to
    /// be more than a sliver on both, and every message that must be on both screens has to be
    /// there, in its measured place: anything else is left to the matching of whole rows. So is
    /// a message this screen shows the top of and the newer one the bottom of: a step that long
    /// passed it without ever showing it whole, and it would be missing from what was read.
    pub fn continues(&self, newer: &Shown, shift: Option<i32>) -> bool {
        let Some(down) = shift.filter(|&d| d > 0) else { return false };
        if self.visible != newer.visible {
            return false;
        }
        let (top, bottom) = (self.visible.top, self.visible.bottom);
        let shared = |a: &Outline| newer.seen.iter().any(|b| self.same(a, b, down));
        let height = |m: &Outline| m.bounds[3] - m.bounds[1];
        self.seen.iter().any(|a| {
            let b = newer.seen.iter().find(|b| self.same(a, b, down));
            b.is_some_and(|b| height(a).min(height(b)) >= 24)
        })
            && self.seen.iter().filter(|a| a.bounds[1] - down > top + 8).all(shared)
            && newer
                .seen
                .iter()
                .filter(|b| b.bounds[3] + down < bottom - 9)
                .all(|b| self.seen.iter().any(|a| self.same(a, b, down)))
            // By place alone: a text read to the end twice may carry its sender's name twice read.
            && !self.kept.iter().any(|a| newer.kept.iter().any(|b| self.placed(a, b, down)))
            && !self.seen.iter().any(|a| {
                a.bounds[3] >= bottom - 3
                    && !self.keeps(a)
                    && newer.seen.iter().any(|b| b.bounds[1] <= top + 2 && !newer.keeps(b) && self.same(a, b, down))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CHAT: Rect = Rect { left: 0, top: 0, right: 1538, bottom: 981 };

    /// What a screen `up` pixels above the newest one shows of `world`: (kind, sender, left,
    /// right, top, bottom) at the newest screen's coordinates. Cut ones are not handed on.
    fn screen(world: &[(&'static str, &str, i32, i32, i32)], up: i32, top: i32) -> Shown {
        let seen: Vec<_> = world
            .iter()
            .filter_map(|&(kind, sender, right, y0, y1)| {
                let (t, b) = (y0 + up, y1 + up);
                (b > top + 12 && t < CHAT.bottom - 12).then(|| ChatMessage {
                    side: "left",
                    sender: if t < top + 25 { "" } else { sender }.into(),
                    kind,
                    text: String::new(),
                    bounds: [16, t.max(top), right, b.min(CHAT.bottom - 1)],
                    thumb: None,
                    fingerprint: String::new(),
                    cut: t < top || b >= CHAT.bottom - 1,
                    sender_cut: t < top + 25,
                    extra: json!({}),
                })
            })
            .collect();
        let kept: Vec<_> = seen.iter().filter(|m| !m.cut).cloned().collect();
        Shown::new(&seen, Rect { top, ..CHAT }).keeping(&kept)
    }

    /// The layout of that group: two photos of 681 pixels, then two texts.
    const WORLD: [(&str, &str, i32, i32, i32); 4] = [
        ("image", "甲", 398, -1288, -607),
        ("image", "甲", 398, -562, 119),
        ("text", "甲", 700, 164, 259),
        ("text", "甲", 640, 305, 400),
    ];

    #[test]
    fn fs_read_165_a_screen_where_every_photo_is_cut_continues_the_one_below() {
        for top in [0, 44] {
            for step in [51, 139, 400] {
                let (mut up, mut empty, mut apart, mut skipped) = (0, 0, 0, 0);
                while up < 1288 {
                    let (newer, older) = (screen(&WORLD, up, top), screen(&WORLD, up + step, top));
                    let common = older.kept.iter().any(|a| {
                        newer.kept.iter().any(|b| a.bounds[1] - b.bounds[1] == step && a.kind == b.kind)
                    });
                    // A photo no screen shows whole, its bottom on one and its top on the next.
                    let passed = WORLD.iter().any(|&(_, _, _, y0, y1)| y0 + up < top && y1 + up > top + 12 && y0 + up + step < CHAT.bottom - 12 && y1 + up + step >= CHAT.bottom - 1);
                    // Exactly the pairs that whole rows cannot join are joined here.
                    assert_eq!(older.continues(&newer, Some(step)), !common && !passed, "{top} {step} {up}");
                    skipped += usize::from(passed);
                    empty += usize::from(older.kept.is_empty());
                    apart += usize::from(!common);
                    up += step;
                }
                assert!(apart > 0 && (step == 400) == (skipped > 0) && (step == 400 || empty > 0), "{top} {step}");
            }
        }
    }

    #[test]
    fn fs_read_165_screens_that_do_not_fit_the_measured_shift_stay_apart() {
        let (newer, older) = (screen(&WORLD, 840, 0), screen(&WORLD, 979, 0));
        assert!(older.kept.is_empty());
        assert!(older.continues(&newer, Some(139)));
        for shift in [None, Some(-1), Some(0), Some(125), Some(153)] {
            assert!(!older.continues(&newer, shift), "{shift:?}");
        }
        // A notice appeared between the two screens.
        assert!(!screen(&WORLD, 979, 44).continues(&newer, Some(139)));
        // The same two photos, but another message where the older screen shows nothing.
        let mut other = newer.clone();
        other.seen.push(Outline { side: "left", kind: "text", sender: None, bounds: [16, 200, 400, 260] });
        assert!(!older.continues(&other, Some(139)));
        // Another student's photo of the same size in the same place.
        let mut world = WORLD;
        world[1].1 = "乙";
        assert!(!screen(&world, 979, 0).continues(&newer, Some(139)));
        // A notice in the middle of the chat that both screens show whole is a message in common:
        // put one after the other they would count it twice. 测试1群, 2026-12-19, "14:11".
        let label = |up: i32| {
            let mut m = screen(&WORLD, up, 0);
            let y = -590 + up;
            m.kept.extend(outlines(&[ChatMessage {
                side: "center", sender: String::new(), kind: "text", text: "14:11".into(), bounds: [750, y, 790, y + 11],
                thumb: None, fingerprint: "14:11".into(), cut: false, sender_cut: false, extra: json!({}),
            }]));
            m
        };
        assert!(!label(979).continues(&label(840), Some(139)));
        // Nothing but a time label on either screen.
        assert!(!screen(&[], 979, 0).continues(&screen(&[], 840, 0), Some(139)));
    }
}
