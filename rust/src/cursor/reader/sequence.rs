use super::*;
use crate::cursor::{
    fingerprint::{name_key_contains, name_similarity, norm_name},
    locator::clock_time,
    receipts,
};
use answer_vision::{photo_fragments, photos::same_picture};
use chrono::{Datelike, NaiveDate, TimeDelta};
use regex::Regex;
use std::{
    collections::BTreeSet,
    ops::Deref,
    sync::{Arc, LazyLock},
};
#[derive(Clone)]
pub struct Bubble {
    pub message: Arc<ChatMessage>,
    verified_name: Arc<std::sync::OnceLock<String>>,
    pub page: usize,
    pub(super) evidence_page: Option<usize>,
    pub slot: usize,
    // The original bounds stay valid for recording. The offset is used only while stitching.
    coordinate_page: usize,
    offset: i32,
    retained_conflict: bool,
    pinned: bool,
    pixels: Option<[u8; 32]>,
}
impl Deref for Bubble {
    type Target = ChatMessage;
    fn deref(&self) -> &ChatMessage {
        &self.message
    }
}
impl Bubble {
    pub fn name(&self) -> &str {
        self.verified_name
            .get()
            .map_or(self.message.sender.as_str(), String::as_str)
    }
    pub fn name_cut(&self) -> bool {
        self.verified_name.get().is_none() && self.message.sender_cut
    }
    pub fn record(&self) -> Value {
        let mut v = self.message.record();
        if let Some(name) = self.verified_name.get() {
            v["sender"] = json!(name);
            v["sender_cut"] = false.into();
            v["extra"]["sender_verified_overlap"] = true.into()
        }
        v
    }
    pub fn id(&self) -> (usize, usize) {
        (self.page, self.slot)
    }
}
pub fn wrap(messages: Vec<ChatMessage>, page: usize) -> Vec<Bubble> {
    messages
        .into_iter()
        .enumerate()
        // Drop only the proved line-number panel. Keep the original page
        // slot for photos, history stitching and attribution evidence.
        .filter(|(_, m)| !m.empty_code_panel())
        .map(|(slot, m)| Bubble {
            page,
            evidence_page: None,
            slot,
            coordinate_page: page,
            offset: 0,
            retained_conflict: false,
            pinned: false,
            pixels: None,
            message: Arc::new(m),
            verified_name: Arc::default(),
        })
        .collect()
}
type Viewport<'a> = (
    &'a image::RgbImage,
    crate::cursor::controls::Rect,
    crate::cursor::controls::Rect,
);

// Text can move one pixel within the rounded bubble when the window scrolls. Use the
// exact RGB bytes of all its ink only when there is clear padding on every side.
fn text_ink(im: &image::RgbImage, [l, t, r, b]: [u32; 4]) -> Option<[u32; 4]> {
    if r - l < 32 || b - t < 20 {
        return None;
    }
    let mid = t + (b - t) / 2;
    let fill = im.get_pixel(l + 4, mid).0;
    if im.get_pixel(r - 4, mid).0 != fill {
        return None;
    }
    let mut ink = [r, b, l, t];
    for y in t + 4..=b - 4 {
        for x in l + 4..=r - 4 {
            if im
                .get_pixel(x, y)
                .0
                .iter()
                .zip(fill)
                .any(|(&a, c)| a.abs_diff(c) > 24)
            {
                ink[0] = ink[0].min(x);
                ink[1] = ink[1].min(y);
                ink[2] = ink[2].max(x);
                ink[3] = ink[3].max(y);
            }
        }
    }
    (ink[0] < ink[2]
        && ink[1] < ink[3]
        && ink[0] > l + 6
        && ink[1] > t + 6
        && ink[2] < r - 6
        && ink[3] < b - 6)
        .then_some(ink)
}

pub fn wrap_viewport(
    messages: Vec<ChatMessage>,
    page: usize,
    (im, full, visible): Viewport<'_>,
) -> Vec<Bubble> {
    use sha2::{Digest, Sha256};
    let mut rows = wrap(messages, page);
    if visible.top <= full.top
        || full.right - full.left != im.width() as i32
        || full.bottom - full.top != im.height() as i32
    {
        return rows;
    }
    for m in &mut rows {
        let [l, t, r, b] = m.bounds;
        if l < full.left
            || t < visible.top
            || r >= full.right
            || b >= visible.bottom
            || r < l
            || b < t
        {
            continue;
        }
        let bounds = [
            (l - full.left) as u32,
            (t - full.top) as u32,
            (r - full.left) as u32,
            (b - full.top) as u32,
        ];
        let [l, t, r, b] = if m.kind == "text" {
            text_ink(im, bounds).unwrap_or(bounds)
        } else {
            bounds
        };
        let mut hash = Sha256::new();
        hash.update((r - l).to_le_bytes());
        for y in t..=b {
            let start = (im.width() as usize * y as usize + l as usize) * 3;
            hash.update(&im.as_raw()[start..start + (r - l + 1) as usize * 3]);
        }
        m.pixels = Some(hash.finalize().into());
    }
    rows
}

fn quote_conflict(a: &Bubble, b: &Bubble) -> bool {
    a.fingerprint.contains('|') && b.fingerprint.contains('|')
        && crate::cursor::read_quote::conflict(&a.record(), &b.record())
}

