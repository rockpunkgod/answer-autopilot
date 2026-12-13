//! Parse a single immutable chat frame. Pixel coordinates in messages refer to the whole window.
mod ack_dash;
mod bands;
mod emoji_names;
#[cfg(test)]
mod cached_screenshots;
pub fn dhash(image: &image::RgbImage, size: usize) -> String {
    bands::dhash(image, size)
}
mod glyphs;
pub(super) mod region;
mod sender_labels;

use super::controls::{Layout, Rect};
use super::delivery::{Error, Result};
use super::pixels::Pixels;
use answer_vision::detector::PageOcr;
use image::RgbImage;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::LazyLock;

pub type Row = ([i32; 4], String, f64);
type Box4 = [i32; 4];
pub type PhotoCheck<'a> = dyn FnMut(&RgbImage) -> bool + 'a;

#[derive(Clone)]
pub struct ChatMessage {
    pub side: &'static str,
    pub sender: String,
    pub kind: &'static str,
    pub text: String,
    pub bounds: Box4,
    pub thumb: Option<RgbImage>,
    pub fingerprint: String,
    pub cut: bool,
    pub sender_cut: bool,
    pub extra: Value,
}
impl ChatMessage {
    pub fn record(&self) -> Value {
        let mut extra = self.extra.clone();
        if let Some(fields) = extra.as_object_mut() {
            fields.remove("_label");
            fields.remove("_cached_photo");
        }
        json!({"side":self.side,"sender":self.sender,"kind":self.kind,"text":self.text,
            "box":self.bounds,"fingerprint":self.fingerprint,"cut":self.cut,"sender_cut":self.sender_cut,"extra":extra})
    }
}
pub struct ParsedChat {
    /// Unobscured message viewport, in window coordinates.
    pub chat: Rect,
    pub messages: Vec<ChatMessage>,
    pub jump: bool,
    pub unread_above: Option<u32>,
}

pub fn frame_crop(image: &Pixels, r: Rect) -> Result<RgbImage> {
    if r.left < 0
        || r.top < 0
        || r.right <= r.left
        || r.bottom <= r.top
        || r.right as usize > image.width
        || r.bottom as usize > image.height
        || image.rgb.len() != image.width * image.height * 3
    {
        return Err(Error::Navigation("聊天截图区域无法读取".into()));
    }
    let mut bytes = Vec::with_capacity(((r.right - r.left) * (r.bottom - r.top) * 3) as usize);
    for y in r.top..r.bottom {
        let start = (y as usize * image.width + r.left as usize) * 3;
        bytes.extend_from_slice(&image.rgb[start..start + ((r.right - r.left) * 3) as usize]);
    }
    RgbImage::from_raw((r.right - r.left) as u32, (r.bottom - r.top) as u32, bytes)
        .ok_or_else(|| Error::Navigation("聊天截图像素无法读取".into()))
}

pub fn parse_chat(
    frame: &Pixels,
    layout: &Layout,
    ocr: &mut PageOcr,
    photo: Option<&mut PhotoCheck<'_>>,
    previous_cursor: u8,
) -> Result<ParsedChat> {
    parse_group(frame, layout, ocr, photo, previous_cursor, None)
}

pub(super) fn parse_group(
    frame: &Pixels,
    layout: &Layout,
    ocr: &mut PageOcr,
    photo: Option<&mut PhotoCheck<'_>>,
    previous_cursor: u8,
    group: Option<(&std::path::Path, &str)>,
) -> Result<ParsedChat> {
    let crop = frame_crop(frame, layout.chat)?;
    let raw = ocr
        .rows(&crop, false, false)
        .map_err(|e| Error::Navigation(e.to_string()))?;
    let mut parsed = frame_rows(
        &crop,
        layout,
        &raw,
        &mut |im| ocr.rows(im, true, false).ok(),
        photo,
        previous_cursor,
    )?;
    if previous_cursor == 4
        && parsed
            .messages
            .iter()
            .any(|m| m.extra.get("previous_observations").is_some())
    {
        // A v4 nickname retry could leave orientation classification off for the next full frame.
        let upright = ocr
            .rows(&crop, true, false)
            .map_err(|e| Error::Navigation(e.to_string()))?;
        if upright != raw {
            let legacy = parse_content_rows(
                &crop,
                layout,
                &upright,
                &mut |im| ocr.rows(im, true, false).ok(),
                None,
                0,
            )?;
            for m in &mut parsed.messages {
                if let Some(prior) = m.extra.get("previous_observations") {
                    let old = v4_strip_text(m, &legacy.messages);
                    if !old.is_empty() && prior.as_array() != Some(&old) {
                        m.extra["previous_upright_observations"] = Value::Array(old);
                    }
                }
            }
        }
    }
    finish(parsed, previous_cursor, group)
}

static UNREAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^.{0,2}?(\d{1,4})\s*条新消息$").unwrap());
static JUMP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(回到最新位置|\d+\s*条新消息)$").unwrap());
static NOISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"回到最新位置|\d+\s*条新消息|^\s*[)）>]+\s*$|^\s*[)）]*\s*\d{1,3}\s*["”″'’]\s*$"#)
        .unwrap()
});
fn top_pill(b: Box4, w: i32, h: i32) -> bool {
    f64::from(b[1]) < h as f64 * 0.15 && f64::from(b[0]) > w as f64 * 0.5
}
fn sub(im: &RgbImage, [l, t, r, b]: Box4) -> RgbImage {
    image::imageops::crop_imm(
        im,
        l as u32,
        t as u32,
        (r - l + 1) as u32,
        (b - t + 1) as u32,
    )
    .to_image()
}
fn contrast(p: [u8; 3], bg: [u8; 3]) -> u8 {
    (0..3).map(|i| p[i].abs_diff(bg[i])).max().unwrap()
}
fn mark(ink: &mut [u8], w: usize, boxes: &BTreeSet<Box4>) {
    for &[l, t, r, b] in boxes {
        for y in t..=b {
            ink[y as usize * w + l as usize..=y as usize * w + r as usize].fill(1);
        }
    }
}

fn contains_center(outer: Box4, inner: Box4) -> bool {
    let cx = inner[0] + inner[2];
    let cy = inner[1] + inner[3];
    2 * outer[0] <= cx && cx <= 2 * outer[2] && 2 * outer[1] <= cy && cy <= 2 * outer[3]
}

fn within_tile(tile: Box4, bounds: Box4) -> bool {
    bounds[0] >= tile[0] - 2
        && bounds[1] >= tile[1] - 2
        && bounds[2] <= tile[2] + 2
        && bounds[3] <= tile[3] + 2
}

fn v4_strip_text(m: &ChatMessage, old: &[ChatMessage]) -> Vec<Value> {
    old.iter()
        .filter(|o| {
            !o.cut && o.side == m.side && o.kind == "text" && within_tile(m.bounds, o.bounds)
        })
        .map(ChatMessage::record)
        .collect()
}

pub fn parse_rows(
    crop: &RgbImage,
    layout: &Layout,
    raw: &[Row],
    name_ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
    photo: Option<&mut PhotoCheck<'_>>,
    previous_cursor: u8,
) -> Result<ParsedChat> {
    let parsed = frame_rows(crop, layout, raw, name_ocr, photo, previous_cursor)?;
    finish(parsed, previous_cursor, None)
}

fn finish(
    mut parsed: ParsedChat,
    previous: u8,
    group: Option<(&std::path::Path, &str)>,
) -> Result<ParsedChat> {
    // V6 already used the current sender labels.
    let previous_labels = if previous == 6 { 0 } else { previous };
    sender_labels::finish(&mut parsed.messages, previous_labels, group)?;
    if matches!(previous, 1..=6) {
        for m in &mut parsed.messages {
            if !m.cut
                && m.kind == "text"
                && m.text.contains('.')
                && m.text.contains('\n')
                && let Some(old) = super::documents::previous_card_fingerprint(&m.text)
                && old != m.fingerprint
            {
                // The sender can still change when adjacent pages are stitched.
                m.extra["previous_text_fingerprint"] = old.into();
            }
        }
    }
    Ok(parsed)
}

