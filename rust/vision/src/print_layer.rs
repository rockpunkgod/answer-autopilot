//! Extra print evidence from a copy of the student's page. The marking
//! reader always sees the unmodified original and its own ink mask.
use crate::{
    desk,
    ink::{self, Component},
    photos::PhotoResult,
};
use image::{GrayImage, RgbImage};

pub struct Layer {
    pub page: RgbImage,
    pub colour: &'static str,
    pub marks: usize,
    pub dark_marks: usize,
}

fn coloured(page: &RgbImage, mask: &GrayImage) -> usize {
    mask.pixels()
        .zip(page.pixels())
        .filter(|(m, p)| {
            let [r, g, b] = p.0;
            m[0] != 0 && r.max(g).max(b) - r.min(g).min(b) >= 32
        })
        .count()
}

// Only take interior strokes. A pen barrel, a large solid area and edge
// material are not safe to erase. Ignore a suspect colour as a whole.
fn add_colour(
    page: &RgbImage,
    mask: &mut GrayImage,
    source: &GrayImage,
    colour: &str,
) -> PhotoResult<usize> {
    let (w, h) = page.dimensions();
    let boxes = ink::red_marks(source)?;
    if boxes.is_empty() || (colour == "红" && desk::barrel(source, &boxes)?) {
        return Ok(0);
    }
    let mut accepted = Vec::new();
    for &[x, y, r, b] in &boxes {
        let (ww, hh) = ((r - x) as u32, (b - y) as u32);
        if ww > w / 2 || hh > h / 2 {
            return Ok(0);
        }
        let mut count = 0;
        let (mut left, mut right, mut top, mut bottom) = (r, x, b, y);
        let mut longest = 0;
        let mut fragments = 0;
        for yy in y..b {
            let (mut run, mut pieces) = (0, 0);
            for xx in x..r {
                if source[(xx as u32, yy as u32)][0] == 0 {
                    run = 0;
                    continue;
                }
                if run == 0 {
                    pieces += 1
                }
                run += 1;
                longest = longest.max(run);
                left = left.min(xx);
                right = right.max(xx);
                top = top.min(yy);
                bottom = bottom.max(yy);
                count += 1;
            }
            fragments = fragments.max(pieces);
        }
        if count * 2 > ww * hh {
            return Ok(0);
        }
        let (span, rise) = (right - left + 1, bottom - top + 1);
        // Use actual ink bounds, not the dilated grouping boxes. A thin
        // printed rule and regular coloured type are not pen corrections.
        if span.min(rise) < 4
            || span.max(rise) > span.min(rise) * 6
            || longest >= 14 && longest * 3 >= 2 * span
            || fragments >= 6 && span > 2 * rise
        {
            continue;
        }
        accepted.push([x, y, r, b]);
    }
    for &[x, y, r, b] in &accepted {
        for yy in y..b {
            for xx in x..r {
                let pos = (xx as u32, yy as u32);
                mask[pos][0] |= source[pos][0];
            }
        }
    }
    Ok(accepted.len())
}

// Avoid broad differences in paper brightness when separating connected
// strokes. A cell containing a photo or a shadow must not turn solid black.
fn dark_ink(page: &RgbImage) -> GrayImage {
    let (w, h) = page.dimensions();
    let mut binary = GrayImage::new(w, h);
    for top in (0..h).step_by(64) {
        for left in (0..w).step_by(64) {
            let (end, bottom) = ((left + 64).min(w), (top + 64).min(h));
            let mut bins = [0u32; 32];
            for y in top..bottom {
                for x in left..end {
                    bins[usize::from(ink::grayscale(&page[(x, y)]) >> 3)] += 1;
                }
            }
            let mut n = (end - left) * (bottom - top) / 4;
            let mut paper = 0;
            for (i, &amount) in bins.iter().enumerate().rev() {
                if n <= amount {
                    paper = i * 8 + 4;
                    break;
                }
                n -= amount;
            }
            if paper < 120 {
                continue;
            }
            let limit = (paper * 2 / 3) as u8;
            for y in top..bottom {
                for x in left..end {
                    let pixel = &page[(x, y)];
                    if ink::grayscale(pixel) < limit
                        && pixel.0.iter().max().unwrap() - pixel.0.iter().min().unwrap() <= 45
                    {
                        binary[(x, y)][0] = 255;
                    }
                }
            }
        }
    }
    binary
}