fn same_pinned_bubble(a: &Bubble, b: &Bubble) -> bool {
    a.kind == b.kind
        && a.side == b.side
        && !quote_conflict(a, b)
        && (!clean(a) || !clean(b) || a.name() == b.name())
        && (a.pixels.is_some() && a.pixels == b.pixels
            || !a.text.is_empty() && a.text == b.text && a.fingerprint == b.fingerprint)
}

/// Under a measured shift a photo keeps its slot but is drawn again, so its exact bytes can
/// differ by a pixel and a pinned view never matched it (AA-047, ticket 465). `Some(true)`: both
/// copies are whole, the picture hash agrees and the thumbnails match. `Some(false)`: the same
/// slot without matching thumbnails, or one copy cut by the viewport edge with its uncut edges in
/// the slot; that alone does not confirm the shift.
fn same_scrolled_photo(a: &Bubble, b: &Bubble, edge: impl Fn(usize) -> bool) -> Option<bool> {
    if a.kind != "image"
        || b.kind != "image"
        || a.side != b.side
        || clean(a) && clean(b) && a.name() != b.name()
        || !edge(0)
        || !edge(2)
    {
        return None;
    }
    if !a.cut && !b.cut {
        // Only a thumbnail that also matches confirms the measured shift.
        return (edge(1) && edge(3) && receipts::same(&a.record(), &b.record()))
            .then(|| match_photo(a, b));
    }
    (edge(1) || edge(3)).then_some(false)
}

/// Only a confirmed overlay changes the displacement measurement. A negative displacement
/// means the viewport moved towards newer messages while reading history (for example on arrival).
pub fn history_page(
    messages: Vec<ChatMessage>,
    page: usize,
    prior: Viewport<'_>,
    now: Viewport<'_>,
) -> (Vec<Bubble>, Option<i32>) {
    let (old, old_chat, old_visible) = prior;
    let (new, new_chat, new_visible) = now;
    let mut rows = wrap_viewport(messages, page, now);
    if old_visible == new_visible
        && old_chat == new_chat
        && old_visible.top > old_chat.top
        && old.dimensions() == new.dimensions()
        && old_visible.bottom == old_chat.bottom
    {
        let top = (old_visible.top - old_chat.top) as u32;
        if top < old.height() {
            let crop = |im: &image::RgbImage| {
                image::imageops::crop_imm(im, 0, top, im.width(), im.height() - top).to_image()
            };
            let (a, b) = (crop(old), crop(new));
            let shift = content_shift(&a, old_visible, &b, new_visible)
                .filter(|&d| d >= 0)
                .or_else(|| {
                    content_shift(&b, new_visible, &a, old_visible)
                        .filter(|&d| d > 1)
                        .map(|d| -d)
                })
                .or_else(|| {
                    sparse_content_shift(&a, old_visible, &b, new_visible).filter(|&d| d > 0)
                });
            for row in &mut rows {
                row.pinned = true;
            }
            return (rows, shift);
        }
    }
    // The same mostly blank page of narrow photos, in a group without a notice (测试1群, the
    // same three photos): there a single photo both screens show cannot join them unmeasured.
    let shift = content_shift(old, old_chat, new, new_chat)
        .or_else(|| sparse_content_shift(old, old_chat, new, new_chat).filter(|&d| d > 0));
    (rows, shift)
}

/// How far a pinned view moved, read from its rows when the pixel measurement gave none. A few
/// narrow photos on an otherwise blank page compare alike at many displacements, so the
/// measurement calls the page ambiguous; without it a pinned view asked for byte-equal copies,
/// which a redrawn photo never is, and three tall photos sent together were not read for half
/// an hour (27S 3群, 2026-12-18). Taken only from two or more different whole rows that end
/// the older page and begin the newer one, all moved down by the same amount. A text counts
/// only if it reads the same in both pages: the stitch pairs no other, and one read a
/// character differently would stand in the result twice.
fn landmark_shift(older: &[Bubble], newer: &[Bubble]) -> Option<i32> {
    let page = older.first()?.page;
    let head = newer
        .iter()
        .take_while(|m| m.coordinate_page.checked_add(1) == Some(page))
        .count();
    let newer = &newer[..head];
    let n = receipts::overlap(&records(older), &records(newer), false, false);
    let common = &older[older.len() - n..];
    if !distinct_landmarks(common) {
        return None;
    }
    let at = |b: &Bubble, i: usize| b.bounds[i] + if i % 2 == 1 { b.offset } else { 0 };
    let moved = common[0].bounds[1] - at(&newer[0], 1);
    (moved > 6
        && common.iter().zip(newer).all(|(a, b)| {
            a.kind == b.kind
                && a.side == b.side
                && !a.cut
                && !b.cut
                && (a.kind == "image" || same_pinned_bubble(a, b))
                && (0..4).all(|i| (a.bounds[i] - at(b, i) - if i % 2 == 1 { moved } else { 0 }).abs() <= 6)
        }))
    .then_some(moved)
}

