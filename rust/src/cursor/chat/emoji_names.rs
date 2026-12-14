//! Emoji-only WeChat nicknames. OCR reads the green "@微信" label but nothing
//! before it, so the symbols are compared with the images WeCom itself draws:
//! its bundled Apple-style emoji, and the Windows emoji font for newer ones.
//! A nickname is returned only when every symbol has one clearly closest match.
use answer_vision::photos::resize_pixels;
use image::{RgbImage, RgbaImage};
use regex::Regex;
use std::ops::RangeInclusive;
use std::sync::{LazyLock, OnceLock};

const INK: u8 = 18;
const COARSE: usize = 16;
const SHORTLIST: usize = 16;
const MAX_DISTANCE: f32 = 9.0;
const LEAD_RATIO: f32 = 1.5;
const LEAD_GAP: f32 = 2.0;
const MAX_RUNS: usize = 6;
const MAX_ASPECT_CHANGE: f32 = 1.25;
const MIN_RUN_INK: u32 = 6;
// How much closer (in log aspect ratio) a run's proportions must come to the symbol
// it matches once its baseline columns are left out, for those columns to be a mark
// of their own rather than part of the symbol.
const MARK_FIT: f32 = 0.03;

pub(crate) struct Template {
    text: String,
    image: RgbaImage,
    // Whether the whole image is the emoji cell (bundled images), or only its
    // inked part is meaningful (font renders with arbitrary margins).
    cell: bool,
    content: [u32; 4],
    coarse: Vec<u8>,
}

impl Template {
    pub(crate) fn new(text: String, image: RgbaImage, cell: bool) -> Option<Self> {
        let mut content = alpha_box(&image)?;
        let mut image = image;
        if !cell {
            // Only the inked part of a font render is meaningful.
            image = crop_rgba(&image, content);
            content = [0, 0, image.width() - 1, image.height() - 1];
        }
        let coarse = premultiplied(&crop_rgba(&image, content), COARSE, COARSE);
        Some(Self {
            text,
            image,
            cell,
            content,
            coarse,
        })
    }
}

pub(super) fn templates() -> &'static [Template] {
    static ALL: OnceLock<Vec<Template>> = OnceLock::new();
    ALL.get_or_init(sources::load)
}