fn glyph_height(stats: &[Component]) -> Option<i32> {
    let mut heights = Vec::new();
    for s in stats.iter().skip(1) {
        let [x, y, r, b] = s.bbox;
        let (w, h) = (r - x, b - y);
        if (6..=65).contains(&h) && w * 5 >= h && w * 2 <= h * 3 && (s.area as i32) * 8 >= w * h {
            heights.push(h)
        }
    }
    if heights.len() < 24 {
        return None;
    }
    let mid = heights.len() / 2;
    Some(*heights.select_nth_unstable(mid).1)
}

// Accept only a thin, closed outline surrounding a separate printed glyph.
// A printed O, a rectangular border or a stroke touching the letter fails.
fn encloses_letter(
    s: &Component,
    glyph: i32,
    at: impl Fn(i32, i32) -> i32,
    id: i32,
    stats: &[Component],
) -> bool {
    let [x, y, r, b] = s.bbox;
    let (w, h) = (r - x, b - y);
    if w.min(h) < 2 * glyph
        || w.max(h) > 6 * glyph
        || w.max(h) * 10 > w.min(h) * 17
        || s.area as i32 * 4 > w * h
    {
        return false;
    }
    let mut inner = false;
    let mut sides = [false; 4];
    for yy in y..b {
        for xx in x..r {
            let label = at(xx, yy);
            if label == 0 {
                continue;
            }
            let dx = (xx - x) * 200 / w - 100;
            let dy = (yy - y) * 200 / h - 100;
            if label == id {
                if !(2800..=15000).contains(&(dx * dx + dy * dy)) {
                    return false;
                }
                if dx.abs() < 22 {
                    sides[usize::from(dy > 0)] = true;
                }
                if dy.abs() < 22 {
                    sides[2 + usize::from(dx > 0)] = true;
                }
            } else if dx.abs() < 35 && dy.abs() < 35 {
                let [l, t, a, d] = stats[label as usize].bbox;
                inner |= l > x + 1
                    && t > y + 1
                    && a < r - 1
                    && d < b - 1
                    && (d - t) * 2 >= glyph
                    && (d - t) * 2 <= 3 * glyph;
            }
        }
    }
    inner && sides.into_iter().all(|s| s)
}

// Find a long printed blank whose own component also contains an oversized
// handwritten stroke. Keep the rule and every disconnected letter (notably
// the printed blank number and parenthesized cues) exactly as photographed.
fn written_rule(
    s: &Component,
    glyph: i32,
    at: impl Fn(i32, i32) -> i32,
    id: i32,
) -> Option<(i32, i32)> {
    let [x, y, r, b] = s.bbox;
    let (w, h) = (r - x, b - y);
    if !(3 * glyph..=16 * glyph).contains(&w)
        || h * 5 < 8 * glyph
        || h > 4 * glyph
        || h > w
        || s.area as i32 * 3 > w * h
    {
        return None;
    }
    let mut best = None;
    for slope in -4i32..=4 {
        let mut bins = vec![0i32; h as usize];
        for xx in x..r {
            let drift = (xx - (x + r) / 2) * slope / 32;
            for yy in y..b {
                if at(xx, yy) == id
                    && let Some(v) = bins.get_mut((yy - drift - y) as usize)
                {
                    *v += 1
                }
            }
        }
        for (i, &n) in bins.iter().enumerate() {
            let line = y + i as i32;
            if n * 100 >= w * 88
                && line - y >= glyph * 3 / 2
                && b - line <= glyph / 2
                && best.is_none_or(|(score, _, _)| n > score)
            {
                best = Some((n, line, slope));
            }
        }
    }
    let (_, line, slope) = best?;
    // A T touching a rule has one vertical stem and a long horizontal
    // cap. Require several rows of separate pen strokes above the rule.
    let mut split = 0;
    let mut shifted = 0;
    let mut last: Option<(i32, i32)> = None;
    let mut moved = 0;
    for yy in y..line - (glyph / 5).max(2) {
        let (mut run, mut pieces) = (0, 0);
        let (mut left, mut right) = (r, x);
        for xx in x..r {
            if at(xx, yy) != id {
                run = 0;
                continue;
            }
            left = left.min(xx);
            right = right.max(xx);
            if run == 0 {
                pieces += 1
            }
            run += 1;
            if run >= glyph {
                return None;
            }
        }
        if pieces >= 2 {
            split += 1;
            let edges = (left, right);
            if last.is_some_and(|prev| prev != edges) {
                shifted += 1
            }
            if let Some((l, r)) = last {
                if (l - left).abs().max((r - right).abs()) <= 2 && (l != left || r != right) {
                    moved += 1;
                }
            }
            last = Some(edges);
        }
    }
    // Parallel printed stems touching a rule have fixed edges. Ignore
    // the single transition from their caps to the vertical strokes.
    if split * 2 < glyph || shifted < (glyph / 3).max(4) || moved < (glyph / 4).max(3) {
        return None;
    }
    let mut tall = 0;
    let mut outside = 0;
    for xx in x..r {
        let rule = line + (xx - (x + r) / 2) * slope / 32;
        if !(y..b).contains(&rule) {
            return None;
        }
        if (y..rule - glyph * 5 / 4).any(|yy| at(xx, yy) == id) {
            tall += 1;
        }
        if (y..rule - (glyph / 5).max(2)).any(|yy| at(xx, yy) == id) {
            outside += 1;
        }
    }
    (tall * 3 >= glyph && outside * 4 >= glyph * 3 && outside * 10 < w * 9).then_some((line, slope))
}

