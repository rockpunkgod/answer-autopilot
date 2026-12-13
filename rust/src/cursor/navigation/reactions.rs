//! Detect two instances of the same animated reaction in an otherwise stationary chat.
//! Intake only. Never use this evidence for send receipts.
use super::controls::Rect;
use super::{Frame, Layout, Screen};
use crate::cursor::{
    chat::{self, ParsedChat},
    state,
    wecom::WindowId,
};
use image::RgbImage;
use serde_json::Value;
use std::sync::Arc;

/// A single successful bottom read can explain animation between sidebar scans.
/// This is never a read signature, an anchor or evidence that a badge was read.
pub(crate) struct ReactionView {
    group: String,
    window: WindowId,
    layout: Layout,
    scale: (f64, f64),
    title: RgbImage,
    image: Arc<RgbImage>,
    pair: [Rect; 2],
}

impl ReactionView {
    pub(crate) fn from_read(group: &str, screen: &Screen) -> Option<Self> {
        let mut pair = screen.reactions?;
        // still() proves both inclusive edges. Convert only when that exact
        // box was independently verified, keeping motion() boxes half-open.
        if screen
            .plain
            .as_ref()
            .is_some_and(|parsed| still(&screen.bitmap, screen.layout.chat, parsed) == Some(pair))
        {
            for rect in &mut pair {
                rect.right += 1;
                rect.bottom += 1;
            }
        }
        let pixels = &screen.frame.pixels;
        Some(Self {
            group: group.into(),
            window: screen.frame.window,
            layout: screen.layout,
            scale: (pixels.scale_x, pixels.scale_y),
            title: chat::frame_crop(pixels, screen.layout.header).ok()?,
            image: screen.bitmap.clone(),
            pair,
        })
    }

    pub(crate) fn unchanged_or_animated(
        &self,
        group: &str,
        frame: &Frame,
        layout: Layout,
        image: &RgbImage,
    ) -> bool {
        let pixels = &frame.pixels;
        if group != self.group
            || frame.window != self.window
            || layout.chat != self.layout.chat
            || layout.header != self.layout.header
            || layout.composer != self.layout.composer
            || layout.sidebar != self.layout.sidebar
            || layout.background != self.layout.background
            || (pixels.scale_x, pixels.scale_y) != self.scale
            || !chat::frame_crop(pixels, layout.header).is_ok_and(|title| title == self.title)
        {
            return false;
        }
        if image == self.image.as_ref() {
            return true;
        }
        // Match all changed rows at the original spacing without OCR tolerances.
        candidate(&self.image, image, layout.chat).is_some_and(|changes| {
            changes[1].top - changes[0].top == self.pair[1].top - self.pair[0].top
                && changes.into_iter().zip(self.pair).all(|(new, old)| {
                    new.left >= old.left
                        && new.right <= old.right
                        && new.top >= old.top
                        && new.bottom <= old.bottom
                })
        })
    }
}

/// All changed pixels must have an identical copy at one vertical offset, in
/// both frames. A newly arrived line, scrollbar or moved message invalidates it.
pub(super) fn motion(a: &RgbImage, b: &RgbImage, chat: Rect) -> Option<[Rect; 2]> {
    if a.dimensions() != b.dimensions() || a.width() < 160 || a.height() < 160 {
        return None;
    }
    let stride = a.width() as usize * 3;
    let mut changed = Vec::new();
    let (mut l, mut r) = (stride, 0);
    for (y, (x, z)) in a
        .as_raw()
        .chunks_exact(stride)
        .zip(b.as_raw().chunks_exact(stride))
        .enumerate()
    {
        if x == z {
            continue;
        }
        let end = x.iter().zip(z).rposition(|(u, v)| u != v)?;
        if end >= stride / 2 || changed.len() >= 720 {
            return None;
        }
        l = l.min(x.iter().zip(z).position(|(u, v)| u != v)?);
        r = r.max(end);
        changed.push(y);
    }
    if changed.len() < 64 || !changed.len().is_multiple_of(2) {
        return None;
    }
    let (top, bottom) = changed.split_at(changed.len() / 2);
    let dy = bottom[0] - top[0];
    let width = r / 3 + 1 - l / 3;
    let height = top.last()? + 1 - top[0];
    if !(60..=360).contains(&width)
        || !(60..=360).contains(&height)
        || width.abs_diff(height) > height / 2
        || dy < height + 20
    {
        return None;
    }
    for (&y, &other) in top.iter().zip(bottom) {
        if y + dy != other {
            return None;
        }
        for image in [a, b] {
            let line = |y: usize| &image.as_raw()[y * stride + l..=y * stride + r];
            if line(y) != line(other) {
                return None;
            }
        }
    }
    Some([top[0], bottom[0]].map(|y| Rect {
        left: chat.left + (l / 3) as i32,
        right: chat.left + (r / 3 + 1) as i32,
        top: chat.top + y as i32,
        bottom: chat.top + (y + height) as i32,
    }))
}