/// `glyphs` is the part of the nickname line left of the green label.
pub(super) fn read(
    glyphs: &RgbImage,
    background: [u8; 3],
    templates: &[Template],
) -> Option<String> {
    if templates.is_empty() {
        return None;
    }
    let runs = runs(glyphs, background);
    // A small mark beside the symbols ("🌨️." or "。🌨️") is part of the name but
    // cannot be read; dropping it would give two students one identity.
    if runs.is_empty() || runs.len() > MAX_RUNS || runs.iter().any(|r| r.2 < MIN_RUN_INK) {
        return None;
    }
    // A mark touching a symbol ("🌨️." drawn as one run) is a character of its
    // own when the run is recognised without it and, with it, is either not
    // recognised or keeps the proportions of what it matched clearly less well;
    // `read_mixed` reads both. A symbol whose own edge sits on the baseline (a
    // boot's sole, a boat's hull) keeps its proportions only whole, so it and the
    // rest of the name are read as before. Only the run a mark came from decides.
    if runs
        .iter()
        .any(|&run| nickname_parts(glyphs, background, run, templates).len() > 1)
    {
        return None;
    }
    let runs: Vec<(u32, u32)> = runs.into_iter().map(|r| (r.0, r.1)).collect();
    // A symbol may contain blank columns (two eyes), and two symbols may touch
    // only through anti-aliasing. Try every grouping of the column runs and
    // accept the nickname only if all confident groupings spell the same text.
    let n = runs.len();
    let mut memo: Vec<Vec<Option<Option<String>>>> = vec![vec![None; n]; n];
    let mut found = Vec::new();
    spell(
        glyphs,
        background,
        templates,
        &runs,
        0,
        String::new(),
        &mut memo,
        &mut found,
    );
    found.sort();
    found.dedup();
    match found.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

// A full stop or comma can touch the emoji before it through anti-aliasing,
// so the two form one column run. Columns at either end of a run whose ink
// lies wholly in the bottom 40% of the line are such a mark: split them off.
// A round emoji's narrow edge columns are centred, not on the baseline.
// Returns each run with whether it is such a mark.
fn split_baseline_marks(
    view: &RgbImage,
    bg: [u8; 3],
    runs: Vec<(u32, u32, u32)>,
) -> Vec<(u32, u32, bool)> {
    let h = view.height();
    let low = |x: u32| {
        let mut ink = (0..h).filter(|&y| contrast(view.get_pixel(x, y).0, bg) >= INK);
        ink.next().is_some_and(|top| top * 5 >= h * 3)
    };
    let mut out = vec![];
    for (left, right, _) in runs {
        let (mut l, mut r) = (left, right);
        while l < r && low(l) {
            l += 1;
        }
        while r > l && low(r) {
            r -= 1;
        }
        if l == r && low(l) {
            out.push((left, right, true));
            continue;
        }
        if l > left {
            out.push((left, l - 1, true));
        }
        out.push((l, r, false));
        if r < right {
            out.push((r + 1, right, true));
        }
    }
    out
}

// 严格读取和混排读取必须对同一段保留相同的字形边界。
fn nickname_parts(
    view: &RgbImage,
    bg: [u8; 3],
    run: (u32, u32, u32),
    templates: &[Template],
) -> Vec<(u32, u32, bool)> {
    let parts = split_baseline_marks(view, bg, vec![run]);
    if parts.len() == 1 {
        return parts;
    }
    let misfit = |l: u32, r: u32| {
        let b = ink_box(view, bg, l, r)?;
        let (_, index) = identify_best(view, bg, b, templates)?;
        let c = templates[index].content;
        let seen = (b[2] - b[0] + 1) as f32 / (b[3] - b[1] + 1) as f32;
        let drawn = (c[2] - c[0] + 1) as f32 / (c[3] - c[1] + 1) as f32;
        Some((seen / drawn).ln().abs())
    };
    if parts.iter().filter(|p| !p.2).any(|p| {
        misfit(p.0, p.1).is_some_and(|trimmed| {
            misfit(run.0, run.1).is_none_or(|whole| trimmed + MARK_FIT < whole)
        })
    }) {
        parts
    } else {
        vec![(run.0, run.1, false)]
    }
}

const MAX_MIXED_RUNS: usize = 12;
const MAX_EMOJI_RUNS: usize = 4;

#[derive(Clone, PartialEq)]
enum Part {
    Emoji(String),
    Other(usize),
}

/// Nicknames that mix emoji with marks or text OCR can read ("🌨️.", "。🌨️",
/// "小🌨️"). Each emoji is read from the templates under the same rules as
/// `read`; every other stretch is passed to `text` as its own crop, and the
/// nickname is returned only if each of those reads. At least one emoji must
/// be read, and the reading that covers the most columns as emoji must be the
/// only one.
pub(super) fn read_mixed(
    glyphs: &RgbImage,
    background: [u8; 3],
    templates: &[Template],
    text: &mut dyn FnMut(&RgbImage) -> Option<String>,
) -> Option<String> {
    mixed(glyphs, background, templates, text, None)
}

// For a legible OCR name, only search runs with a filled patch. Thin text strokes
// and single-pixel ClearType fringes do not provide evidence for a visual identity.
pub(super) struct Candidates {
    spans: Vec<(u32, u32, u32)>,
    columns: Vec<u32>,
    joined_ranges: Vec<RangeInclusive<u32>>,
    pub single_symbol: bool,
}
impl Candidates {
    pub fn any(&self) -> bool { !self.columns.is_empty() }
    fn within(&self, left: u32, right: u32) -> bool {
        self.columns.iter().any(|x| (left..=right).contains(x))
    }
}

fn joined_range(
    view: &RgbImage, bg: [u8; 3], left: u32, patch: u32, fill: [u8; 3],
) -> Option<RangeInclusive<u32>> {
    let filled = |x| {
        let mut consecutive = 0;
        for y in 0..view.height() {
            let p = view.get_pixel(x, y).0;
            if contrast(p, bg) >= 6 && contrast(p, fill) <= 12 {
                consecutive += 1;
                if consecutive >= 2 { return true; }
            } else {
                consecutive = 0;
            }
        }
        false
    };
    // Common darkening across RGB separates a grey stroke from a ClearType fringe.
    let stroke = |x| (0..view.height()).any(|y| {
        let p = view.get_pixel(x, y).0;
        p.iter().max().unwrap() - p.iter().min().unwrap() < 36
            && (0..3).all(|c| bg[c].saturating_sub(p[c]) >= 64)
    });
    let mut fill_start = patch;
    while fill_start > left && filled(fill_start - 1) { fill_start -= 1; }
    let mut strokes = (left..fill_start).filter(|&x| stroke(x));
    let first = strokes.next()?;
    strokes.next()?;
    // Observed transitions span 0–6 columns. Score both ends of the eight-column
    // window regardless of intermediate ink, including dark pixels in a balloon tail.
    Some((first + 1).max(fill_start.saturating_sub(8))..=fill_start)
}

fn joined_start(
    view: &RgbImage, bg: [u8; 3], starts: RangeInclusive<u32>, right: u32, templates: &[Template],
) -> Option<(u32, usize)> {
    let mut lowest = f32::INFINITY;
    let mut best: Option<(u32, usize)> = None;
    let end = (right + 4).min(view.width());
    for start in starts {
        let Some([l, t, r, b]) = ink_box(view, bg, start, right) else { continue };
        // Keep the normal alignment margin on the right, and exclude text on the left.
        let crop = image::imageops::crop_imm(view, start, 0, end - start, view.height()).to_image();
        let bounds = [l - start, t, r - start, b];
        let Some((distance, index)) = identify_best(&crop, bg, bounds, templates) else { continue };
        if distance < lowest {
            lowest = distance;
            best = Some((start, index));
        } else if distance == lowest
            && best.is_some_and(|(_, i)| templates[i].text != templates[index].text)
        {
            best = None;
        }
    }
    best
}

pub(super) fn candidates(view: &RgbImage, bg: [u8; 3]) -> Candidates {
    let mut found = Candidates {
        spans: runs(view, bg), columns: Vec::new(), joined_ranges: Vec::new(), single_symbol: false,
    };
    if found.spans.len() > MAX_MIXED_RUNS { return found; }
    for &(l, r, _) in &found.spans {
        let Some([_, t, _, b]) = ink_box(view, bg, l, r) else { continue };
        if (b - t + 1) * 2 < view.height() { continue; }
        let mut dark_symbol = None;
        let core_width = (r - l + 1).div_ceil(2).max(5);
        let core_height = (b - t + 1).div_ceil(2).max(5);
        'scan: for y in t..=b - 2 {
            for x in l..=r - 2 {
                let p = view.get_pixel(x, y).0;
                let delta = contrast(p, bg);
                if delta < 6 || !(y..y+3).all(|yy| (x..x+3).all(|xx| {
                    let px = view.get_pixel(xx, yy).0;
                    contrast(px, bg) >= 6 && contrast(px, p) <= 12
                })) { continue; }
                let coloured = p.iter().max().unwrap() - p.iter().min().unwrap() >= 36;
                // White fill differs from the chat background by 10 levels; its
                // pale grey rim by 26. Ink darker than the background keeps the old gap.
                let gap = if (0..3).all(|c| p[c] >= bg[c]) { 16 } else { 24 };
                let rim = |xx| contrast(view.get_pixel(xx, y+1).0, bg) >= delta.saturating_add(gap);
                if coloured || delta <= 110 && (l..x).any(rim) && (x+3..=r).any(rim) {
                    found.columns.push(x + 1);
                    if let Some(range) = joined_range(view, bg, l, x + 1, p) {
                        found.joined_ranges.push(range);
                    }
                    let width = found.spans.last().unwrap().1 - found.spans[0].0 + 1;
                    found.single_symbol = width <= view.height() && found.spans.iter().all(|&(a, _, ink)| {
                        a == l || ink <= MIN_RUN_INK
                    });
                    dark_symbol = None;
                    break 'scan;
                }
                // Keep solid dark symbols eligible for template matching. Their
                // core must cover half the glyph in both directions, not just a thick stroke.
                if dark_symbol.is_none() && delta > 110 && x + core_width <= r + 1 && y + core_height <= b + 1
                    && (y..y + core_height).all(|yy| (x..x + core_width).all(|xx| contrast(view.get_pixel(xx, yy).0, p) <= 12))
                {
                    dark_symbol = Some(x);
                }
            }
        }
        found.columns.extend(dark_symbol);
    }
    found
}