fn frame_rows(
    crop: &RgbImage,
    layout: &Layout,
    raw: &[Row],
    name_ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
    photo: Option<&mut PhotoCheck<'_>>,
    previous_cursor: u8,
) -> Result<ParsedChat> {
    if let Some(top) = region::pinned_bottom(crop, layout.background, raw) {
        let visible =
            image::imageops::crop_imm(crop, 0, top, crop.width(), crop.height() - top).to_image();
        let mut viewport = *layout;
        viewport.chat.top += top as i32;
        let rows = raw
            .iter()
            .filter(|(b, _, _)| (b[1] + b[3]) / 2 >= top as i32)
            .map(|(b, text, score)| {
                (
                    [b[0], (b[1] - top as i32).max(0), b[2], b[3] - top as i32],
                    text.clone(),
                    *score,
                )
            })
            .collect::<Vec<_>>();
        let mut parsed =
            parse_content_rows(&visible, &viewport, &rows, name_ocr, photo, previous_cursor)?;
        if previous_cursor == 4
            && parsed
                .messages
                .iter()
                .any(|m| m.extra.get("previous_observations").is_some())
        {
            // V4 read the full viewport. A notice could change its interpretation of a strip below it.
            let legacy = parse_content_rows(crop, layout, raw, name_ocr, None, 0)?;
            for m in &mut parsed.messages {
                if m.extra.get("previous_observations").is_some() {
                    let old = v4_strip_text(m, &legacy.messages);
                    if old.is_empty() {
                        m.extra
                            .as_object_mut()
                            .unwrap()
                            .remove("previous_observations");
                    } else {
                        m.extra["previous_observations"] = Value::Array(old);
                    }
                }
            }
        }
        for message in &mut parsed.messages {
            if message.sender_cut {
                // A partial glyph under the fixed panel can look like an unrelated complete name.
                message.sender.clear();
                message.extra["sender_clipped_by_notice"] = true.into();
            }
        }
        return Ok(parsed);
    }
    parse_content_rows(crop, layout, raw, name_ocr, photo, previous_cursor)
}