// At non-integer display scales the two copies of one animated sticker
// can be rasterized on different subpixel rows. Require two independent
// near-square change regions and the same moving silhouette. This is only
// a candidate until both OCR frames and the stationary text are verified.
fn scaled_pair(a: &RgbImage, b: &RgbImage, chat: Rect) -> Option<[Rect; 2]> {
    if a.dimensions() != b.dimensions()
        || a.width() < 320
        || a.height() < 320
        || chat.right - chat.left != a.width() as i32
        || chat.bottom - chat.top != a.height() as i32
    {
        return None;
    }
    let stride = a.width() as usize * 3;
    let mut rows = Vec::new();
    for (y, (x, z)) in a
        .as_raw()
        .chunks_exact(stride)
        .zip(b.as_raw().chunks_exact(stride))
        .enumerate()
    {
        if x == z {
            continue;
        }
        if rows.len() >= 720 || x[stride / 2..] != z[stride / 2..] {
            return None;
        }
        let left = x.iter().zip(z).position(|(a, b)| a != b)? / 3;
        let right = x.iter().zip(z).rposition(|(a, b)| a != b)? / 3;
        if right - left >= 360 {
            return None;
        }
        rows.push((y, left, right));
    }
    if rows.len() < 160 {
        return None;
    }
    let (at, gap) = rows
        .windows(2)
        .enumerate()
        .map(|(i, r)| (i + 1, r[1].0 - r[0].0))
        .max_by_key(|x| x.1)?;
    if gap < 20 {
        return None;
    }
    let bbox = |slice: &[(usize, usize, usize)]| -> Option<Rect> {
        if slice.len() < 80 {
            return None;
        }
        let left = slice.iter().map(|r| r.1).min()?;
        let top = slice.first()?.0;
        let width = slice.iter().map(|r| r.2).max()? + 1 - left;
        let height = slice.last()?.0 + 1 - top;
        if !(120..=360).contains(&height)
            || !(120..=360).contains(&width)
            || width.abs_diff(height) > height / 5
        {
            return None;
        }
        Some(Rect {
            left: chat.left + left as i32,
            top: chat.top + top as i32,
            right: chat.left + (left + width) as i32,
            bottom: chat.top + (top + height) as i32,
        })
    };
    let first = bbox(&rows[..at])?;
    let second = bbox(&rows[at..])?;
    if first.left != second.left || first.right != second.right {
        return None;
    }
    let changed = |x: usize, y: usize| {
        let i = y * stride + x * 3;
        a.as_raw()[i..i + 3] != b.as_raw()[i..i + 3]
    };
    let count = |rows: &[(usize, usize, usize)]| {
        rows.iter()
            .map(|&(y, l, r)| (l..=r).filter(|&x| changed(x, y)).count())
            .sum::<usize>()
    };
    let (n, m) = (count(&rows[..at]), count(&rows[at..]));
    if n.min(m) < 1024 || n.abs_diff(m) * 10 > n.max(m) {
        return None;
    }
    // A vertical resample can add one antialiased line. An independent
    // change just above or below a sticker is not part of the animation.
    let offset = rows[at].0 - rows[0].0;
    let top = rows[0];
    if (top.1, top.2) != (rows[at].1, rows[at].2)
        || (first.bottom - first.top).abs_diff(second.bottom - second.top) > 1
    {
        return None;
    }
    for (row, other) in [(rows[at - 1], *rows.last()?), (*rows.last()?, rows[at - 1])] {
        if (row.1..=row.2).any(|x| {
            changed(x, row.0) && !(0..=2).any(|i| changed(x, other.0 - i))
        }) {
            return None;
        }
    }

    // A similar silhouette alone is insufficient. Compare the colours
    // at the same offset in both captures, including before the change.
    let mut overlap = 0;
    let mut similar = 0;
    for &(y, l, r) in &rows[..at] {
        if y + offset >= b.height() as usize {
            break;
        }
        for x in l..=r {
            if changed(x, y) && changed(x, y + offset) {
                overlap += 1;
                let i = y * stride + x * 3;
                let j = i + offset * stride;
                if [a.as_raw(), b.as_raw()].iter().all(|im| {
                    (0..3).all(|k| im[i + k].abs_diff(im[j + k]) <= 48)
                }) {
                    similar += 1;
                }
            }
        }
    }
    // A damaged pixel on otherwise identical artwork is not resampling.
    (overlap * 10 >= n.max(m) * 9
        && similar * 100 >= overlap * 99
        && n.min(m).saturating_sub(overlap) >= 64)
        .then_some([first, second])
}

pub(super) fn candidate(a: &RgbImage, b: &RgbImage, chat: Rect) -> Option<[Rect; 2]> {
    motion(a, b, chat).or_else(|| scaled_pair(a, b, chat))
}

// Animated artwork sometimes contributes a short OCR token on another line.
// Only consider it inside a pixel-proven pair, never on ordinary student text.
fn words(s: &str) -> Option<String> {
    let mut letters = String::new();
    let mut noise = 0;
    for c in s.chars().filter(|c| !c.is_whitespace()) {
        if matches!(c, '0' | 'O' | 'o') {
            noise += 1;
        } else if ('\u{4e00}'..='\u{9fff}').contains(&c) {
            letters.push(c);
        } else {
            return None;
        }
    }
    ((noise == 0 || noise == 2 && s.contains('\n'))
        && (2..=6).contains(&letters.chars().count())
        && crate::intake_text::bare_ack(&letters))
    .then_some(letters)
}