pub(super) fn mixed(
    glyphs: &RgbImage, background: [u8; 3], templates: &[Template],
    text: &mut dyn FnMut(&RgbImage) -> Option<String>, candidates: Option<&Candidates>,
) -> Option<String> {
    if templates.is_empty() {
        return None;
    }
    let detected;
    let layout = match candidates {
        Some(c) => c,
        None => {
            detected = self::candidates(glyphs, background);
            &detected
        }
    };
    if layout.spans.len() > MAX_MIXED_RUNS {
        return None;
    }
    let mut joined = Vec::new();
    let split: Vec<_> = layout.spans
        .iter().copied()
        .flat_map(|run| {
            if let Some(range) = layout.joined_ranges.iter().find(|r| (run.0..=run.1).contains(r.start()))
                && let Some((start, index)) = joined_start(glyphs, background, range.clone(), run.1, templates)
            {
                joined.push((start, run.1, index));
                let mut parts = vec![(run.0, start - 1, false)];
                parts.extend(nickname_parts(glyphs, background, (start, run.1, 0), templates));
                parts
            } else if candidates.is_none_or(|c| c.within(run.0, run.1)) {
                nickname_parts(glyphs, background, run, templates)
            } else {
                vec![(run.0, run.1, false)]
            }
        })
        .collect();
    let n = split.len();
    if n == 0 || n > MAX_MIXED_RUNS {
        return None;
    }
    let runs: Vec<(u32, u32)> = split.iter().map(|r| (r.0, r.1)).collect();
    // Emoji fill the line's height, and never take in a mark split off them.
    let tall = |s: usize, e: usize| {
        if split[s..=e].iter().any(|r| r.2)
            || candidates.is_some_and(|c| !c.within(runs[s].0, runs[e].1)) {
            return None;
        }
        ink_box(glyphs, background, runs[s].0, runs[e].1)
            .filter(|b| (b[3] - b[1] + 1) * 2 >= glyphs.height())
    };
    let mut memo: Vec<Vec<Option<Option<String>>>> = vec![vec![None; n]; n];
    // best[i]: emoji-covered runs, the parts, and whether another reading of
    // runs i.. covers as many runs with different parts.
    let mut best: Vec<(usize, Vec<Part>, bool)> = vec![(0, vec![], false); n + 1];
    for i in (0..n).rev() {
        let mut options = vec![(
            best[i + 1].0,
            [vec![Part::Other(i)], best[i + 1].1.clone()].concat(),
            best[i + 1].2,
        )];
        for e in i..n.min(i + MAX_EMOJI_RUNS) {
            let symbol = memo[i][e]
                .get_or_insert_with(|| {
                    let b = tall(i, e)?;
                    let start = runs[i].0;
                    if let Some(&(_, right, index)) = joined.iter().find(|j| j.0 == start) {
                        if runs[e].1 == right {
                            return Some(templates[index].text.clone());
                        }
                        // The three-pixel scoring margin must not include the touching Han strokes.
                        let symbol = image::imageops::crop_imm(glyphs, start, 0,
                            glyphs.width() - start, glyphs.height()).to_image();
                        identify(&symbol, background, [b[0]-start,b[1],b[2]-start,b[3]], templates)
                    } else {
                        identify(glyphs, background, b, templates)
                    }
                })
                .clone();
            if let Some(symbol) = symbol {
                options.push((
                    best[e + 1].0 + e - i + 1,
                    [vec![Part::Emoji(symbol)], best[e + 1].1.clone()].concat(),
                    best[e + 1].2,
                ));
            }
        }
        let top = options.iter().map(|o| o.0).max().unwrap_or(0);
        let mut kept = options.into_iter().filter(|o| o.0 == top);
        let mut chosen = kept.next()?;
        for other in kept {
            chosen.2 |= other.1 != chosen.1 || other.2;
        }
        best[i] = chosen;
    }
    let (covered, parts, ambiguous) = best.swap_remove(0);
    if covered == 0 || ambiguous {
        return None;
    }
    let mut name = String::new();
    let mut k = 0;
    while k < parts.len() {
        match &parts[k] {
            Part::Emoji(symbol) => {
                name.push_str(symbol);
                k += 1;
            }
            Part::Other(first) => {
                let mut last = *first;
                while let Some(Part::Other(next)) = parts.get(k + 1) {
                    last = *next;
                    k += 1;
                }
                let (left, right) = (runs[*first].0, runs[last].1);
                let crop =
                    image::imageops::crop_imm(glyphs, left, 0, right - left + 1, glyphs.height())
                        .to_image();
                let other = text(&crop)?;
                if other.trim().is_empty() {
                    return None;
                }
                name.push_str(&other);
                k += 1;
            }
        }
    }
    Some(name)
}