fn add_dark(page: &RgbImage, mask: &mut GrayImage) -> PhotoResult<usize> {
    let (w, h) = page.dimensions();
    let (labels, stats) = ink::components(&dark_ink(page))?;
    let Some(glyph) = glyph_height(&stats) else {
        return Ok(0);
    };
    let at = |x: i32, y: i32| labels[y as usize * w as usize + x as usize];
    let mut found = 0;
    for (id, s) in stats.iter().enumerate().skip(1) {
        let [x, y, r, b] = s.bbox;
        if x < 3 || y < 3 || r + 3 >= w as i32 || b + 3 >= h as i32 {
            continue;
        }
        let id = id as i32;
        let rule = written_rule(s, glyph, at, id);
        if rule.is_none() && !encloses_letter(s, glyph, at, id, &stats) {
            continue;
        }
        for xx in x..r {
            for yy in y..b {
                if at(xx, yy) != id {
                    continue;
                }
                if let Some((line, slope)) = rule
                    && (yy - line - (xx - (x + r) / 2) * slope / 32).abs() <= (glyph / 7).max(2)
                {
                    continue;
                }
                mask[(xx as u32, yy as u32)][0] = 255;
            }
        }
        found += 1;
    }
    Ok(found)
}

pub fn separate(page: &RgbImage) -> PhotoResult<Option<Layer>> {
    let (w, h) = page.dimensions();
    if w.min(h) == 0 || w.max(h) > 2200 || w.max(h) > w.min(h) * 8 {
        return Ok(None);
    }
    let ink = ink::detect(page)?;
    let mut mask = GrayImage::new(w, h);
    let mut colour = ink.colour;
    let mut marks = if colour.is_empty() {
        0
    } else {
        add_colour(page, &mut mask, &ink.mask, colour)?
    };
    // The grading reader deliberately picks a dominant colour. For the
    // supplementary print layer, isolate strong blue on a red-marked sheet too.
    if colour != "蓝" {
        let mut blue = GrayImage::new(w, h);
        let mut count = 0;
        for (src, p) in page.pixels().zip(blue.pixels_mut()) {
            let [r, g, b] = src.0;
            if b.saturating_sub(r.max(g)) >= 48 && r.max(g) < 165 {
                p[0] = 255;
                count += 1;
            }
        }
        if count >= 30 && count * 25 <= blue.as_raw().len() {
            let n = add_colour(page, &mut mask, &blue, "蓝")?;
            if n > 0 {
                colour = if marks == 0 { "蓝" } else { "多色" };
                marks += n;
            }
        }
    }
    let before = coloured(page, &mask);
    if marks > 0 && (before < 30 || before * 25 > mask.as_raw().len()) {
        return Ok(None);
    }
    let dark_marks = add_dark(page, &mut mask)?;
    if marks + dark_marks == 0
        || mask.as_raw().iter().filter(|p| **p != 0).count() * 20 > mask.as_raw().len()
    {
        return Ok(None);
    }
    let mut print = ink::print_layer(page, &mask)?;
    // Inpainting expands the mask by two pixels. Never lose black print
    // adjacent to handwriting, even when the glyph lies inside a ring.
    let mut dark = 0;
    for ((dst, src), m) in print.pixels_mut().zip(page.pixels()).zip(mask.pixels()) {
        let [r, g, b] = src.0;
        if m[0] == 0 && r.max(g).max(b) < 175 && r.max(g).max(b) - r.min(g).min(b) < 40 {
            *dst = *src;
        }
        dark += usize::from(dst.0.iter().all(|&c| c < 150));
    }
    if dark < 100 || coloured(&print, &mask) * 4 > before {
        return Ok(None);
    }
    Ok(Some(Layer {
        page: print,
        colour: if marks == 0 { "深色" } else { colour },
        marks: marks + dark_marks,
        dark_marks,
    }))
}