fn covers(rect: Rect, bounds: [i32; 4]) -> bool {
    // The transparent left edge of the artwork can retract while the
    // row's baseline stays fixed. Bound that inset by the width of the pair.
    let inset = (rect.right.abs_diff(rect.left) / 16).clamp(4, 16);
    rect.left.abs_diff(bounds[0]) <= inset
        && rect.right.abs_diff(bounds[2]) <= 4
        && rect.top.abs_diff(bounds[1]) <= 4
        && rect.bottom.abs_diff(bounds[3]) <= 4
}

pub(super) fn stationary(pair: [Rect; 2], a: &ParsedChat, b: &ParsedChat) -> bool {
    if a.jump
        || b.jump
        || a.unread_above.is_some()
        || b.unread_above.is_some()
        || a.chat != b.chat
        || a.messages.len() != b.messages.len()
    {
        return false;
    }
    let mut found = 0;
    let mut landmarks = std::collections::BTreeSet::new();
    let mut reaction = None;
    for (old, new) in a.messages.iter().zip(&b.messages) {
        if old.side != new.side
            || old.sender != new.sender
            || old.kind != new.kind
            || old.cut != new.cut
            || old.sender_cut != new.sender_cut
        {
            return false;
        }
        if found < 2 && covers(pair[found], new.bounds) {
            let Some(label) = words(&new.text) else {
                return false;
            };
            if !covers(pair[found], old.bounds)
                || new.side != "left"
                || new.kind != "text"
                || new.sender.is_empty()
                || new.sender_cut
                || new.cut
                || words(&old.text).as_ref() != Some(&label)
                || reaction.as_ref().is_some_and(|first| first != &label)
            {
                return false;
            }
            reaction = Some(label);
            found += 1;
        } else {
            if old.bounds != new.bounds
                || old.text != new.text
                || old.fingerprint != new.fingerprint
            {
                return false;
            }
            if new.kind == "text"
                && new.side != "center"
                && !new.cut
                && new.fingerprint.chars().count() >= 12
            {
                landmarks.insert(&new.fingerprint);
            }
        }
    }
    found == 2 && landmarks.len() >= 2
}

/// A partial animation may change only an inset of the artwork. Require
/// independently verified twins in both captures and an exact match for
/// all other messages. Never use this to decide a send receipt.
pub(super) fn verified_motion(
    changes: [Rect; 2],
    old: &RgbImage,
    new: &RgbImage,
    a: &ParsedChat,
    b: &ParsedChat,
) -> Option<[Rect; 2]> {
    if stationary(changes, a, b) {
        return Some(changes);
    }
    if a.unread_above.is_some() || b.unread_above.is_some() || a.chat != b.chat {
        return None;
    }
    let prior = still(old, a.chat, a)?;
    let current = still(new, b.chat, b)?;
    let inside = |pair: [Rect; 2]| {
        // motion uses a half-open range, still proves both inclusive edges.
        pair[1].top - pair[0].top == changes[1].top - changes[0].top
            && changes.iter().zip(pair).all(|(area, full)| {
                area.left >= full.left
                    && area.top >= full.top
                    && area.right - 1 <= full.right
                    && area.bottom - 1 <= full.bottom
            })
    };
    ((inside(prior) || inside(current)) && stationary(current, a, b)).then_some(current)
}

/// Two identical scroll captures can sample the same frame of an animation.
/// Use only two full, pixel-identical square reactions on an already confirmed
/// screen. This cannot establish that scrolling has finished.
pub(super) fn still(image: &RgbImage, chat: Rect, parsed: &ParsedChat) -> Option<[Rect; 2]> {
    if parsed.chat != chat
        || chat.right - chat.left != image.width() as i32
        || chat.bottom - chat.top != image.height() as i32
    {
        return None;
    }
    let mut candidates = parsed.messages.iter().filter(|m| {
        let [l, t, r, b] = m.bounds;
        let (w, h) = (r - l + 1, b - t + 1);
        m.side == "left"
            && m.kind == "text"
            && l >= chat.left
            && t >= chat.top
            && b < chat.bottom
            && r <= chat.left + image.width() as i32 / 2
            && (96..=360).contains(&w)
            && (96..=360).contains(&h)
            && (w - h).abs() <= h / 5
            && words(&m.text).is_some()
    });
    let (one, two) = (candidates.next()?, candidates.next()?);
    let [l, t, r, b] = one.bounds;
    let [x, y, z, end] = two.bounds;
    if candidates.next().is_some()
        || one.sender != two.sender
        || (l, r, b - t) != (x, z, end - y)
        || y < b + 20
    {
        return None;
    }
    let pair = [one, two].map(|m| {
        let [left, top, right, bottom] = m.bounds;
        Rect {
            left,
            top,
            right,
            bottom,
        }
    });
    if !stationary(pair, parsed, parsed) {
        return None;
    }
    let line = |row: i32| {
        let i = ((row - chat.top) as usize * image.width() as usize + (l - chat.left) as usize) * 3;
        &image.as_raw()[i..i + (r - l + 1) as usize * 3]
    };
    let mut drawn = 0;
    for row in t..=b {
        let a = line(row);
        if a != line(row + (y - t)) {
            return None;
        }
        let pixels = a.as_chunks::<3>().0;
        drawn += usize::from(pixels.iter().any(|&pixel| pixel != pixels[0]));
    }
    (drawn >= 64).then_some(pair)
}