#[allow(clippy::too_many_arguments)]
fn spell(
    view: &RgbImage,
    bg: [u8; 3],
    templates: &[Template],
    runs: &[(u32, u32)],
    start: usize,
    text: String,
    memo: &mut Vec<Vec<Option<Option<String>>>>,
    found: &mut Vec<String>,
) {
    if start == runs.len() {
        found.push(text);
        return;
    }
    for end in start..runs.len() {
        let symbol = memo[start][end]
            .get_or_insert_with(|| {
                ink_box(view, bg, runs[start].0, runs[end].1)
                    .and_then(|b| identify(view, bg, b, templates))
            })
            .clone();
        if let Some(symbol) = symbol {
            spell(
                view,
                bg,
                templates,
                runs,
                end + 1,
                format!("{text}{symbol}"),
                memo,
                found,
            );
        }
    }
}

fn contrast(p: [u8; 3], bg: [u8; 3]) -> u8 {
    (0..3).map(|i| p[i].abs_diff(bg[i])).max().unwrap()
}

// Column runs of ink separated by blank columns, with their ink pixel counts.
fn runs(view: &RgbImage, bg: [u8; 3]) -> Vec<(u32, u32, u32)> {
    let counts: Vec<u32> = (0..view.width())
        .map(|x| {
            (0..view.height())
                .filter(|&y| contrast(view.get_pixel(x, y).0, bg) >= INK)
                .count() as u32
        })
        .collect();
    let mut out: Vec<(u32, u32, u32)> = vec![];
    for (x, &c) in counts.iter().enumerate() {
        let x = x as u32;
        if c == 0 {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 + 1 == x => {
                last.1 = x;
                last.2 += c;
            }
            _ => out.push((x, x, c)),
        }
    }
    out
}

fn ink_box(view: &RgbImage, bg: [u8; 3], left: u32, right: u32) -> Option<[u32; 4]> {
    let mut b = [right, view.height(), left, 0];
    let mut any = false;
    for x in left..=right {
        for y in 0..view.height() {
            if contrast(view.get_pixel(x, y).0, bg) >= INK {
                any = true;
                b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            }
        }
    }
    (any && b[3] - b[1] >= 7 && b[2] - b[0] >= 3).then_some(b)
}

fn alpha_box(im: &RgbaImage) -> Option<[u32; 4]> {
    let mut b = [im.width(), im.height(), 0, 0];
    let mut any = false;
    for (x, y, p) in im.enumerate_pixels() {
        if p[3] >= 10 {
            any = true;
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
    }
    any.then_some(b)
}

fn crop_rgba(im: &RgbaImage, [l, t, r, b]: [u32; 4]) -> RgbaImage {
    image::imageops::crop_imm(im, l, t, r - l + 1, b - t + 1).to_image()
}

// Resize in premultiplied space so transparent edges do not bleed colour.
fn premultiplied(im: &RgbaImage, w: usize, h: usize) -> Vec<u8> {
    let mut data = im.as_raw().clone();
    for p in data.as_chunks_mut::<4>().0 {
        for c in 0..3 {
            p[c] = (u16::from(p[c]) * u16::from(p[3]) / 255) as u8;
        }
    }
    resize_pixels(&data, im.width() as usize, im.height() as usize, 4, w, h)
}

fn over(prem: &[u8], bg: [u8; 3]) -> [f32; 3] {
    let a = f32::from(prem[3]) / 255.0;
    [0, 1, 2].map(|c| (f32::from(prem[c]) + (1.0 - a) * f32::from(bg[c])).min(255.0))
}

// Returns the symbol text when one template is clearly closest.
fn identify(view: &RgbImage, bg: [u8; 3], b: [u32; 4], templates: &[Template]) -> Option<String> {
    identify_best(view, bg, b, templates).map(|(_, i)| templates[i].text.clone())
}

// The template of the symbol in `b`, when one symbol is clearly closest.
fn identify_best(
    view: &RgbImage,
    bg: [u8; 3],
    b: [u32; 4],
    templates: &[Template],
) -> Option<(f32, usize)> {
    let fine = ranked(view, bg, b, templates);
    let (d1, best) = *fine.first()?;
    let d2 = fine
        .iter()
        .find(|(_, i)| templates[*i].text != templates[best].text)
        .map_or(f32::INFINITY, |r| r.0);
    (d1 <= MAX_DISTANCE && d2 >= d1 * LEAD_RATIO && d2 - d1 >= LEAD_GAP).then_some((d1, best))
}

#[cfg(test)]
pub(super) fn closest(
    view: &RgbImage,
    bg: [u8; 3],
    templates: &[Template],
    label_x: Option<u32>,
) -> Vec<(String, f32)> {
    let w = label_x.map_or(view.width(), |x| x.saturating_sub(2));
    let v = image::imageops::crop_imm(view, 0, 0, w, view.height()).to_image();
    let runs = runs(&v, bg);
    let (Some(first), Some(last)) = (runs.first(), runs.last()) else {
        return vec![];
    };
    let Some(b) = ink_box(&v, bg, first.0, last.1) else {
        return vec![];
    };
    ranked(&v, bg, b, templates)
        .into_iter()
        .take(3)
        .map(|(d, i)| (templates[i].text.clone(), d))
        .collect()
}

// Templates closest to the symbol in `b`, best first: a cheap comparison of
// all templates, then a careful alignment of the shortlist.
fn ranked(view: &RgbImage, bg: [u8; 3], b: [u32; 4], templates: &[Template]) -> Vec<(f32, usize)> {
    let (bw, bh) = (b[2] - b[0] + 1, b[3] - b[1] + 1);
    let crop = image::imageops::crop_imm(view, b[0], b[1], bw, bh).to_image();
    let seen: Vec<f32> = resize_pixels(crop.as_raw(), bw as usize, bh as usize, 3, COARSE, COARSE)
        .into_iter()
        .map(f32::from)
        .collect();
    let bgf = bg.map(f32::from);
    // A symbol keeps its proportions; a cut or merged shape does not.
    let aspect = bw as f32 / bh as f32;
    let mut coarse: Vec<(f32, usize)> = templates
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            let c = t.content;
            let ratio = aspect / ((c[2] - c[0] + 1) as f32 / (c[3] - c[1] + 1) as f32);
            (1.0 / MAX_ASPECT_CHANGE..=MAX_ASPECT_CHANGE).contains(&ratio)
        })
        .map(|(i, t)| {
            let mut sum = 0.0;
            for (px, s) in t
                .coarse
                .as_chunks::<4>()
                .0
                .iter()
                .zip(seen.as_chunks::<3>().0)
            {
                let a = f32::from(px[3]) / 255.0;
                for c in 0..3 {
                    sum += (f32::from(px[c]) + (1.0 - a) * bgf[c] - s[c]).abs();
                }
            }
            (sum / seen.len() as f32, i)
        })
        .collect();
    coarse.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut fine: Vec<(f32, usize)> = coarse
        .iter()
        .take(SHORTLIST)
        .map(|&(_, i)| (aligned(view, bg, b, &templates[i]), i))
        .collect();
    fine.sort_by(|a, b| a.0.total_cmp(&b.0));
    fine
}