/// Actual screen displacement and a matching message both establish the same physical slot.
/// Keep the latest view's coordinates for all retained rows, including those now off screen.
fn stitch_pinned(older: &[Bubble], newer: &[Bubble], shift: i32) -> Option<Vec<Bubble>> {
    let page = older.first()?.page;
    let n = newer
        .iter()
        .take_while(|m| m.coordinate_page.checked_add(1) == Some(page))
        .count();
    let mut projected = newer[..n].to_vec();
    for m in &mut projected {
        m.coordinate_page = page;
        m.offset += shift;
    }
    let edge = |a: &Bubble, b: &Bubble, i: usize| {
        (a.bounds[i] - b.bounds[i] - if i % 2 == 1 { b.offset } else { 0 }).abs() <= 6
    };
    let same_slot = |a: &Bubble, b: &Bubble| (0..4).all(|i| edge(a, b, i));
    let mut out = Vec::with_capacity(older.len() + newer.len());
    let mut witnessed = false;
    let mut names = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < older.len() && j < projected.len() {
        let (a, b) = (&older[i], &projected[j]);
        if same_slot(a, b) && quote_conflict(a, b) {
            // Matching a nearby landmark must not turn a disputed slot into
            // two incoming messages. Ask for the smaller scroll step.
            return None;
        }
        let photo = same_scrolled_photo(a, b, |i| edge(a, b, i));
        if same_slot(a, b) && same_pinned_bubble(a, b) || photo.is_some() {
            witnessed |= a.fingerprint.chars().count() >= 4 && a.kind != "image"
                || a.kind == "image" && a.pixels.is_some() && a.pixels == b.pixels
                || photo == Some(true);
            if a.side == "left" && clean(a) != clean(b) {
                let (known, unknown) = if clean(a) { (a, b) } else { (b, a) };
                names.push((unknown.verified_name.clone(), known.name().to_owned()));
            }
            // Keep the uncut copy; a verified name reaches it through the shared cell.
            out.push(if a.cut != b.cut {
                if a.cut { b.clone() } else { a.clone() }
            } else if clean(b) && !clean(a) {
                b.clone()
            } else {
                a.clone()
            });
            i += 1;
            j += 1;
        } else if a.bounds[1] <= b.bounds[1] + b.offset {
            out.push(a.clone());
            i += 1;
        } else {
            out.push(b.clone());
            j += 1;
        }
    }
    if !witnessed {
        return None;
    }
    for (cell, name) in names {
        let _ = cell.set(name);
    }
    out.extend_from_slice(&older[i..]);
    out.extend_from_slice(&projected[j..]);
    out.extend_from_slice(&newer[n..]);
    Some(out)
}
pub fn records(view: &[Bubble]) -> Vec<Value> {
    view.iter().map(|m| m.record()).collect()
}
fn distinct_landmarks(rows: &[Bubble]) -> bool {
    let mut keys = rows
        .iter()
        .filter(|m| !m.fingerprint.is_empty())
        .map(|m| (m.side, m.kind, &m.fingerprint));
    keys.next()
        .is_some_and(|first| keys.any(|key| key != first))
}
fn incoming(v: &Bubble) -> bool {
    v.side == "left"
        || v.side == "center" && read_anchor::recall(&v.text).is_some_and(|(mine, _)| !mine)
}
pub(super) fn counted(view: &[Bubble]) -> usize {
    // Two incompatible readings of a single measured slot do not prove
    // two unread messages. Keep both observations for the overlap check.
    view.iter().filter(|v| !v.retained_conflict && incoming(v)).count()
}
pub(super) fn unread_start(view: &[Bubble], count: usize) -> Option<usize> {
    view.iter()
        .enumerate()
        .rev()
        .filter(|(_, m)| !m.retained_conflict && incoming(m))
        .nth(count.checked_sub(1)?)
        .map(|(i, _)| i)
}
// A chat left open while waiting for bottom confirmation can gain messages
// without a new badge. Keep a short sequence of opaque keys, never message bodies.
fn incoming_keys(rows: &[Bubble], start: usize) -> impl Iterator<Item = Value> + '_ {
    use blake2::{Blake2b, Digest, digest::consts::U16};
    let hash = |s: &str| format!("{:x}", Blake2b::<U16>::digest(s.as_bytes()));
    rows.iter()
        .enumerate()
        .skip(start)
        .filter(|(_, m)| !m.retained_conflict && incoming(m))
        .map(move |(i, m)| {
            let recall = (m.side == "center")
                .then(|| read_anchor::recall(&m.text))
                .flatten();
            let who = recall
                .as_ref()
                .map(|(_, name)| name.clone())
                .unwrap_or_else(|| norm_name(m.name()));
            let mut key = json!({"sender":hash(&who), "kind":m.kind, "body":hash(&m.fingerprint)});
            if recall.is_some() {
                key["recall"] = true.into();
            }
            if m.fingerprint.contains('|') {
                crate::cursor::read_quote::remember(&m.record(), &mut key);
            }
            if let Some(prior) = i.checked_sub(1).and_then(|j| rows.get(j)) {
                key["before"] = hash(&format!(
                    "{}\0{}\0{}",
                    prior.side,
                    norm_name(prior.name()),
                    prior.fingerprint
                ))
                .into();
            }
            key
        })
}

// Keep up to the same number of observations as a saved cursor. A short
// repeated run is not a reliable prefix by itself.
pub(super) fn mixed_prefix(rows: &[Bubble], start: usize) -> Value {
    json!(incoming_keys(rows, start).take(32).collect::<Vec<_>>())
}