fn parse_content_rows(
    crop: &RgbImage,
    layout: &Layout,
    raw: &[Row],
    name_ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
    mut photo: Option<&mut PhotoCheck<'_>>,
    previous_cursor: u8,
) -> Result<ParsedChat> {
    let (w, h) = (crop.width() as i32, crop.height() as i32);
    if w < 1 || h < 1 {
        return Err(Error::Navigation("聊天截图为空".into()));
    }
    let diff: Vec<_> = crop
        .pixels()
        .map(|p| contrast(p.0, layout.background))
        .collect();
    let mut ink: Vec<_> = diff
        .iter()
        .enumerate()
        .map(|(i, &d)| {
            let x = (i % w as usize) as i32;
            u8::from(d > 10 && x >= 14 && x < w - 14)
        })
        .collect();
    let (mut paper, other) = region::tiles(crop, &diff, &mut photo)?;
    let unread_above = raw
        .iter()
        .filter(|(b, _, _)| top_pill(*b, w, h))
        .find_map(|(_, s, _)| UNREAD.captures(s.trim()).and_then(|c| c[1].parse().ok()));
    let jump = raw
        .iter()
        .any(|(b, s, _)| !top_pill(*b, w, h) && JUMP.is_match(s.trim()));
    let rows: Vec<_> = raw
        .iter()
        .filter_map(|r| {
            let text = r.1.replace("转换完成", "");
            let text = text.trim();
            // A duration and its transcription status can arrive in a single OCR row.
            (!text.is_empty() && !NOISE.is_match(text)).then(|| (r.0, text.to_string(), r.2))
        })
        .collect();
    let pill = region::pill(crop, &diff, raw)?;
    let mut previous = None;
    let migrate_photos = matches!(previous_cursor, 5 | 6) && photo.is_some();
    if previous_cursor == 1 && (!paper.is_empty() || !pill.is_empty())
        || migrate_photos && (!paper.is_empty() || !other.is_empty())
    {
        previous = Some(bands::read(
            crop,
            layout,
            &ink,
            &rows,
            &BTreeSet::new(),
            name_ocr,
        )?);
    }
    mark(&mut ink, w as usize, &paper);
    if !pill.is_empty() {
        if previous_cursor == 2 {
            previous = Some(bands::read(crop, layout, &ink, &rows, &paper, name_ocr)?);
        }
        for &i in &pill {
            ink[i] = 0;
        }
    }
    let mut messages = bands::read(crop, layout, &ink, &rows, &paper, name_ocr)?;
    let mut recovered = BTreeSet::new();
    for b in other {
        let inside = messages.iter().any(|m| {
            let [l, t, r, bt] = m.bounds;
            m.side == "left"
                && m.kind == "text"
                && m.extra.get("file").is_none()
                && 2 * (b[1] + layout.chat.top) <= t + bt
                && t + bt <= 2 * (b[3] + layout.chat.top)
                && 2 * (b[0] + layout.chat.left) <= l + r
                && l + r <= 2 * (b[2] + layout.chat.left)
        });
        // Dark phone screenshots may have no OCR text at all. Pale rows
        // inside the same rectangle can also split an apparent nickname
        // from the rest of the picture. Re-read only the complete tile, and
        // only if every intersecting message is an enclosed fragment.
        let [l, t, r, bt] = b;
        let (x, y) = (layout.chat.left, layout.chat.top);
        let tile = [l + x, t + y, r + x, bt + y];
        let incomplete = t > 2
            && bt < h - 3
            && bt - t >= 59
            && messages.iter().all(|m| {
                let [left, top, right, bottom] = m.bounds;
                right < tile[0]
                    || bottom < tile[1]
                    || left > tile[2]
                    || top > tile[3]
                    || (m.side == "left"
                        && m.kind == "image"
                        && within_tile(tile, m.bounds)
                        && !within_tile(m.bounds, tile))
            });
        if (inside || incomplete) && photo.as_mut().is_some_and(|check| check(&sub(crop, b))) {
            recovered.insert(b);
        }
    }
    // V4 already recognized cache-backed tiles at least 60 pixels high.
    let migrated_strips: Vec<_> = recovered
        .iter()
        .copied()
        .filter(|b| previous_cursor == 4 && b[3] - b[1] + 1 < 60)
        .map(|[x, y, r, b]| {
            [
                x + layout.chat.left,
                y + layout.chat.top,
                r + layout.chat.left,
                b + layout.chat.top,
            ]
        })
        .collect();
    if !recovered.is_empty() {
        if (matches!(previous_cursor, 1..=3) || !migrated_strips.is_empty()) && previous.is_none() {
            previous = Some(messages);
        }
        mark(&mut ink, w as usize, &recovered);
        for &i in &pill {
            ink[i] = 0;
        }
        paper.extend(recovered.iter().copied());
        messages = bands::read(crop, layout, &ink, &rows, &paper, name_ocr)?;
        // Only a full, re-parsed rectangle carries cache evidence. Do not
        // persist this frame-local fact in the read cursor or send ledger.
        for m in &mut messages {
            let [l, t, r, b] = m.bounds;
            let (x, y) = (layout.chat.left, layout.chat.top);
            if m.kind == "image" && recovered.contains(&[l - x, t - y, r - x, b - y]) {
                m.extra["_cached_photo"] = true.into();
            }
        }
    }
    if let Some(old) = previous {
        for m in &mut messages {
            if migrate_photos {
                // A text-like preview may now match its original. Retain its old
                // OCR key only as read-position evidence, never as student text.
                if m.side == "left" && m.kind == "image" && !m.cut {
                    let mut prior = old.iter().filter(|o| {
                        !o.cut && o.side == m.side && o.kind == "text"
                            && !o.fingerprint.is_empty() && within_tile(m.bounds, o.bounds)
                    });
                    if let (Some(row), None) = (prior.next(), prior.next()) {
                        m.extra["previous_text_fingerprint"] = json!(row.fingerprint);
                    }
                }
                continue;
            }
            if previous_cursor == 4 {
                if m.kind != "image" || m.side != "left" {
                    continue;
                }
                let Some(b) = migrated_strips
                    .iter()
                    .find(|b| within_tile(**b, m.bounds) && contains_center(m.bounds, **b))
                else {
                    continue;
                };
                let prior: Vec<_> = old
                    .iter()
                    .filter(|o| {
                        !o.cut
                            && o.side == m.side
                            && o.kind == "text"
                            && !o.fingerprint.is_empty()
                            && within_tile(*b, o.bounds)
                    })
                    .map(ChatMessage::record)
                    .collect();
                if !prior.is_empty() {
                    m.extra["previous_observations"] = Value::Array(prior);
                }
                continue;
            }
            m.extra["previous_observations"] = Value::Array(
                old.iter()
                    .filter(|o| {
                        let cy = o.bounds[1] + o.bounds[3];
                        !o.cut && 2 * m.bounds[1] <= cy && cy <= 2 * m.bounds[3]
                    })
                    .map(ChatMessage::record)
                    .collect(),
            );
        }
    }
    Ok(ParsedChat {
        chat: layout.chat,
        messages,
        jump,
        unread_above,
    })
}