// Smallest mean colour difference over a window around the symbol, trying a
// few sizes and offsets so sub-pixel placement and edge fading do not matter.
fn aligned(view: &RgbImage, bg: [u8; 3], b: [u32; 4], t: &Template) -> f32 {
    let (vw, vh) = (view.width() as i32, view.height() as i32);
    let win = [
        (b[0] as i32 - 3).max(0),
        (b[1] as i32 - 3).max(0),
        (b[2] as i32 + 3).min(vw - 1),
        (b[3] as i32 + 3).min(vh - 1),
    ];
    let m = (b[2] - b[0] + 1).max(b[3] - b[1] + 1) as i32;
    let center = (
        (b[0] + b[2] + 1) as f32 / 2.0,
        (b[1] + b[3] + 1) as f32 / 2.0,
    );
    let content = crop_rgba(&t.image, t.content);
    let mut best = f32::INFINITY;
    let mut try_image = |im: &RgbaImage, side: i32| {
        if side < 4 {
            return;
        }
        let scale = side as f32 / im.width().max(im.height()) as f32;
        let w = ((im.width() as f32 * scale).round() as usize).max(1);
        let h = ((im.height() as f32 * scale).round() as usize).max(1);
        let px = premultiplied(im, w, h);
        for dy in -2..=2 {
            for dx in -2..=2 {
                let x0 = (center.0 - w as f32 / 2.0).round() as i32 + dx;
                let y0 = (center.1 - h as f32 / 2.0).round() as i32 + dy;
                let mut sum = 0.0;
                let mut n = 0.0;
                for y in win[1]..=win[3] {
                    for x in win[0]..=win[2] {
                        let seen = view.get_pixel(x as u32, y as u32).0;
                        let (tx, ty) = (x - x0, y - y0);
                        let drawn = if tx >= 0 && ty >= 0 && (tx as usize) < w && (ty as usize) < h
                        {
                            let i = (ty as usize * w + tx as usize) * 4;
                            over(&px[i..i + 4], bg)
                        } else {
                            bg.map(f32::from)
                        };
                        for c in 0..3 {
                            sum += (drawn[c] - f32::from(seen[c])).abs();
                        }
                        n += 3.0;
                    }
                }
                best = best.min(sum / n);
            }
        }
    };
    for side in m - 2..=m + 6 {
        try_image(&content, side);
    }
    if t.cell {
        // Bundled images are the whole emoji cell; the inked part is a little
        // smaller than the cell, so the cell is scaled slightly larger.
        for side in m - 1..=m + 5 {
            try_image(&t.image, side);
        }
    }
    best
}

static PRESENTATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\p{Emoji_Presentation}$").unwrap());

/// Text for a code point sequence such as `1F328` or `1F44D_1F3FB`. A single
/// code point that is text by default gets U+FE0F, as WeChat stores it.
pub(crate) fn sequence_text(code: &str) -> Option<String> {
    let chars = code
        .split('_')
        .map(|h| u32::from_str_radix(h, 16).ok().and_then(char::from_u32))
        .collect::<Option<Vec<char>>>()?;
    let mut text: String = chars.iter().collect();
    if let [c] = chars.as_slice()
        && !PRESENTATION.is_match(c.encode_utf8(&mut [0; 4]))
    {
        text.push('\u{FE0F}');
    }
    (!text.is_empty()).then_some(text)
}

#[cfg(not(windows))]
mod sources {
    pub(super) fn load() -> Vec<super::Template> {
        vec![]
    }
}