fn same_key(a: &Value, b: &Value) -> bool {
    ["body", "sender", "kind", "quote_key", "recall"]
        .iter()
        .all(|&k| a[k] == b[k])
}

// A named recall identifies a message even in a two-row request and ack.
// An OCR change requires two distinct, unchanged witnesses. A run of identical
// short rows must not stop the search before the actual first message.
fn compatible_prefix(part: &[Value], prefix: &[Value]) -> bool {
    let mut changed = part.iter().zip(prefix).filter(|(v, p)| !same_key(v, p));
    let Some((now, old)) = changed.next() else {
        return false;
    };
    if changed.next().is_some() || now["sender"] != old["sender"] || old["recall"] == true {
        return false;
    }
    if now["recall"] == true {
        return prefix.len() >= 2;
    }
    if now["kind"] != old["kind"] || now["quote_key"] != old["quote_key"] {
        return false;
    }
    let mut others = part
        .iter()
        .zip(prefix)
        .filter(|(v, p)| same_key(v, p))
        .map(|(v, _)| v);
    others
        .next()
        .is_some_and(|first| others.any(|v| !same_key(first, v)))
}

// If the entire sequence recurs, prefer the original preceding divider or
// message. Otherwise preserve subsequent appends from the first exact match.
pub(super) fn mixed_count(rows: &[Bubble], prefix: &[Value], expected: usize) -> Option<usize> {
    if prefix.is_empty() {
        return Some(expected);
    }
    let keys = incoming_keys(rows, 0).collect::<Vec<_>>();
    let last = keys.len().checked_sub(expected)?;
    let candidates = keys.windows(prefix.len()).take(last + 1).enumerate();
    let mut exact = None;
    let mut partial = None;
    let mut multiple = false;
    for (i, part) in candidates {
        if part.iter().zip(prefix).all(|(a, b)| same_key(a, b)) {
            if prefix[0]["before"].is_string() && part[0]["before"] == prefix[0]["before"] {
                return Some(keys.len() - i);
            }
            exact.get_or_insert(i);
        } else if exact.is_none() && compatible_prefix(part, prefix) && partial.replace(i).is_some()
        {
            multiple = true;
        }
    }
    let i = exact.or(if multiple { None } else { partial })?;
    Some(keys.len() - i)
}
fn translated(a: &Bubble, b: &Bubble, shift: Option<i32>) -> bool {
    shift.is_some_and(|s| {
        s >= 0
            && (a.bounds[1] - b.bounds[1] - s).abs() <= 6
            && (a.bounds[3] - b.bounds[3] - s).abs() <= 6
    })
}
fn match_photo(a: &Bubble, b: &Bubble) -> bool {
    a.thumb
        .as_ref()
        .zip(b.thumb.as_ref())
        .is_some_and(|(x, y)| same_picture(x, y))
}
fn clean(m: &Bubble) -> bool {
    !m.name().is_empty() && !m.name_cut()
}
fn merge(older: &mut [Bubble], newer: &[Bubble], shift: Option<i32>) {
    if older.len() != newer.len() || older.is_empty() {
        return;
    }
    let landmarks = older
        .iter()
        .zip(newer)
        .filter(|(a, b)| !a.fingerprint.is_empty() && a.fingerprint == b.fingerprint)
        .map(|(a, _)| (a.side, a.kind, &a.fingerprint))
        .collect::<BTreeSet<_>>()
        .len();
    let contextual = shift.is_none()
        && landmarks >= 2
        && older.iter().zip(newer).any(|(a, b)| {
            a.side == "left"
                && b.side == "left"
                && clean(a)
                && clean(b)
                && norm_name(a.name()) == norm_name(b.name())
                && a.fingerprint == b.fingerprint
        });
    for (a, b) in older.iter_mut().zip(newer) {
        let moved = translated(a, b, shift);
        if !(moved || contextual)
            || a.side != "left"
            || b.side != "left"
            || a.kind != b.kind
            || clean(a) == clean(b)
        {
            continue;
        }
        if (a.fingerprint.is_empty() || a.fingerprint != b.fingerprint)
            && !(moved && a.kind == "image" && match_photo(a, b))
        {
            continue;
        }
        let (known, unknown) = if clean(a) { (&*a, b) } else { (b, &*a) };
        if !unknown.name().is_empty()
            && !name_key_contains(&norm_name(known.name()), &norm_name(unknown.name()))
        {
            continue;
        }
        let _ = unknown.verified_name.set(known.name().to_owned());
    }
}
pub fn join(mut older: Vec<Bubble>, newer: &[Bubble], shift: Option<i32>) -> Vec<Bubble> {
    let pinned = older.first().is_some_and(|m| m.pinned);
    if pinned
        && let Some(d) = shift.or_else(|| landmark_shift(&older, newer))
        && let Some(rows) = stitch_pinned(&older, newer, d)
    {
        return rows;
    }
    let old = records(&older);
    let new = records(newer);
    let n = (1..=older.len().min(newer.len()))
        .rev()
        .find(|&n| {
            (!pinned || distinct_landmarks(&older[older.len() - n..]))
                && (0..n).all(|j| {
                    let i = older.len() - n + j;
                    let (a, b) = (&older[i], &newer[j]);
                    // A repeated message can straddle the page overlap. When the screen
                    // displacement is known, two disjoint text boxes cannot be one bubble.
                    // Preserve the existing wording match for unmeasured and tall crops.
                    if a.kind == "text"
                        && b.kind == "text"
                        && !a.cut
                        && !b.cut
                        && a.extra.get("tall").is_none()
                        && b.extra.get("tall").is_none()
                        && b.coordinate_page.checked_add(1) == Some(a.page)
                        && let Some(d) = shift.filter(|&d| d >= 0)
                    {
                        let dy = d + b.offset;
                        if a.bounds[3] + 6 < b.bounds[1] + dy || b.bounds[3] + dy + 6 < a.bounds[1]
                        {
                            return false;
                        }
                    }
                    if pinned {
                        return same_pinned_bubble(a, b);
                    }
                    !quote_conflict(a, b) && receipts::same(&old[i], &new[j])
                        || translated(a, b, shift)
                            && a.side == b.side
                            && a.kind == "image"
                            && b.kind == "image"
                            && (!clean(a)
                                || !clean(b)
                                || name_similarity(&norm_name(a.name()), &norm_name(b.name()))
                                    >= 0.8)
                            && match_photo(a, b)
                })
        })
        .unwrap_or(0);
    let start = older.len() - n;
    merge(&mut older[start..], &newer[..n], shift);
    older.extend_from_slice(&newer[n..]);
    older
}
// On a plain viewport -1 means the pixel measurement failed. Never infer
// movement from that sentinel alone. Require two distinct, unique messages
// and the same positive displacement at both edges of every overlapping row.
fn exact_text_overlap(older: &[Bubble], newer: &[Bubble]) -> Option<usize> {
    let mut hits = (2..=older.len().min(newer.len())).filter(|&n| {
        let tail = &older[older.len() - n..];
        let shift = tail[0].bounds[1] - newer[0].bounds[1];
        if shift <= 6 {
            return false;
        }
        let mut strong = 0;
        for (a, b) in tail.iter().zip(newer) {
            if a.kind != "text"
                || a.kind != b.kind
                || a.side != b.side
                || a.cut
                || b.cut
                || a.name_cut()
                || b.name_cut()
                || a.name() != b.name()
                || a.side == "left" && a.name().is_empty()
                || a.fingerprint.is_empty()
                || a.fingerprint != b.fingerprint
                || a.text != b.text
                || !translated(a, b, Some(shift))
                || [0, 2]
                    .iter()
                    .any(|&i| (a.bounds[i] - b.bounds[i]).abs() > 6)
            {
                return false;
            }
            if a.side != "center"
                && a.fingerprint.chars().count() >= 12
                && [older, newer].iter().all(|page| {
                    page.iter()
                        .filter(|m| m.fingerprint == a.fingerprint)
                        .count()
                        == 1
                })
            {
                strong += 1;
            }
        }
        strong >= 2
    });
    hits.next().filter(|_| hits.next().is_none())
}