// A window redraw can shift the entire message list by a few pixels.
// Compare both clocks and bubbles, never individual drifting landmarks.
fn uniform_drift(old: &[Value], current: &[Value]) -> Option<bool> {
    let (mut min, mut max) = (i64::MAX, i64::MIN);
    for (a, b) in old.iter().zip(current) {
        let dy = a["y"].as_i64()?.checked_sub(b["y"].as_i64()?)?;
        if !(-6..=6).contains(&dy) {
            return Some(false);
        }
        min = min.min(dy);
        max = max.max(dy);
    }
    Some(min.abs_diff(max) <= 1)
}

fn same_text(prev: &Value, now: &Value) -> bool {
    let compact = |c: &char| !c.is_whitespace();
    prev["text"] == now["text"]
        || now["side"] == "right"
            && now["kind"] == "text"
            && now["cut"] != true
            && now["fingerprint"]
                .as_str()
                .is_some_and(|s| s.chars().count() >= 12)
            && prev["text"]
                .as_str()
                .zip(now["text"].as_str())
                .is_some_and(|(a, b)| a.chars().filter(compact).eq(b.chars().filter(compact)))
}

/// Match an entire saved first screen at consistent coordinates. Never consume a
/// suffix added after it, even if it contains another copy of the same sticker.
pub(crate) fn anchor(
    pair: [Rect; 2],
    saved: &Value,
    visible: &[Value],
    at: &str,
    expected: usize,
) -> Option<usize> {
    let old = saved["cursor_state"]["observations"].as_array()?;
    let prefix = visible.get(..old.len())?;
    // Appending a student message may reflow a previous teacher paragraph
    // while the group is open (no badge). All student rows, times, text
    // and both motion-proven reaction positions must still match.
    let added = visible[old.len()..]
        .iter()
        .filter(|m| m["side"] == "left")
        .count();
    let suffix_confirmed = added > 0 && (expected == 0 || added == expected);
    let current = state::observations(prefix, at, 0);
    let aligned = uniform_drift(old, &current)?;
    let mut found = 0;
    let mut landmarks = std::collections::BTreeSet::new();
    let mut reaction = None;
    for ((prev, now), msg) in old.iter().zip(&current).zip(prefix) {
        if ["kind", "side", "sender", "cut", "sender_cut", "clock"]
            .iter()
            .any(|&k| prev[k] != now[k])
            || crate::cursor::read_quote::conflict(prev, now)
            || !aligned
                && prev["y"].as_i64()?.abs_diff(now["y"].as_i64()?) > 4
                && !(suffix_confirmed
                    && now["side"] == "right"
                    && now["kind"] == "text"
                    && now["fingerprint"].as_str()?.chars().count() >= 12)
        {
            return None;
        }
        if found < 2
            && covers(
                pair[found],
                serde_json::from_value(msg["box"].clone()).ok()?,
            )
        {
            let label = words(now["text"].as_str()?)?;
            if now["side"] != "left"
                || now["kind"] != "text"
                || now["cut"] == true
                || now["sender_cut"] == true
                || now["sender"].as_str()?.is_empty()
                || now["clock"].as_str()?.is_empty()
                || words(prev["text"].as_str()?).as_ref() != Some(&label)
                || reaction.as_ref().is_some_and(|first| first != &label)
            {
                return None;
            }
            reaction = Some(label);
            found += 1;
        } else {
            if now["fingerprint"] != prev["fingerprint"] || !same_text(prev, now) {
                return None;
            }
            if now["side"] == "center" && now["clock"].is_null() {
                return None;
            }
            if now["kind"] == "text"
                && now["side"] != "center"
                && now["cut"] != true
                && now["fingerprint"].as_str()?.chars().count() >= 12
            {
                landmarks.insert(now["fingerprint"].as_str()?);
            }
        }
    }
    (found == 2 && landmarks.len() >= 2).then(|| old.len() - 1)
}