#[cfg(windows)]
mod sources;

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    const BG: [u8; 3] = [245, 247, 250];

    // A synthetic 36x36 "emoji": a coloured disc with a mark whose position
    // and colour distinguish one template from another.
    fn disc(face: [u8; 3], mark: [u8; 3], mark_at: (u32, u32)) -> RgbaImage {
        let mut im = RgbaImage::from_pixel(36, 36, Rgba([0, 0, 0, 0]));
        for (x, y, p) in im.enumerate_pixels_mut() {
            let (dx, dy) = (x as f32 - 17.5, y as f32 - 17.5);
            let r = (dx * dx + dy * dy).sqrt();
            if r <= 16.0 {
                let a = ((16.0 - r) * 255.0).clamp(0.0, 255.0) as u8;
                *p = Rgba([
                    face[0],
                    face[1],
                    face[2],
                    a.max(if r < 15.0 { 255 } else { 0 }),
                ]);
            }
            let (mx, my) = (x as i32 - mark_at.0 as i32, y as i32 - mark_at.1 as i32);
            if (0..8).contains(&mx) && (0..8).contains(&my) {
                *p = Rgba([mark[0], mark[1], mark[2], 255]);
            }
        }
        im
    }

    fn template(text: &str, im: RgbaImage) -> Template {
        Template::new(text.into(), im, true).unwrap()
    }

    // Draw templates as WeCom would: scaled to a small cell on the background.
    fn line(symbols: &[&RgbaImage], cell: u32, offset: f32) -> RgbImage {
        let gap = 3;
        let width = 4 + symbols.len() as u32 * (cell + gap) + 4;
        let mut view = RgbImage::from_pixel(width, cell + 8, image::Rgb(BG));
        for (i, s) in symbols.iter().enumerate() {
            // Render at 4x then box-average down for a sub-pixel offset.
            let big = cell * 4;
            let scaled =
                image::imageops::resize(*s, big, big, image::imageops::FilterType::Triangle);
            let shift = (offset * 4.0).round() as u32;
            let x0 = 4 + i as u32 * (cell + gap);
            for y in 0..cell {
                for x in 0..cell {
                    let mut acc = [0.0f32; 3];
                    for sy in 0..4 {
                        for sx in 0..4 {
                            let (bx, by) = (
                                (x * 4 + sx).saturating_sub(shift),
                                (y * 4 + sy).saturating_sub(shift),
                            );
                            let p = scaled.get_pixel(bx.min(big - 1), by.min(big - 1)).0;
                            let a = f32::from(p[3]) / 255.0;
                            for c in 0..3 {
                                acc[c] += f32::from(p[c]) * a + f32::from(BG[c]) * (1.0 - a);
                            }
                        }
                    }
                    view.put_pixel(
                        x0 + x,
                        4 + y,
                        image::Rgb(acc.map(|v| (v / 16.0).round() as u8)),
                    );
                }
            }
        }
        view
    }

    fn set() -> (Vec<Template>, RgbaImage, RgbaImage) {
        let snow = disc([205, 215, 230], [120, 190, 240], (10, 22));
        let sun = disc([250, 200, 40], [200, 60, 30], (20, 8));
        let templates = vec![
            template("🌨\u{fe0f}", snow.clone()),
            template("🌞", sun.clone()),
            template("🔵", disc([40, 110, 230], [40, 110, 230], (0, 0))),
        ];
        (templates, snow, sun)
    }

    #[test]
    fn joined_colour_and_white_rim() {
        let bg = [245, 247, 250];
        let mut patch = RgbImage::from_pixel(20, 22, image::Rgb(bg));
        for rim_delta in [25, 26] {
            for y in 3..18 {
                for x in 3..17 {
                    let rim = x == 3 || x == 16 || y == 3 || y == 17;
                    let rgb = if rim { bg.map(|c| c - rim_delta) } else { [255; 3] };
                    patch.put_pixel(x, y, image::Rgb(rgb));
                }
            }
            assert_eq!(candidates(&patch, bg).any(), rim_delta == 26);
        }

        let icon = RgbaImage::from_fn(14, 15, |x, y| {
            if (5..9).contains(&x) && (4..8).contains(&y) {
                Rgba([246, 188, 45, 255])
            } else {
                Rgba([36, 121, 202, 255])
            }
        });
        let mut line = RgbImage::from_pixel(32, 22, image::Rgb(bg));
        for x in 2..16 {
            for y in 3..18 {
                if matches!(x, 2 | 8 | 15) || matches!(y, 3 | 9 | 17) {
                    line.put_pixel(x, y, image::Rgb(bg.map(|c| c - 72)));
                }
            }
        }
        for (x, y, p) in icon.enumerate_pixels() {
            line.put_pixel(16 + x, 3 + y, image::Rgb([p[0], p[1], p[2]]));
        }
        let marked = candidates(&line, bg);
        assert_eq!(marked.joined_ranges, std::slice::from_ref(&(8..=16)));
        let templates = [template("🔷", icon)];
        assert_eq!(mixed(&line, bg, &templates, &mut |text| {
            (text.width() == 14).then(|| "甲".to_owned())
        }, Some(&marked)).as_deref(), Some("甲🔷"));
        for x in 2..16 {
            for y in 3..18 { line.put_pixel(x, y, image::Rgb([39; 3])); }
        }
        // Even with the same candidate range, an unreadable left half cannot supply a name.
        let solid = candidates(&line, bg);
        assert_eq!(solid.joined_ranges, std::slice::from_ref(&(8..=16)));
        assert_eq!(mixed(&line, bg, &templates, &mut |_| None, Some(&solid)), None);
        let dark = image::imageops::crop_imm(&line, 2, 0, 14, 22).to_image();
        assert!(candidates(&dark, bg).any());

        // Only two neutral columns in the lower half, with shallow ink all the way to the fill.
        for x in 2..16 {
            for y in 3..18 {
                let depth = if (x == 6 || x == 12) && y == 17 { 64 } else { 32 };
                line.put_pixel(x, y, image::Rgb(bg.map(|v| v - depth)));
            }
        }
        assert_eq!(candidates(&line, bg).joined_ranges, std::slice::from_ref(&(8..=16)));
        line.put_pixel(6, 17, image::Rgb(bg.map(|v| v - 32)));
        assert!(candidates(&line, bg).joined_ranges.is_empty());
    }

    #[test]
    fn joined_cuts_choose_lowest_distance_and_reject_tied_names() {
        let whole = RgbaImage::from_fn(22, 16, |x, _| {
            if x < 6 { Rgba([230, 40, 30, 255]) } else { Rgba([30, 150, 200, 255]) }
        });
        let view = RgbImage::from_fn(22, 16, |x, y| {
            let [r, g, b, _] = whole.get_pixel(x, y).0;
            image::Rgb([r, g, b])
        });
        let suffix = crop_rgba(&whole, [6, 0, 21, 15]);
        let templates = [template("🌞", whole), template("🔷", suffix)];
        assert_eq!(joined_start(&view, BG, 0..=0, 21, &templates), Some((0, 0)));
        assert_eq!(joined_start(&view, BG, 5..=6, 21, &templates), Some((6, 1)));
        assert_eq!(joined_start(&view, BG, 0..=6, 21, &templates), None);
    }

    #[test]
    fn aa_039_emoji_nickname_is_read_despite_sub_pixel_differences() {
        let (templates, snow, sun) = set();
        for offset in [0.0, 0.25, 0.5] {
            let view = line(&[&snow], 22, offset);
            assert_eq!(read(&view, BG, &templates).as_deref(), Some("🌨\u{fe0f}"));
        }
        let view = line(&[&sun, &snow], 22, 0.25);
        assert_eq!(read(&view, BG, &templates).as_deref(), Some("🌞🌨\u{fe0f}"));
    }

    #[test]
    fn fs_read_156_bundled_emoji_drawn_by_the_font_is_read() {
        // WeCom bundles the emoji (a shaded snout) but drew this nickname with the
        // Windows emoji font (a flat one): a different picture of the same symbol.
        let bundled = disc([214, 120, 140], [110, 40, 60], (11, 14));
        let mut font = RgbaImage::from_pixel(36, 36, Rgba([0, 0, 0, 0]));
        for (x, y, p) in font.enumerate_pixels_mut() {
            let (dx, dy) = ((x as f32 - 17.5) / 16.0, (y as f32 - 17.5) / 13.0);
            if dx * dx + dy * dy <= 1.0 {
                *p = Rgba([250, 128, 128, 255]);
            }
            let nostril = |cx: f32| {
                ((x as f32 - cx) / 3.0).powi(2) + ((y as f32 - 17.5) / 6.0).powi(2) <= 1.0
            };
            if nostril(11.0) || nostril(24.0) {
                *p = Rgba([30, 30, 30, 255]);
            }
        }
        let (mut templates, snow, _) = set();
        templates.push(template("🐽", bundled.clone()));
        let drawn = line(&[&font], 22, 0.25);
        assert_eq!(read(&drawn, BG, &templates), None);
        templates.push(Template::new("🐽".into(), font.clone(), false).unwrap());
        for view in [drawn, line(&[&bundled], 22, 0.25), line(&[&font], 18, 0.0)] {
            assert_eq!(read(&view, BG, &templates).as_deref(), Some("🐽"));
        }
        assert_eq!(
            read(&line(&[&snow], 22, 0.0), BG, &templates).as_deref(),
            Some("🌨\u{fe0f}")
        );
    }

    #[test]
    fn aa_039_unknown_close_cut_or_missing_symbols_fall_back() {
        let (templates, snow, sun) = set();
        // Not in the set at all.
        let heart = disc([230, 40, 120], [255, 255, 255], (14, 14));
        assert_eq!(read(&line(&[&heart], 22, 0.0), BG, &templates), None);
        // One symbol known, one unknown: the whole nickname falls back.
        assert_eq!(read(&line(&[&snow, &heart], 22, 0.0), BG, &templates), None);
        // Two templates that differ only invisibly at this size are ambiguous.
        let mut twin = snow.clone();
        twin.put_pixel(35, 0, Rgba([0, 0, 0, 40]));
        let close = vec![
            template("🌨\u{fe0f}", snow.clone()),
            template("🌧\u{fe0f}", twin),
        ];
        assert_eq!(read(&line(&[&snow], 22, 0.0), BG, &close), None);
        // A symbol cut in half by the frame edge.
        let full = line(&[&sun], 22, 0.0);
        let half = image::imageops::crop_imm(&full, 0, 0, 4 + 11, full.height()).to_image();
        assert_eq!(read(&half, BG, &templates), None);
        // A small mark beside the symbol ("🌨️.") is part of the name and cannot
        // be read, so the name is not reduced to the emoji alone.
        let mut dotted = line(&[&snow], 22, 0.0);
        for (x, y) in [(28, 24), (29, 24), (28, 25), (29, 25)] {
            dotted.put_pixel(x, y, image::Rgb([90, 90, 90]));
        }
        assert_eq!(read(&dotted, BG, &templates), None);
        // No templates available (no WeCom, no font).
        assert_eq!(read(&line(&[&snow], 22, 0.0), BG, &[]), None);
    }

    #[test]
    fn fs_read_042_emoji_beside_a_mark_or_text_reads_every_part() {
        let (templates, snow, sun) = set();
        // AA-066: an emoji and a full stop touching its edge, so the two
        // are one column run. The emoji alone is not enough for `read`.
        let mut dotted = line(&[&snow], 22, 0.0);
        let edge = runs(&dotted, BG)[0].1 + 1;
        for x in edge..edge + 2 {
            for y in 23..26 {
                dotted.put_pixel(x, y, image::Rgb([90, 90, 90]));
            }
        }
        assert_eq!(runs(&dotted, BG).len(), 1);
        assert_eq!(read(&dotted, BG, &templates), None);
        let mut seen = vec![];
        let mut dot = |part: &RgbImage| {
            seen.push(part.width());
            Some(".".to_owned())
        };
        assert_eq!(
            read_mixed(&dotted, BG, &templates, &mut dot).as_deref(),
            Some("🌨\u{fe0f}.")
        );
        // Only the mark was passed on to be read, not the emoji.
        assert_eq!(seen, [2]);
        // Text before and between emoji: each stretch is read on its own.
        let mut view = line(&[&sun, &snow], 22, 0.0);
        let mut wide = RgbImage::from_pixel(view.width() + 20, view.height(), image::Rgb(BG));
        image::imageops::replace(&mut wide, &view, 20, 0);
        for y in 6..26 {
            for x in 4..16 {
                wide.put_pixel(x, y, image::Rgb([70, 70, 70]));
            }
        }
        view = wide;
        let mut han = |part: &RgbImage| (part.width() == 12).then(|| "小".to_owned());
        assert_eq!(
            read_mixed(&view, BG, &templates, &mut han).as_deref(),
            Some("小🌞🌨\u{fe0f}")
        );
        // A part that cannot be read, an unknown emoji, or no emoji at all: no name.
        assert_eq!(read_mixed(&dotted, BG, &templates, &mut |_| None), None);
        assert_eq!(
            read_mixed(&dotted, BG, &templates, &mut |_| Some(String::new())),
            None
        );
        let heart = disc([230, 40, 120], [255, 255, 255], (14, 14));
        let mut unknown = line(&[&heart], 22, 0.0);
        for x in edge..edge + 2 {
            for y in 23..26 {
                unknown.put_pixel(x, y, image::Rgb([90, 90, 90]));
            }
        }
        assert_eq!(
            read_mixed(&unknown, BG, &templates, &mut |_| Some("?".into())),
            None
        );
        let mut text_only = RgbImage::from_pixel(30, 30, image::Rgb(BG));
        for y in 6..26 {
            for x in 4..16 {
                text_only.put_pixel(x, y, image::Rgb([70, 70, 70]));
            }
        }
        assert_eq!(
            read_mixed(&text_only, BG, &templates, &mut |_| Some("小".into())),
            None
        );
        assert_eq!(
            read_mixed(&dotted, BG, &[], &mut |_| Some(".".into())),
            None
        );
        // A round emoji's narrow edge columns are not split off as marks.
        let round = line(&[&snow], 22, 0.25);
        let split = split_baseline_marks(&round, BG, runs(&round, BG));
        assert!(split.len() == 1 && !split[0].2, "{split:?}");
        // A symbol whose own edge sits on the baseline is still read whole:
        // without that edge it is not recognised, so the edge is not a mark.
        // A boot: a tall shaft on the right, its sole reaching left on the baseline.
        let mut boot = RgbaImage::from_pixel(36, 36, Rgba([0, 0, 0, 0]));
        for (x, y, p) in boot.enumerate_pixels_mut() {
            if x >= 18 && y >= 2 || y >= 29 {
                *p = Rgba([120, 80, 40, 255]);
            }
            if (22..30).contains(&x) && (6..12).contains(&y) {
                *p = Rgba([200, 200, 200, 255]);
            }
        }
        let shoe = vec![template("🥾", boot.clone())];
        let drawn = line(&[&boot], 22, 0.0);
        assert!(
            split_baseline_marks(&drawn, BG, runs(&drawn, BG))
                .iter()
                .any(|r| r.2)
        );
        assert_eq!(read(&drawn, BG, &shoe).as_deref(), Some("🥾"));
        // Even when the boot without its sole looks like another known symbol, the
        // boot is recognised whole, so neither it nor an emoji before it is handed
        // to the mixed reading (which would read the sole as a full stop).
        let mut shaft = boot.clone();
        for (x, _, p) in shaft.enumerate_pixels_mut() {
            if x < 18 {
                *p = Rgba([0, 0, 0, 0]);
            }
        }
        let boots = vec![template("🥾", boot.clone()), template("👢", shaft.clone())];
        assert_eq!(read(&drawn, BG, &boots).as_deref(), Some("🥾"));
        // 末尾另有句点，必须走混排路径；识别时仍保留整只鞋。
        let mut dotted_boot = drawn.clone();
        let dot_x = runs(&dotted_boot, BG)[0].1 + 3;
        for y in 24..26 {
            dotted_boot.put_pixel(dot_x, y, image::Rgb([90, 90, 90]));
        }
        assert_eq!(read(&dotted_boot, BG, &boots), None);
        assert_eq!(
            read_mixed(&dotted_boot, BG, &boots, &mut |crop| (crop.width() == 1)
                .then(|| ".".to_owned()))
            .as_deref(),
            Some("🥾.")
        );
        let (mut all, _, sun) = set();
        all.push(template("🥾", boot.clone()));
        all.push(template("👢", shaft));
        let pair = line(&[&sun, &boot], 22, 0.0);
        assert_eq!(read(&pair, BG, &all).as_deref(), Some("🌞🥾"));
    }

    #[test]
    fn aa_039_emoji_names_are_exact_keys_not_unread_names() {
        use crate::cursor::fingerprint::{
            exact_unicode_name_key, name_similarity, norm_name, read_name,
        };
        // OCR symbols alone still do not count as a read nickname.
        assert!(!read_name("🌨\u{fe0f}"));
        assert_eq!(norm_name("🌨\u{fe0f}"), "🌨");
        assert_eq!(norm_name(" 🌨 "), norm_name("🌨\u{fe0f}"));
        assert_ne!(norm_name("🌨\u{fe0f}"), norm_name("🌧\u{fe0f}"));
        assert_ne!(norm_name("🌨\u{fe0f}"), norm_name(""));
        assert!(exact_unicode_name_key(&norm_name("🌨\u{fe0f}")));
        assert_eq!(
            name_similarity(&norm_name("🌨\u{fe0f}"), &norm_name("🌧\u{fe0f}")),
            0.0
        );
        assert_eq!(norm_name("☆"), "☆");
        // Emoji outside the "other symbol" category are exact keys too.
        for (a, b) in [
            ("‼\u{fe0f}", "⁉\u{fe0f}"),
            ("#\u{fe0f}\u{20e3}", "*\u{fe0f}\u{20e3}"),
            ("↔\u{fe0f}", "〰\u{fe0f}"),
        ] {
            assert!(
                !norm_name(a).is_empty() && norm_name(a) != norm_name(b),
                "{a}"
            );
        }
        // Punctuation-only OCR noise is still an unread name.
        assert_eq!(norm_name("."), "");
        assert_eq!(norm_name("·"), "");
        // Existing keys are unchanged.
        assert_eq!(norm_name("可乐导演"), "可乐导演");
        assert_eq!(norm_name("π"), "π");
        assert_eq!(norm_name("B."), "b");
    }

    #[test]
    fn aa_039_text_default_symbols_get_emoji_presentation() {
        assert_eq!(sequence_text("1F328").as_deref(), Some("🌨\u{fe0f}"));
        assert_eq!(sequence_text("1F600").as_deref(), Some("😀"));
        assert_eq!(sequence_text("1F44D_1F3FB").as_deref(), Some("👍🏻"));
        assert_eq!(sequence_text("ZZ"), None);
    }
}