/// A partial OCR result has no continuous overlap but contains a copy of
/// a known message in the same measured slot. Neither history lookup nor
/// unread recovery may treat concatenation as evidence of a complete batch.
pub(super) fn shared_slot(older: &[Bubble], newer: &[Bubble], shift: Option<i32>) -> bool {
    let pinned = older.first().is_some_and(|m| m.pinned);
    shift.is_some_and(|d| d > 0)
        && older.iter().any(|a| {
            a.side == "left"
                && !a.fingerprint.is_empty()
                && newer.iter().any(|b| {
                    a.side == b.side
                        && a.kind == b.kind
                        && translated(a, b, shift)
                        && (quote_conflict(a, b)
                            || !pinned && (a.fingerprint == b.fingerprint
                                || receipts::same(&a.record(), &b.record())))
                })
        })
}

pub fn fresh_join(
    mut older: Vec<Bubble>,
    newer: &[Bubble],
    all: &[Bubble],
    shift: Option<i32>,
) -> Option<Vec<Bubble>> {
    if older.first().is_some_and(|m| m.pinned) {
        if let Some(d) = shift.or_else(|| landmark_shift(&older, newer))
            && let Some(rows) = stitch_pinned(&older, all, d)
        {
            return Some(rows);
        }
        let n = receipts::overlap(&records(&older), &records(newer), false, false);
        let common = &older[older.len() - n..];
        if !distinct_landmarks(common)
            || !common
                .iter()
                .zip(newer)
                .all(|(a, b)| same_pinned_bubble(a, b))
        {
            return None;
        }
        if shift.is_some() {
            return None;
        }
    }
    let n = match shift {
        Some(-1) => exact_text_overlap(&older, newer)?,
        Some(v) if v <= 0 => return None,
        None => {
            let n = receipts::overlap(&records(&older), &records(newer), false, false);
            let n = if n == 0 {
                exact_text_overlap(&older, newer)?
            } else {
                n
            };
            let common = &older[older.len() - n..];
            let off = common[0].bounds[1] - newer[0].bounds[1];
            if off <= 4
                || common
                    .iter()
                    .zip(newer)
                    .any(|(a, b)| (a.bounds[1] - b.bounds[1] - off).abs() > 6)
                || common[0].kind == "image"
                    && common
                        .iter()
                        .map(|a| (a.side, &a.fingerprint))
                        .collect::<BTreeSet<_>>()
                        .len()
                        == 1
            {
                return None;
            }
            n
        }
        Some(v) => (1..=older.len().min(newer.len()))
            .rev()
            .find(|&n| {
                older[older.len() - n..].iter().zip(newer).all(|(a, b)| {
                    (a.bounds[1] - b.bounds[1] - v).abs() <= 6
                        && a.side == b.side
                        && a.kind == b.kind
                })
            })
            .unwrap_or(0),
    };
    if n == 0 && shared_slot(&older, newer, shift) {
        return None;
    }
    let k = older.len() - n;
    if older[k..].iter().zip(newer).any(|(a,b)| quote_conflict(a,b)) {
        return None;
    }
    if n <= all.len() {
        // A measured displacement establishes the slots, not the identity of
        // their contents. Keep a conflicting text without duplicating its
        // neighbours. Put a cropped sender first for the usual OCR tolerance.
        let mut extra = vec![];
        let mut consumed = 0;
        for i in 0..n {
            // Prior joins can have retained a second text between two slots.
            while all.get(consumed)?.retained_conflict {
                extra.push((k + i, all[consumed].clone()));
                consumed += 1;
            }
            let b = &all[consumed];
            consumed += 1;
            if shift.is_some() {
                let a = &older[k + i];
                if a.kind != "text"
                    || b.kind != "text"
                    || a.cut
                    || b.cut
                    || a.extra.get("tall").is_some()
                    || b.extra.get("tall").is_some()
                    || a.fingerprint == b.fingerprint && a.name() == b.name()
                {
                    continue;
                }
                let (first, second) = if b.name_cut() { (b, a) } else { (a, b) };
                if !receipts::same(&first.record(), &second.record()) {
                    let mut keep = b.clone();
                    keep.retained_conflict = true;
                    extra.push((k + i + 1, keep));
                }
            }
        }
        merge(&mut older[k..], &newer[..n], shift);
        for (index, bubble) in extra.into_iter().rev() {
            older.insert(index, bubble);
        }
        older.extend_from_slice(&all[consumed..]);
    }
    Some(older)
}
pub fn impossible(view: &[Bubble], anchor: usize, seen: &str) -> bool {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:(\d{4})年)?(\d{1,2})月(\d{1,2})日").unwrap());
    let Some(day) = seen
        .get(..10)
        .and_then(|v| NaiveDate::parse_from_str(v, "%Y-%m-%d").ok())
    else {
        return false;
    };
    view.iter()
        .skip(anchor + 1)
        .filter(|m| m.side == "center")
        .any(|m| {
            RE.captures(&m.text)
                .and_then(|v| {
                    let month = v[2].parse().ok()?;
                    let year = v
                        .get(1)
                        .and_then(|s| s.as_str().parse().ok())
                        .unwrap_or(day.year() - i32::from(month > day.month()));
                    NaiveDate::from_ymd_opt(year, month, v[3].parse().ok()?)
                })
                .is_some_and(|date| date < day - TimeDelta::days(2))
        })
}
type Clock = (NaiveDate, u32, u32);
/// Clock of the newest stored time label, and the clocks of the labels in the view, in order.
fn label_clocks(view: &[Bubble], tail: &[Value], at: &str) -> Option<(Clock, Vec<Clock>)> {
    use crate::cursor::read_anchor::minute;
    let newest = tail
        .iter()
        .filter(|v| v["side"] == "center")
        .find_map(|v| minute(v["text"].as_str()?, v["seen_at"].as_str()?))?;
    let clocks = view
        .iter()
        .filter(|m| m.side == "center")
        .filter_map(|m| minute(&m.text, at))
        .collect();
    Some((newest, clocks))
}
fn minutes((day, hour, minute): Clock) -> i64 {
    i64::from(day.num_days_from_ce()) * 1440 + i64::from(hour * 60 + minute)
}
/// True when the view shows a time label later than the newest stored one: the screen is past
/// every stored message, so reading on from it is safe even when the bottom was not confirmed.
/// A label more than five minutes ahead of now is an old one not yet redrawn as "昨天".
pub fn newer_label(view: &[Bubble], tail: &[Value], at: &str) -> bool {
    let now = at
        .get(11..16)
        .and_then(|time| crate::cursor::read_anchor::minute(time, at));
    label_clocks(view, tail, at).is_some_and(|(newest, clocks)| {
        clocks.iter().any(|clock| {
            *clock > newest && now.is_none_or(|now| minutes(*clock) <= minutes(now) + 5)
        })
    })
}
/// True once the view shows the newest stored time label with an earlier label above it. The
/// stored messages all sit below that label, already on screen, so paging further up cannot
/// reach the read position. Needing both labels keeps one misread label from stopping the search.
pub fn passed_read_position(view: &[Bubble], tail: &[Value], at: &str) -> bool {
    let Some((newest, clocks)) = label_clocks(view, tail, at) else {
        return false;
    };
    clocks
        .iter()
        .rposition(|clock| *clock == newest)
        .is_some_and(|j| clocks[..j].iter().any(|clock| *clock < newest))
}
pub(super) struct Batch<'a> {
    pub db: &'a Connection,
    pub st: &'a Settings,
    pub group: &'a str,
    pub latest: &'a [Bubble],
    pub at: &'a str,
    pub epoch: f64,
    pub burst: bool,
    pub expected: usize,
    pub last_read: Option<f64>,
}
impl Batch<'_> {
    pub fn student(&self, m: &Bubble) -> bool {
        m.side == "left" && !m.name().is_empty() && !roles::is_staff(self.st, m.name())
    }
    fn batch_name(&self, m: &Bubble) -> Result<String> {
        // Ordinary OCR uses the stored name list read-only during backscroll.
        // A complete avatar key is already exact and is never added to that list.
        let uncertain = m.name_cut() || !fingerprint::is_blank_sender(m.name());
        roles::canonical(self.db, self.group, m.name(), uncertain)
    }
    fn replied(&self, a: &[Bubble]) -> bool {
        a.iter()
            .any(|m| m.side == "right" || m.side == "left" && roles::is_staff(self.st, m.name()))
    }
    fn clock(&self, m: &Bubble) -> Option<f64> {
        (m.side == "center")
            .then(|| clock_time(&m.text, self.at))
            .flatten()
            .and_then(|s| ledger::event_timestamp(&s))
    }
    pub fn enough(&self, all: &[Bubble], added: &[Bubble]) -> bool {
        (!self.burst || added.iter().any(|m| self.clock(m).is_some()) || self.replied(added))
            && counted(all) >= self.expected
    }
    fn fresh(&self, rows: &[Bubble]) -> Option<usize> {
        let deadline = self.st.values["answer_deadline_minutes"]
            .as_f64()
            .filter(|&n| n != 0.)
            .unwrap_or(60.)
            * 60.;
        rows.iter().enumerate().find_map(|(i, m)| {
            let t = self.clock(m)?;
            ((-300. ..=deadline).contains(&(self.epoch - t))
                && (self.last_read.is_none_or(|r| t > r)
                    || i >= rows.len().saturating_sub(self.latest.len())))
            .then_some(i)
        })
    }
    pub fn start(&self, rows: &[Bubble]) -> Result<(usize, bool)> {
        let edge = rows.len().saturating_sub(self.latest.len());
        if !self.burst || self.expected > 0 || rows.is_empty() || self.replied(self.latest) {
            return Ok((edge, false));
        }
        let mut i = edge;
        while i < rows.len() && self.clock(&rows[i]).is_some() {
            i += 1
        }
        if i == rows.len() || !self.student(&rows[i]) {
            return Ok((edge, false));
        }
        let sender = rows[i].name();
        let name = self.batch_name(&rows[i])?;
        let mut top = i;
        while top > 0 && self.student(&rows[top - 1]) && self.batch_name(&rows[top - 1])? == name {
            top -= 1
        }
        let Some(last) = self.last_read else {
            return Ok((top, top == 0 && self.fresh(self.latest).is_none()));
        };
        let mut proven = top;
        let mut time = self.epoch + 300.;
        for j in (0..top).rev() {
            let m = &rows[j];
            if self.student(m) && m.name() == sender {
                continue;
            }
            let Some(t) = self.clock(m).filter(|t| *t > last && *t <= time) else {
                return Ok((proven, false));
            };
            time = t;
            proven = j
        }
        Ok((proven, true))
    }
    pub fn edge(&self, clip: &image::RgbImage, rows: &[Bubble]) -> Option<usize> {
        let hits = rows
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                m.side == "left"
                    && m.kind == "image"
                    && !m.cut
                    && m.thumb
                        .as_ref()
                        .is_some_and(|v| photo_fragments::score(clip, v).unwrap_or(0.) != 0.)
            })
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        if hits.len() != 1 {
            return None;
        }
        let i = hits[0];
        let rest = &rows[i + 1..];
        (rest.len() <= self.latest.len()
            && rest
                .iter()
                .zip(self.latest)
                .all(|(a, b)| receipts::same(&a.record(), &b.record())))
        .then_some(i)
    }
    pub fn same_student(&self, m: &Bubble) -> Result<bool> {
        Ok(self.student(m) && self.batch_name(m)? == self.batch_name(&self.latest[0])?)
    }
    pub fn finish(&self, rows: Vec<Bubble>, edge: Option<(usize, usize)>) -> Result<Vec<Bubble>> {
        let g = self.group;
        let mut starts = vec![];
        let mut why = vec![];
        if let Some(idx) = edge.and_then(|id| rows.iter().position(|m| m.id() == id)) {
            let m = &rows[idx];
            let name = self.batch_name(m)?;
            let exists=self.db.query_row("SELECT EXISTS(SELECT 1 FROM screen_messages WHERE group_name=? AND sender=? AND side='left' AND kind='image' AND fingerprint=?)",params![g,name,m.fingerprint],|r|r.get::<_,bool>(0))?;
            if !exists {
                starts.push(idx);
                why.push("在相邻两屏核实了屏顶露出的同学手稿".to_owned());
            }
        }
        if self.burst
            && let Some(i) = self.fresh(&rows)
        {
            starts.push(i);
            why.push(format!("这一批消息的开头（{}）", rows[i].text))
        }
        if self.expected > 0 {
            let n = counted(&rows);
            let exp = self.expected;
            if n < exp {
                notice(
                    self.db,
                    g,
                    None,
                    self.at,
                    "WARN",
                    &format!(
                        "{g}：企业微信显示 {exp} 条未读，当前只找到 {n} 条，保留读位重试"
                    ),
                )?;
                // An unresponsive scroll and the page budget both look like
                // the end of history. Neither confirms the missing messages.
                return Err(Error::Viewport(history::GAP.into()));
            }
            starts.push(unread_start(&rows, exp).ok_or_else(|| Error::Viewport(history::GAP.into()))?);
            why.push(format!("企业微信显示的 {exp} 条未读"))
        }
        if self.burst && self.expected == 0 && !self.replied(self.latest) {
            let (top, _) = self.start(&rows)?;
            if top < rows.len().saturating_sub(self.latest.len()) {
                starts.push(top);
                why.push("同一学生这一串消息的开头".into())
            }
        }
        let Some(&i) = starts.iter().min() else {
            return Ok(self.latest.to_vec());
        };
        // The time label or a recovered photo can extend the retained batch
        // before the badge's suffix. Recheck that entire interval at a smaller step.
        if rows[i..].iter().any(|m| m.retained_conflict && incoming(m)) {
            return Err(Error::Viewport(history::GAP.into()));
        }
        let kept = rows[i..].to_vec();
        if kept.len() > self.latest.len() {
            notice(
                self.db,
                g,
                None,
                self.at,
                "INFO",
                &format!(
                    "{g}：往上补读到{}，比当前一屏多收 {} 条",
                    why.join("、"),
                    kept.len() - self.latest.len()
                ),
            )?
        }
        Ok(kept)
    }
}