/// A re-read of an older teacher paragraph can invalidate the full prefix.
/// If the generic match then lands on a *later* copy of the same two student
/// messages, prefer the matching question and reaction at the motion site.
pub(crate) fn repeated_tail(
    pair: [Rect; 2],
    saved: &Value,
    visible: &[Value],
    at: &str,
    candidate: usize,
) -> Option<usize> {
    let old = saved["cursor_state"]["observations"].as_array()?;
    let [.., question, reply] = old.as_slice() else {
        return None;
    };
    let end = visible
        .get(..candidate.checked_sub(1)?)?
        .iter()
        .position(|m| serde_json::from_value(m["box"].clone()).is_ok_and(|b| covers(pair[1], b)))?;
    let observed = state::observations(visible, at, 0);
    let clean = |m: &Value| {
        m["side"] == "left"
            && m["kind"] == "text"
            && m["sender"] == reply["sender"]
            && m["cut"] != true
            && m["sender_cut"] != true
    };
    if reply["clock"].as_str()?.is_empty()
        || reply["sender"].as_str()?.is_empty()
        || !clean(question)
        || !clean(reply)
        || question["fingerprint"].as_str()?.is_empty()
        || crate::intake_text::bare_ack(question["text"].as_str()?)
    {
        return None;
    }
    let label = words(reply["text"].as_str()?)?;
    let matches = |rows: &[Value]| {
        let [q, ack] = rows else {
            return false;
        };
        clean(q)
            && clean(ack)
            && q["clock"] == question["clock"]
            && ack["clock"] == reply["clock"]
            && q["text"] == question["text"]
            && q["fingerprint"] == question["fingerprint"]
            && !crate::cursor::read_quote::conflict(question, q)
            && ack["text"].as_str().and_then(words).as_ref() == Some(&label)
    };
    // If the saved screen already contained both copies, moving its
    // boundary back to the first one would re-ingest the second.
    // Punctuation can change between OCR passes. For the veto we need
    // only the normalized question and the same speaker, time and reaction.
    if old[..old.len() - 1].windows(2).any(|rows| {
        let (q, ack) = (&rows[0], &rows[1]);
        q["side"] == "left"
            && ack["side"] == "left"
            && q["sender"] == question["sender"]
            && ack["sender"] == reply["sender"]
            && q["clock"] == question["clock"]
            && ack["clock"] == reply["clock"]
            && q["fingerprint"] == question["fingerprint"]
            && !crate::cursor::read_quote::conflict(question, q)
            && (ack["fingerprint"] == reply["fingerprint"]
                || ack["text"].as_str().and_then(words).as_ref() == Some(&label))
    }) {
        return None;
    }
    for last in [end, candidate] {
        if !matches(observed.get(last.checked_sub(1)?..=last)?) {
            return None;
        }
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::chat::ChatMessage;
    use image::Rgb;
    use serde_json::json;

    const AT: &str = "2026-01-02T08:35:00+09:00";
    const CHAT: Rect = Rect {
        left: 35,
        top: 70,
        right: 435,
        bottom: 670,
    };
    fn frame(noisy: bool) -> (RgbImage, ParsedChat) {
        let image = RgbImage::from_fn(400, 600, |x, y| {
            let sticker = (20..120).contains(&x) && (100..200).contains(&(y % 300));
            Rgb(if sticker && noisy {
                [80, (y % 300) as u8, x as u8]
            } else {
                [200; 3]
            })
        });
        let messages = [
            ("center", "08:20", 5),
            ("right", "合成讲解一的完整长段落作为首个标志", 40),
            ("left", if noisy { "谢\n0O 谢" } else { "谢谢" }, 100),
            ("center", "08:28", 240),
            ("right", "合成讲解二是另一条完全独立的长消息", 300),
            ("center", "08:32", 350),
            ("left", if noisy { "谢谢\n00" } else { "谢谢" }, 400),
        ]
        .into_iter()
        .map(|(side, text, y)| ChatMessage {
            side,
            sender: if side == "left" { "甲" } else { "" }.into(),
            kind: "text",
            text: text.into(),
            fingerprint: text.into(),
            bounds: if side == "left" {
                [55, y + 70, 155, y + 170]
            } else {
                [251, y + 70, 400, y + 92]
            },
            thumb: None,
            cut: false,
            sender_cut: false,
            extra: json!({}),
        })
        .collect();
        (
            image,
            ParsedChat {
                chat: CHAT,
                messages,
                jump: false,
                unread_above: None,
            },
        )
    }

    impl ReactionView {
        pub(crate) fn sample() -> (Screen, Frame) {
            let (a, old) = frame(false);
            let (b, new) = frame(true);
            let pair = motion(&a, &b, CHAT).unwrap();
            assert!(stationary(pair, &old, &new));
            let window = |im: &RgbImage| {
                let mut pixels = RgbImage::new(480, 700);
                image::imageops::replace(&mut pixels, im, CHAT.left.into(), CHAT.top.into());
                Frame {
                    window: 17,
                    pixels: crate::cursor::pixels::Pixels {
                        width: 480,
                        height: 700,
                        scale_x: 1.,
                        scale_y: 1.,
                        rgb: pixels.into_raw(),
                    },
                }
            };
            let screen = Screen {
                frame: window(&b),
                layout: Layout {
                    chat: CHAT,
                    header: Rect {
                        top: 1,
                        left: 35,
                        right: 435,
                        bottom: 70,
                    },
                    sidebar: Rect::default(),
                    composer: Rect::default(),
                    background: [200; 3],
                },
                bitmap: Arc::new(b),
                plain: Some(new),
                reactions: Some(pair),
                label_group: None,
            };
            (screen, window(&a))
        }
    }

    #[test]
    fn fs_read_132_resampled_twin_motion_does_not_hide_other_changes() {
        let (mut old, mut a) = frame(true);
        let (mut new, mut b) = frame(true);
        for m in [&mut a, &mut b] {
            for (id, y) in [(2, 100), (6, 400)] {
                m.messages[id].bounds = [55, 70 + y, 195, 70 + y + 140];
                m.messages[id].text = "谢谢".into();
            }
        }
        for y in 0..140 {
            for x in 0..140 {
                let spot = (x * 71 + y * 31) % 107;
                for oy in [100, 400] {
                    old.put_pixel(x + 20, y + oy, Rgb([201; 3]));
                    let change =
                        spot > 29 && !(oy == 400 && spot == 60) || (oy == 400 && spot == 11);
                    new.put_pixel(
                        x + 20,
                        y + oy,
                        if change {
                            Rgb([53, 51, 31])
                        } else {
                            Rgb([201; 3])
                        },
                    );
                }
            }
        }
        assert!(motion(&old, &new, CHAT).is_none());
        let prove = |frame: &RgbImage, chat: &ParsedChat| {
            let changes = candidate(&old, frame, CHAT)?;
            verified_motion(changes, &old, frame, &a, chat)
        };
        assert!(prove(&new, &b).is_some());
        for (x, y) in [
            (320, 250),
            (19, 101),
            (160, 139),
            (30, 0),
            (399, 599),
            (30, 280),
            (30, 99),
            (32, 399),
            (150, 241),
            (33, 541),
        ] {
            let mut changed = new.clone();
            changed.get_pixel_mut(x, y)[0] ^= 1;
            assert!(prove(&changed, &b).is_none(), "{x}/{y}");
        }
        let mut unrelated = new.clone();
        for y in 400..540 {
            for x in 20..160 {
                let px = unrelated.get_pixel_mut(x, y);
                if px[0] != 201 {
                    *px = Rgb([170, 100, 100]);
                }
            }
        }
        assert!(prove(&unrelated, &b).is_none());
        b.unread_above = Some(3);
        assert!(!stationary(candidate(&old, &new, CHAT).unwrap(), &b, &b));
        b.unread_above = None;
        b.messages[2].sender = "合成乙".into();
        assert!(prove(&new, &b).is_none());
        b.messages[2].sender = a.messages[2].sender.clone();
        b.messages[2].text = "谢谢，第 6 题呢".into();
        assert!(prove(&new, &b).is_none());
        b.messages[2].text = "谢谢".into();
        b.messages[4].text.push('新');
        assert!(prove(&new, &b).is_none());
        b.messages[4].text.pop();
        b.unread_above = Some(1);
        assert!(prove(&new, &b).is_none());
        b.unread_above = None;
        b.jump = true;
        assert!(prove(&new, &b).is_none());
        b.jump = false;
        // One changed edge pixel must not pass by trying a different offset.
        for y in 0..140 {
            for x in 0..140 {
                new.put_pixel(20 + x, 400 + y, *new.get_pixel(20 + x, 100 + y));
            }
        }
        new.get_pixel_mut(48, 440)[0] ^= 1;
        assert!(scaled_pair(&old, &new, CHAT).is_none());
    }

    #[test]
    fn fs_read_101_partial_animation_requires_two_proven_frames_and_matching_landmarks() {
        let (base, a) = frame(true);
        let (mut next, mut b) = frame(true);
        for y in (128..199).chain(428..499) {
            for x in 20..91 {
                next.put_pixel(x, y, Rgb([201, 32, 80]));
            }
        }
        let pair = motion(&base, &next, CHAT).unwrap();
        assert!(!stationary(pair, &a, &b));
        let expected = still(&next, CHAT, &b).unwrap();
        b.messages[2].text = "谢谢".into();
        b.messages[6].text = "谢谢".into();
        assert_eq!(verified_motion(pair, &base, &next, &a, &b), Some(expected));
        let backwards = motion(&next, &base, CHAT).unwrap();
        assert_eq!(
            verified_motion(backwards, &next, &base, &b, &a),
            Some(expected)
        );

        let check = |chat: &ParsedChat| verified_motion(pair, &base, &next, &a, chat).is_none();
        b.jump = true;
        assert!(check(&b));
        b.jump = false;
        b.unread_above = Some(1);
        assert!(check(&b));
        b.unread_above = None;
        b.messages[2].cut = true;
        assert!(check(&b));
        b.messages[2].cut = false;
        b.messages[2].sender = "乙".into();
        assert!(check(&b));
        b.messages[2].sender = "甲".into();
        b.messages[6].text = "谢谢？".into();
        assert!(check(&b));
        b.messages[6].text = "谢谢".into();
        b.messages[1].text.push('新');
        assert!(check(&b));
        b.messages[1].text.pop();
        assert!(!check(&b));

        // Identical changes outside both proven squares must not be ignored.
        let mut outside = next.clone();
        for y in [125, 425] {
            outside.put_pixel(19, y, Rgb([9, 9, 9]));
        }
        let larger = motion(&base, &outside, CHAT).unwrap();
        assert!(verified_motion(larger, &base, &outside, &a, &b).is_none());
        // One nonidentical pixel at an unchanged corner invalidates the pair.
        let mut damaged = base.clone();
        damaged.put_pixel(120, 200, Rgb([22, 22, 22]));
        next.put_pixel(120, 200, Rgb([22, 22, 22]));
        let unchanged = motion(&damaged, &next, CHAT).unwrap();
        assert!(verified_motion(unchanged, &damaged, &next, &a, &b).is_none());
        next.put_pixel(259, 290, Rgb([11, 11, 11]));
        assert!(motion(&base, &next, CHAT).is_none());
    }

    #[test]
    fn fs_read_078_require_the_same_title_geometry_and_only_confirmed_pixels() {
        let (mut read, mut scan) = ReactionView::sample();
        let inclusive = ReactionView::from_read("fixture", &read).unwrap();
        read.plain = None;
        let view = ReactionView::from_read("fixture", &read).unwrap();
        let layout = read.layout;
        let image = chat::frame_crop(&scan.pixels, CHAT).unwrap();
        let same = |f: &Frame, l, im: &RgbImage| view.unchanged_or_animated("fixture", f, l, im);
        assert!(same(&scan, layout, &image));
        assert!(!view.unchanged_or_animated("other", &scan, layout, &image));
        scan.window += 1;
        assert!(!same(&scan, layout, &image));
        scan.window -= 1;
        scan.pixels.scale_x = 1.25;
        assert!(!same(&scan, layout, &image));
        scan.pixels.scale_x = 1.;
        let mut changed = layout;
        changed.composer.top += 1;
        assert!(!same(&scan, changed, &image));
        let title = (scan.pixels.width * 30 + 45) * 3;
        scan.pixels.rgb[title] ^= 1;
        assert!(!same(&scan, layout, &image));
        scan.pixels.rgb[title] ^= 1;
        for (x, y) in [
            (119, 199),
            (120, 150),
            (62, 200),
            (6, 130),
            (0, 0),
            (399, 599),
            (200, 350),
        ] {
            let mut changed = image.clone();
            changed.put_pixel(x, y, Rgb([0; 3]));
            assert!(!same(&scan, layout, &changed), "{x},{y}");
        }
        // Identical changes one pixel beyond both edges still invalidate the proof.
        for (x, y) in [(120, 150), (42, 200), (19, 120), (28, 99)] {
            let mut changed = image.clone();
            for row in [y, y + 300] {
                changed.put_pixel(x, row, Rgb([50; 3]));
            }
            assert!(motion(&read.bitmap, &changed, CHAT).is_some());
            assert!(!same(&scan, layout, &changed));
            assert_eq!(
                inclusive.unchanged_or_animated("fixture", &scan, layout, &changed),
                x == 120 || y == 200
            );
        }
        let mut spaced = view;
        spaced.pair[1].top -= 1;
        assert!(!spaced.unchanged_or_animated("fixture", &scan, layout, &image));
        read.reactions = None;
        assert!(ReactionView::from_read("fixture", &read).is_none());
    }

    #[test]
    fn fs_read_072_uniform_vertical_drift_preserves_only_the_old_animated_prefix() {
        let (a, old) = frame(false);
        let (b, new) = frame(true);
        let pair = motion(&a, &b, CHAT).unwrap();
        assert!(stationary(pair, &old, &new));
        let mut prior = old
            .messages
            .iter()
            .map(ChatMessage::record)
            .collect::<Vec<_>>();
        let mut view = new
            .messages
            .iter()
            .map(ChatMessage::record)
            .collect::<Vec<_>>();
        for (i, row) in prior.iter_mut().enumerate() {
            for edge in [1, 3] {
                row["box"][edge] = json!(row["box"][edge].as_i64().unwrap() + 4 + (i % 2) as i64);
            }
            if row["side"] == "right" {
                row["text"] = json!(row["text"].as_str().unwrap().replace("合成", "合 成"));
            }
        }
        let saved = json!({"cursor_state":state::captured(&prior, AT, &[])});
        let last = view.len() - 1;
        assert_eq!(anchor(pair, &saved, &view, AT, 0), Some(last));
        let same_frame = still(&b, CHAT, &new).unwrap();
        assert_eq!(anchor(same_frame, &saved, &view, AT, 0), Some(last));
        let mut quoted = view.clone();
        quoted[4]["side"] = json!("left");
        quoted[4]["sender"] = json!("乙");
        quoted[4]["fingerprint"] = json!("合成内容较长的同文问题|前文完全相同的引用");
        quoted[4]["extra"] = json!({"quote":{"sender":"甲","text":"前文完全相同的引用 11"}});
        let snapshot = json!({"cursor_state":state::captured(&quoted, AT, &[])});
        assert_eq!(anchor(pair, &snapshot, &quoted, AT, 0), Some(last));
        quoted[4]["extra"]["quote"]["text"] = json!("前文完全相同的引用 12");
        assert_eq!(anchor(pair, &snapshot, &quoted, AT, 0), None);
        assert!(still(&a, CHAT, &old).is_none());
        for (x, y) in [(42, 420), (120, 420), (42, 500)] {
            let mut changed = b.clone();
            changed.put_pixel(x, y, Rgb([7; 3]));
            assert!(still(&changed, CHAT, &new).is_none(), "{x},{y}");
        }
        let (_, mut outside) = frame(true);
        outside.messages[last].bounds[3] = CHAT.bottom;
        assert!(still(&b, CHAT, &outside).is_none());
        let (_, mut different) = frame(true);
        different.messages[last].sender = "乙".to_owned();
        assert!(still(&b, CHAT, &different).is_none());
        let mut question = view[last].clone();
        question["text"] = json!("第十二题能再讲一下吗");
        view.push(question);
        assert_eq!(anchor(pair, &saved, &view, AT, 1), Some(last));
        view.pop();
        for (index, key, value) in [
            (1, "text", json!("合成讲解一的完整长段落作为首个标志？")),
            (1, "fingerprint", json!("不同讲解")),
            (2, "text", json!("谢谢 12")),
            (2, "sender", json!("乙")),
            (3, "text", json!("08:29")),
            (last, "text", json!("谢 谢？")),
        ] {
            let mut other = view.clone();
            other[index][key] = value;
            assert!(
                anchor(pair, &saved, &other, AT, 0).is_none(),
                "{index} {key}"
            );
        }
        let mut shifted = saved.clone();
        shifted["cursor_state"]["observations"][last]["y"] = json!(470);
        assert!(anchor(pair, &shifted, &view, AT, 0).is_none());
    }

    #[test]
    fn fs_read_069_only_stationary_twin_reactions_can_match_saved_chat() {
        let (a, old) = frame(false);
        let (b, new) = frame(true);
        let pair = motion(&a, &b, CHAT).unwrap();
        assert!(stationary(pair, &old, &new));
        assert!(motion(&a, &a, CHAT).is_none());
        for (x, y) in [(15, 50), (31, 161), (350, 589)] {
            let mut moved = b.clone();
            moved.put_pixel(x, y, Rgb([1; 3]));
            assert!(motion(&a, &moved, CHAT).is_none());
        }
        let records = |chat: &ParsedChat| {
            chat.messages
                .iter()
                .map(ChatMessage::record)
                .collect::<Vec<_>>()
        };
        let saved = json!({"cursor_state":state::captured(&records(&old),AT,&[])});
        let mut view = records(&new);
        let last = view.len() - 1;
        assert_eq!(anchor(pair, &saved, &view, AT, 0), Some(last));
        for text in ["请再讲第十二空", "谢谢", "谢谢，12题呢"] {
            let mut suffix = view[last].clone();
            suffix["text"] = json!(text);
            view.push(suffix);
            assert_eq!(anchor(pair, &saved, &view, AT, 0), Some(last));
            view.pop();
        }
        assert!(anchor(pair, &saved, &view, "2026-01-03T08:35:00+09:00", 0).is_none());
        let (_, mut inset) = frame(true);
        inset.messages[2].bounds[0] += 6;
        assert!(stationary(pair, &old, &inset));
        assert_eq!(anchor(pair, &saved, &records(&inset), AT, 0), Some(last));
        for variant in 0..10 {
            let (_, mut bad) = frame(true);
            match variant {
                0 => bad.messages[2].sender = "乙".into(),
                1 => bad.messages[last].text = "谢谢，12题呢".into(),
                2 => bad.messages[3].text = "08:29".into(),
                3 => bad.messages[4].bounds[1] += 12,
                4 => bad.messages[last].sender_cut = true,
                5 => bad.messages[2].cut = true,
                6 => bad.messages[last].text = "谢谢12".into(),
                7 => bad.messages[4].text.push('新'),
                8 => bad.messages[last].text = "谢谢\n12".into(),
                _ => {
                    bad.messages.remove(3);
                }
            }
            assert!(!stationary(pair, &old, &bad), "variant {variant}");
            assert!(
                anchor(pair, &saved, &records(&bad), AT, 0).is_none(),
                "variant {variant}"
            );
        }
        let (_, mut jump) = frame(true);
        jump.jump = true;
        assert!(!stationary(pair, &old, &jump));
        let mut short = records(&old);
        short[last - 1] = json!({"sender":"甲","side":"left","kind":"text","text":"第几题","fingerprint":"第几题","box":[55,410,154,450]});
        let original = json!({"cursor_state":state::captured(&short,AT,&[])});
        short.extend_from_within(last - 1..=last);
        short[last + 1]["box"] = json!([55, 580, 154, 610]);
        short[last + 2]["box"] = json!([55, 620, 154, 660]);
        assert_eq!(
            repeated_tail(pair, &original, &short, AT, last + 2),
            Some(last)
        );
        let both = json!({"cursor_state":state::captured(&short,AT,&[])});
        assert!(repeated_tail(pair, &both, &short, AT, last + 2).is_none());
        let mut punctuation = both.clone();
        punctuation["cursor_state"]["observations"][last - 1]["text"] = json!("第几题？");
        assert!(repeated_tail(pair, &punctuation, &short, AT, last + 2).is_none());
        let mut noisy = short.clone();
        noisy[last]["text"] = json!("谢谢\n00");
        assert!(repeated_tail(pair, &punctuation, &noisy, AT, last + 2).is_none());
        short[last + 1]["sender"] = json!("乙");
        assert!(repeated_tail(pair, &original, &short, AT, last + 2).is_none());
    }
}
