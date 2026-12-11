//! Resolve an otherwise unattributed bubble from the avatar beside its nickname slot.
use super::super::{Box4, ChatMessage, Layout, Row, contrast, region, sub};
use crate::cursor::fingerprint::blank_sender;
use image::RgbImage;

fn badge(text: &str) -> bool {
    matches!(
        text.chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .as_str(),
        "@微信" | "＠微信"
    )
}

fn empty_line(
    image: &RgbImage,
    bg: [u8; 3],
    bounds: Box4,
    parsed_line: bool,
    rows: &[Row],
    ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) -> bool {
    let [left, top, right, bottom] = bounds;
    let strip = sub(image, bounds);
    let line = rows.iter().filter(|(b, _, _)| {
        b[2] >= left && b[0] <= right && (2 * top..=2 * bottom).contains(&(b[1] + b[3]))
    });
    let mut words: Vec<_> = line.collect();
    words.sort_by_key(|r| r.0[0]);
    if words
        .iter()
        .any(|r| r.0[1] <= 2 || r.0[3] >= image.height() as i32 - 3)
    {
        return false;
    }
    let tagged = !words.is_empty();
    if let Some((b, _, _)) = words.first() {
        if !badge(&words.iter().map(|r| r.1.as_str()).collect::<String>()) {
            return false;
        }
        // OCR can include a missed emoji in the badge box. For a coloured badge its
        // first green column supplies an independent left edge.
        let green = super::green_label_start(&strip, bg).or_else(|| {
            (0..strip.width())
                .find(|&x| (0..strip.height()).any(|y| super::label_green(strip.get_pixel(x, y))))
        });
        let start = b[0]
            .max(left + green.unwrap_or(0) as i32)
            .clamp(left, right);
        let ink = |x: i32| {
            (top..=bottom).any(|y| contrast(image.get_pixel(x as u32, y as u32).0, bg) >= 18)
        };
        let mut edge = start;
        while edge > left && edge > start - 2 && ink(edge) && ink(edge - 1) {
            edge -= 1;
        }
        if (left..edge).any(ink) {
            return false;
        }
    }
    if !tagged && !parsed_line {
        // An avatar can join the nickname and bubble into one vertical ink band.
        // Check the isolated strokes with the same name-row criteria as bands::read.
        let ink = strip
            .enumerate_pixels()
            .filter(|(_, _, p)| contrast(p.0, bg) > 10);
        let mut bounds = [strip.width(), strip.height(), 0, 0];
        for (x, y, _) in ink {
            bounds = [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x),
                bounds[3].max(y),
            ];
        }
        if bounds[0] <= bounds[2] {
            let strokes = sub(&strip, bounds.map(|v| v as i32));
            let stats = region::stats(&strokes, bg);
            if !(7..=31).contains(&strokes.height()) || !stats.name || stats.flat <= 0.45 {
                return false;
            }
        }
    }
    let reread = ocr(&strip);
    match reread {
        Some(words) => {
            let text = words.into_iter().map(|(_, s, _)| s).collect::<String>();
            text.trim().is_empty() || tagged && badge(&text)
        }
        None => tagged,
    }
}

pub(super) fn assign(
    image: &RgbImage,
    layout: &Layout,
    rows: &[Row],
    unread_name_lines: &[Box4],
    messages: &mut [ChatMessage],
    ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) {
    let missing = |m: &ChatMessage| m.side == "left" && m.sender.is_empty() && !m.sender_cut;
    if !messages.iter().any(missing) {
        return;
    }
    let (w, h) = (image.width() as i32, image.height() as i32);
    // Include the margin omitted from the bubble ink mask. A bubble may extend
    // past the probe. An avatar must be a complete, isolated, avatar-sized tile.
    let probe = (w / 2).min(240);
    if probe < 16 {
        return;
    }
    let mask: Vec<_> = image
        .rows()
        .flat_map(|row| {
            row.take(probe as usize)
                .map(|p| u8::from(contrast(p.0, layout.background) > 10))
        })
        .collect();
    let Ok(parts) = region::components(&mask, probe, h, 0, None) else {
        return;
    };
    let avatars: Vec<_> = parts
        .iter()
        .filter(|a| {
            (12..=96).contains(&a.w)
                && (a.w - a.h).abs() <= 2
                && a.x > 0
                && a.x <= a.w
                && a.x + a.w < probe
                && a.y > 2
                && a.y + a.h < h - 2
                && a.area >= 0.72 * f64::from((a.w - 1) * (a.h - 1))
        })
        .collect();
    for m in messages.iter_mut().filter(|m| missing(m)) {
        let [l, t, r, b] = m.bounds;
        let (x, y) = (layout.chat.left, layout.chat.top);
        // The avatar can overlap the vertical extent of the original ink band.
        // Locate the separate bubble to its right without changing its content or hash.
        let mut pairs = avatars.iter().filter_map(|&a| {
            let left = a.x + a.w + 1;
            // For a separately parsed nickname, use the actual strip even when
            // the avatar starts beside the bubble below it.
            if let Some(&[_, top, _, bottom]) = unread_name_lines.iter().rev().find(|line| {
                (left..=left + a.w).contains(&line[0])
                    && (1..=24).contains(&(t - y - line[3]))
                    && (line[1] - a.h / 2..=t - y + 3).contains(&a.y)
                    && l - x <= left + a.w
                    && r - x > left + 3
            }) {
                return Some((a, [left, top, w - 1, bottom], true));
            }
            let mut bodies = parts.iter().filter(|body| {
                let gap = body.x - (a.x + a.w);
                let header = body.y - a.y;
                (2..=a.w).contains(&gap)
                    && (7..=a.h + 8).contains(&header)
                    && header <= 40
                    && body.h >= 10
                    && body.w >= 12
                    && body.x + x >= l - 2
                    && body.x + x <= r
                    && body.y + y >= t - 2
                    && (body.y + body.h - 1 + y - b).abs() <= 3
            });
            let body = bodies.next()?;
            bodies
                .next()
                .is_none()
                .then_some((a, [left, a.y, w - 1, body.y - 1], false))
        });
        let Some((a, line, parsed_line)) = pairs.next() else {
            continue;
        };
        if pairs.next().is_some() {
            continue;
        }
        if empty_line(image, layout.background, line, parsed_line, rows, ocr) {
            let avatar = sub(image, [a.x, a.y, a.x + a.w - 1, a.y + a.h - 1]);
            m.sender = blank_sender(avatar.as_raw());
        }
    }
}