#[cfg(test)]
#[test]
fn fs_read_128_mixed_prefix_needs_one_author_and_quote_compatible_alignment() {
    let row = |sender: &str, text: &str, n: u32| ChatMessage {
        side: "left",
        sender: sender.to_string(),
        kind: "text",
        text: text.to_string(),
        bounds: [10, 30, 60, 45],
        thumb: None,
        cut: false,
        sender_cut: false,
        fingerprint: format!("{text}|同一句合成引用前缀"),
        extra: json!({"quote":{"sender":"合成教师","text":format!("同一句合成引用前缀第{n}空")}}),
    };
    let group = |name: &str, body: &str, n| {
        vec![
            row(name, body, n),
            row("甲", "第二个问题", 4),
            row("助教", "第二个问题的讲解", 4),
        ]
    };
    let prefix = mixed_prefix(&wrap(group("乙", "第一个问题", 1), 0), 0);
    assert!(!prefix.to_string().contains("合成引用"));
    let prefix = prefix.as_array().unwrap();
    let count = |v| mixed_count(&wrap(v, 0), prefix, 3);
    assert_eq!(count(group("乙", "第一个问题", 1)), Some(3));
    assert_eq!(count(group("乙", "第一个问題", 1)), Some(3));
    assert_eq!(count(group("丙", "第一个问题", 1)), None);
    assert_eq!(count(group("乙", "第一个问题", 3)), None);
    let mut ambiguous = group("乙", "第一个问題", 1);
    ambiguous.extend(ambiguous.clone());
    assert_eq!(count(ambiguous), None);
}

#[cfg(test)]
#[test]
fn fs_read_082_panel_does_not_take_an_unread_or_receipt_slot() {
    use crate::cursor::controls::Rect;
    let msg = |side, kind, sender: &str, text: &str| ChatMessage {
        side,
        kind,
        sender: sender.to_string(),
        sender_cut: false,
        cut: false,
        bounds: [24, 40, 260, 70],
        text: text.to_string(),
        fingerprint: fingerprint::text_key(text),
        extra: json!({}),
        thumb: None,
    };
    let real = msg("left", "text", "乙", "1");
    let panel = msg("center", "empty_code_panel", "", "1");
    let clock = msg("center", "text", "", "08:30");
    let earlier = msg("left", "text", "甲", "上一个问题");
    let sent = msg("right", "text", "", "这里是前题的完整讲解");
    for page in [0, 3] {
        let end = wrap(vec![real.clone(), panel.clone()], page);
        assert_eq!(counted(&end), 1);
        assert_eq!(unread_start(&end, 1), Some(0));
        assert_eq!(end.last().unwrap().name(), "乙");
        assert_eq!(unread_start(&end, 2), None);
        let rows = wrap(
            vec![
                earlier.clone(),
                clock.clone(),
                panel.clone(),
                real.clone(),
                msg("left", "image", "乙", "合成照片"),
            ],
            page,
        );
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2].id(), (page, 3));
        assert_eq!(rows[3].id(), (page, 4));
        assert_eq!(unread_start(&rows, 2), Some(2));
        let observed = state::observations(&records(&rows), "2026-01-01T08:34:00+09:00", page);
        assert!(!observed[2]["clock"].is_null());
    }
    let db = Connection::open_in_memory().unwrap();
    let raw = [sent, earlier, panel, real];
    let boundary = receipts::capture_boundary(
        &db,
        "fixture",
        &receipts::ChatPage {
            chat: Rect::default(),
            rows: raw.iter().map(ChatMessage::record).collect(),
        },
    )
    .unwrap();
    let tail = boundary["tail"].as_array().unwrap();
    assert_eq!(tail.len(), 3);
    assert_eq!(tail[2]["sender"], "乙");
    assert_eq!(tail[2]["fingerprint"], "1");
    assert!(tail.iter().all(|m| m["kind"] == "text"));
}
