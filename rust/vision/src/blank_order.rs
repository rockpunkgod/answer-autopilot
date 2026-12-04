//! Number the blanks of a grammar-fill passage that is printed without blank numbers.
//!
//! Students write their answers on the printed rules, so handwriting crosses or covers most
//! of each rule and OCR reads the handwriting into the sentence. A rule is followed from any
//! stretch that is dark with paper just below it, and kept only if ink continues across almost
//! every column: printed text leaves paper between its letters, a rule does not. Photos of
//! curled pages bend each text line by more than a line spacing across the page, so blanks are
//! put on lines by following the local text slope to the page centre before they are counted.
use crate::{
    detector::{PageOcr, Row},
    photos::{self, PhotoResult},
};
use image::{GrayImage, Rgb, RgbImage, imageops};
use regex::Regex;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::SystemTime,
};

/// One printed answer rule, with the row it runs along at each end.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rule {
    left: i32,
    right: i32,
    y_left: i32,
    y_right: i32,
}
impl Rule {
    fn y_at(&self, x: i32) -> f64 {
        if self.right <= self.left {
            return f64::from(self.y_left);
        }
        let t = f64::from((x - self.left).clamp(0, self.right - self.left))
            / f64::from(self.right - self.left);
        f64::from(self.y_left) + t * f64::from(self.y_right - self.y_left)
    }
    fn middle(&self) -> f64 {
        f64::from(self.y_left + self.y_right) / 2.0
    }
}

/// The printed words read on the same text line just before and after one blank. Either side
/// is empty when the blank starts or ends its line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Blank {
    pub before: String,
    pub after: String,
}

struct Masks<'a> {
    g: &'a GrayImage,
    w: i32,
    h: i32,
    d: i32,
}
impl<'a> Masks<'a> {
    fn new(g: &'a GrayImage, text: i32) -> Self {
        Self {
            g,
            w: g.width() as i32,
            h: g.height() as i32,
            d: (text / 8).max(3),
        }
    }
    fn inside(&self, y: i32) -> bool {
        y >= self.d && y < self.h - self.d
    }
    fn at(&self, x: i32, y: i32) -> i32 {
        i32::from(self.g.get_pixel(x as u32, y as u32)[0])
    }
    /// Darker than the paper a few pixels above and below: a thin horizontal stroke.
    fn thin(&self, x: i32, y: i32) -> bool {
        self.at(x, y - self.d).min(self.at(x, y + self.d)) - self.at(x, y) >= 21
    }
    fn dark(&self, x: i32, y: i32) -> bool {
        let paper = self.at(x, y - self.d).max(self.at(x, y + self.d));
        self.at(x, y) * 100 <= paper * 75 || self.thin(x, y)
    }
    /// Dark with paper just below; handwriting standing on a rule keeps this true.
    fn hard(&self, x: i32, y: i32) -> bool {
        self.at(x, y + self.d) - self.at(x, y) >= 21 && self.dark(x, y)
    }
}

struct Walk {
    end: i32,
    y: i32,
    hard: i32,
    dark: i32,
}
fn walk(m: &Masks, start: i32, y: i32, step: i32, gap: i32) -> Walk {
    let (mut x, mut y) = (start, y);
    let mut out = Walk {
        end: start,
        y,
        hard: 0,
        dark: 0,
    };
    let (mut miss, mut since, mut hard, mut dark) = (0, 0, 0, 0);
    loop {
        x += step;
        if x < 0 || x >= m.w || miss > gap {
            return out;
        }
        let hit = [y, y - 1, y + 1]
            .into_iter()
            .find(|&r| m.inside(r) && (r == y || since >= 6) && m.hard(x, r));
        let seen = hit.is_some() || (y - 1..=y + 1).any(|r| m.inside(r) && m.dark(x, r));
        if let Some(r) = hit {
            if r != y {
                since = 0;
            }
            y = r;
            hard += 1;
        }
        since += 1;
        if seen {
            dark += 1;
            miss = 0;
            out = Walk {
                end: x,
                y,
                hard,
                dark,
            };
        } else {
            miss += 1;
        }
    }
}

/// Printed answer rules in a page whose body text is about `text` pixels tall.
fn rules(g: &GrayImage, text: i32) -> Vec<Rule> {
    let m = Masks::new(g, text);
    let seed = (text * 35 / 100).max(6);
    let gap = (text / 7).max(3);
    let mut seeds = Vec::new();
    for y in m.d..m.h - m.d {
        let mut x = 0;
        while x < m.w {
            if !m.hard(x, y) {
                x += 1;
                continue;
            }
            let a = x;
            while x < m.w && m.hard(x, y) {
                x += 1;
            }
            if x - a >= seed {
                seeds.push((x - a, a, x - 1, y));
            }
        }
    }
    seeds.sort_unstable_by(|a, b| b.cmp(a));
    let mut found: Vec<Rule> = Vec::new();
    let mut tried: Vec<(i32, i32, i32)> = Vec::new();
    for (length, a, b, y) in seeds {
        let covered = found.iter().any(|r| {
            a >= r.left - 2
                && b <= r.right + 2
                && (r.y_at(a) - f64::from(y)).abs() <= 0.6 * f64::from(text)
        });
        if covered
            || tried
                .iter()
                .any(|&(l, r, row)| a >= l && b <= r && (row - y).abs() <= 1)
        {
            continue;
        }
        let right = walk(&m, b, y, 1, gap);
        let left = walk(&m, a, y, -1, gap);
        tried.push((left.end, right.end, y));
        let span = right.end - left.end + 1;
        let dark = f64::from(length + left.dark + right.dark) / f64::from(span);
        let hard = f64::from(length + left.hard + right.hard) / f64::from(span);
        let long = span * 10 >= text * 18 && dark >= 0.92 && hard >= 0.4;
        let clean = span * 10 >= text * 12 && dark >= 0.97 && hard >= 0.9;
        if long || clean {
            found.push(Rule {
                left: left.end,
                right: right.end,
                y_left: left.y,
                y_right: right.y,
            });
        }
    }
    // A thick rule is found once per pixel row; keep one rule per stroke.
    let mut merged: Vec<Rule> = Vec::new();
    found.sort_by_key(|r| r.left);
    for r in found {
        if let Some(same) = merged.iter_mut().find(|o| {
            let overlap = o.right.min(r.right) - o.left.max(r.left);
            overlap * 2 > (o.right - o.left).min(r.right - r.left)
                && (o.middle() - r.middle()).abs() <= 0.6 * f64::from(text)
        }) {
            if r.left < same.left {
                (same.left, same.y_left) = (r.left, r.y_left);
            }
            if r.right > same.right {
                (same.right, same.y_right) = (r.right, r.y_right);
            }
        } else {
            merged.push(r);
        }
    }
    merged
}

/// Local slope of the printed text lines, measured in overlapping tiles by the sharpest
/// horizontal ink profile.
struct Slopes {
    tiles: Vec<(f64, f64, f64, f64)>,
    width: f64,
    height: f64,
}
impl Slopes {
    fn new(g: &GrayImage, text: i32) -> Self {
        let (w, h) = (g.width() as i32, g.height() as i32);
        let tw = (text * 8).max(32);
        let tall = (text * 3).max(16);
        let mut tiles = Vec::new();
        let mut y0 = 0;
        while y0 < h {
            let mut x0 = 0;
            while x0 < w {
                if let Some(tile) = tile(g, x0, y0, (x0 + tw).min(w), (y0 + tall).min(h)) {
                    tiles.push(tile);
                }
                x0 += tw / 2;
            }
            y0 += tall / 2;
        }
        Self {
            tiles,
            width: f64::from(tw),
            height: f64::from(tall),
        }
    }
    fn slope(&self, x: f64, y: f64) -> f64 {
        let (mut sum, mut weight) = (0.0, 0.0);
        for &(cx, cy, s, w) in &self.tiles {
            let k =
                w * (-(((cx - x) / self.width).powi(2) + ((cy - y) / self.height).powi(2))).exp();
            sum += k * s;
            weight += k;
        }
        if weight > 1e-9 { sum / weight } else { 0.0 }
    }
    /// The row at `to` of the text line through (`x`, `y`).
    fn follow(&self, x: f64, y: f64, to: f64) -> f64 {
        let step = (self.width / 8.0).max(4.0) * (to - x).signum();
        let (mut x, mut y) = (x, y);
        while (to - x).abs() > step.abs() {
            y += self.slope(x + step / 2.0, y) * step;
            x += step;
        }
        y + self.slope(x, y) * (to - x)
    }
}
fn tile(g: &GrayImage, x0: i32, y0: i32, x1: i32, y1: i32) -> Option<(f64, f64, f64, f64)> {
    let mut lumas = Vec::new();
    for y in y0..y1 {
        for x in (x0..x1).step_by(2) {
            lumas.push(g.get_pixel(x as u32, y as u32)[0]);
        }
    }
    if lumas.len() < 64 {
        return None;
    }
    let mut sorted = lumas.clone();
    sorted.sort_unstable();
    let paper = i32::from(sorted[sorted.len() * 9 / 10]);
    let cx = f64::from(x0 + x1) / 2.0;
    let mut ink = Vec::new();
    let mut i = 0;
    for y in y0..y1 {
        for x in (x0..x1).step_by(2) {
            if i32::from(lumas[i]) * 100 <= paper * 70 {
                ink.push((f64::from(x) - cx, f64::from(y)));
            }
            i += 1;
        }
    }
    if ink.len() * 50 < lumas.len() {
        return None;
    }
    let scores = (-30..=30)
        .map(|k| {
            let s = f64::from(k) * 0.004;
            let mut bins = vec![0u32; (y1 - y0) as usize + 400];
            for &(dx, y) in &ink {
                let v = (y - f64::from(y0) - s * dx).round() as i64 + 200;
                if let Some(b) = usize::try_from(v).ok().and_then(|v| bins.get_mut(v)) {
                    *b += 1;
                }
            }
            let sharp = bins.iter().map(|&n| f64::from(n).powi(2)).sum::<f64>() / ink.len() as f64;
            (sharp, s)
        })
        .collect::<Vec<_>>();
    let (best, slope) = scores
        .iter()
        .copied()
        .fold((0.0, 0.0), |a, b| if b.0 > a.0 { b } else { a });
    let mut sharp = scores.iter().map(|v| v.0).collect::<Vec<_>>();
    sharp.sort_by(f64::total_cmp);
    let gain = (best - sharp[sharp.len() / 2]) / best;
    (gain > 0.02).then_some((cx, f64::from(y0 + y1) / 2.0, slope, gain))
}

/// Indexes of `points` (text positions) in reading order: by text line, then left to right.
fn reading_order(points: &[(f64, f64)], slopes: &Slopes, text: f64, width: f64) -> Vec<usize> {
    let lines = points
        .iter()
        .map(|&(x, y)| slopes.follow(x, y, width / 2.0))
        .collect::<Vec<_>>();
    let mut order = (0..points.len()).collect::<Vec<_>>();
    order.sort_by(|&a, &b| lines[a].total_cmp(&lines[b]));
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in order {
        match groups.last_mut() {
            Some(g) if lines[i] - lines[g[0]] <= 0.5 * text => g.push(i),
            _ => groups.push(vec![i]),
        }
    }
    groups
        .into_iter()
        .flat_map(|mut g| {
            g.sort_by(|&a, &b| points[a].0.total_cmp(&points[b].0));
            g
        })
        .collect()
}

static GRAMMAR: LazyLock<Regex> = LazyLock::new(|| Regex::new("语法填空").unwrap());
static SECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:[一二三四五六七八九十]+\s*[、.．]|第[一二三四五六七八九十]+\s*(?:部分|节)|[ⅠⅡⅢⅣⅤⅥ]+\s*[.．、])").unwrap()
});
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:[,.]\d+)*").unwrap());
static LETTERS: LazyLock<Regex> = LazyLock::new(|| Regex::new("[A-Za-z]").unwrap());
/// A bracketed hint word read just after a blank; handwriting often hides its opening bracket.
static HINT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^A-Za-z(（]{0,2}[(（]?\s*[A-Za-z]{2,}\s*[)）]").unwrap());
/// A grammar-fill passage has about ten blanks; far more rules mean the page is not one.
const BLANKS: std::ops::RangeInclusive<usize> = 5..=15;

/// The rows between the grammar-fill heading and the next section heading. A page with other
/// sections but no grammar-fill heading cannot be bounded.
fn section(rows: &[Row], height: i32) -> Option<(i32, i32)> {
    let heading = rows
        .iter()
        .filter(|r| GRAMMAR.is_match(&r.1) && !r.1.contains("单句"))
        .min_by_key(|r| r.0[1]);
    let Some(heading) = heading else {
        return (!rows.iter().any(|r| SECTION.is_match(&r.1))).then_some((0, height));
    };
    let top = heading.0[3];
    let bottom = rows
        .iter()
        .filter(|r| r.0[1] > top && SECTION.is_match(&r.1))
        .map(|r| r.0[1])
        .min()
        .unwrap_or(height);
    Some((top, bottom))
}
/// Blank numbers printed in the passage run as consecutive small integers.
fn numbered(rows: &[&Row]) -> bool {
    let mut numbers = rows
        .iter()
        .flat_map(|r| {
            NUMBER
                .find_iter(&r.1)
                .map(|m| m.as_str().parse::<u32>().ok())
        })
        .flatten()
        .filter(|n| (1..100).contains(n))
        .collect::<Vec<_>>();
    // Other numeric literals can appear between printed blank numbers, and tilted OCR rows
    // can be returned out of order. Neither should make a numbered page look unnumbered.
    numbers.sort_unstable();
    numbers.dedup();
    numbers
        .windows(3)
        .any(|w| w[1] == w[0] + 1 && w[2] == w[1] + 1)
}
/// Body text height: tilted rows only grow taller, so the lowest row height counts, unless
/// it is far below the rest.
fn text_height(rows: &[&Row]) -> i32 {
    let mut heights = rows
        .iter()
        .filter(|r| r.2 >= 0.8 && LETTERS.find_iter(&r.1).count() >= 4)
        .map(|r| r.0[3] - r.0[1])
        .collect::<Vec<_>>();
    if heights.is_empty() {
        return 0;
    }
    heights.sort_unstable();
    let middle = heights[heights.len() / 2];
    heights
        .into_iter()
        .find(|&v| v * 10 >= middle * 6)
        .unwrap_or(middle)
}

/// Text along a bent line from `x0` to `x1`, `above`..`below` pixels around the line through
/// (`x0`, `y0`), straightened column by column.
fn strip(
    image: &RgbImage,
    slopes: &Slopes,
    x0: i32,
    x1: i32,
    y0: f64,
    above: i32,
    below: i32,
) -> Option<RgbImage> {
    if x1 - x0 < 8 {
        return None;
    }
    let mut out = RgbImage::from_pixel(
        (x1 - x0) as u32,
        (above + below) as u32,
        Rgb([255, 255, 255]),
    );
    let mut y = y0;
    for x in x0..x1 {
        if (x - x0) % 8 == 0 {
            y = slopes.follow(f64::from(x0), y0, f64::from(x));
        }
        for dy in 0..above + below {
            let source = y.round() as i32 - above + dy;
            if (0..image.height() as i32).contains(&source) {
                out.put_pixel(
                    (x - x0) as u32,
                    dy as u32,
                    *image.get_pixel(x as u32, source as u32),
                );
            }
        }
    }
    Some(out)
}
fn words(text: &str, first: bool) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>();
    let keep = if first {
        &words[..words.len().min(6)]
    } else {
        &words[words.len().saturating_sub(6)..]
    };
    keep.join(" ")
}

fn read(ocr: &mut PageOcr, path: &Path) -> PhotoResult<Vec<Blank>> {
    let image = photos::thumbnail(&photos::load(path)?, 2500);
    let (_, image) = ocr.upright(&image)?;
    let rows = ocr.rows(&image, true, false)?;
    let Some((top, bottom)) = section(&rows, image.height() as i32) else {
        return Ok(Vec::new());
    };
    let body = rows
        .iter()
        .filter(|r| r.0[1] + r.0[3] > 2 * top && r.0[1] + r.0[3] < 2 * bottom)
        .collect::<Vec<_>>();
    let text = text_height(&body);
    if text < 12 || numbered(&body) {
        return Ok(Vec::new());
    }
    let gray = imageops::grayscale(&image);
    let found = rules(&gray, text)
        .into_iter()
        .filter(|r| r.middle() > f64::from(top) && r.middle() < f64::from(bottom))
        .collect::<Vec<_>>();
    if !BLANKS.contains(&found.len()) {
        return Ok(Vec::new());
    }
    let slopes = Slopes::new(&gray, text);
    let lift = 0.5 * f64::from(text);
    let points = found
        .iter()
        .map(|r| (f64::from(r.left), f64::from(r.y_left) - lift))
        .collect::<Vec<_>>();
    let order = reading_order(&points, &slopes, f64::from(text), f64::from(image.width()));
    let found = order.into_iter().map(|i| found[i]).collect::<Vec<_>>();
    let line = |r: &Rule| {
        slopes.follow(
            f64::from(r.left),
            r.y_at(r.left),
            f64::from(image.width()) / 2.0,
        )
    };
    let (above, below) = (text * 6 / 5, text / 6);
    let reach = text * 10;
    let mut crops = Vec::new();
    let mut sides = Vec::new();
    for (i, r) in found.iter().enumerate() {
        let same = |j: usize| (line(&found[j]) - line(r)).abs() <= 0.5 * f64::from(text);
        let start = i
            .checked_sub(1)
            .filter(|&j| same(j))
            .map_or(0, |j| found[j].right + 2)
            .max(r.left - reach);
        let end = Some(i + 1)
            .filter(|&j| j < found.len() && same(j))
            .map_or(image.width() as i32, |j| found[j].left - 2)
            .min(r.right + reach);
        for (n, (x0, x1, x)) in [(start, r.left - 2, r.left), (r.right + 2, end, r.right)]
            .into_iter()
            .enumerate()
        {
            let y = slopes.follow(f64::from(x), r.y_at(x), f64::from(x0));
            if let Some(c) = strip(&image, &slopes, x0, x1, y, above, below) {
                crops.push(c);
                sides.push((i, n));
            }
        }
    }
    let readings = ocr.isolated_readings(&mut crops)?;
    let mut blanks = vec![Blank::default(); found.len()];
    for ((i, n), (text, confidence)) in sides.into_iter().zip(readings) {
        if confidence < 0.5 {
            continue;
        }
        if n == 0 {
            blanks[i].before = words(&text, false);
        } else {
            blanks[i].after = words(&text, true);
        }
    }
    // Most blanks of a grammar-fill passage carry a hint word; ruled lines elsewhere do not.
    let hinted = blanks.iter().filter(|b| HINT.is_match(&b.after)).count();
    if hinted * 5 < blanks.len() * 2 {
        return Ok(Vec::new());
    }
    Ok(blanks)
}

type Entry = ((PathBuf, SystemTime, u64), Vec<Blank>);
static CACHE: LazyLock<Mutex<VecDeque<Entry>>> = LazyLock::new(Mutex::default);

/// Blanks of the grammar-fill passage on this photo in reading order, when the passage prints
/// no blank numbers. Empty when the passage is numbered, cannot be bounded on the page, or
/// shows fewer than three rules.
pub fn unnumbered_blanks(ocr: &mut PageOcr, path: &Path) -> PhotoResult<Vec<Blank>> {
    let meta = path.metadata()?;
    let key = (path.to_owned(), meta.modified()?, meta.len());
    if let Ok(cache) = CACHE.lock()
        && let Some(hit) = cache.iter().find(|v| v.0 == key)
    {
        return Ok(hit.1.clone());
    }
    let blanks = read(ocr, path)?;
    if let Ok(mut cache) = CACHE.lock() {
        cache.push_back((key, blanks.clone()));
        if cache.len() > 32 {
            cache.pop_front();
        }
    }
    Ok(blanks)
}

#[cfg(test)]
mod tests {
    use super::{Slopes, numbered, reading_order, rules};
    use image::{GrayImage, Luma};

    fn ink(g: &mut GrayImage, x: f64, y: f64, value: u8) {
        let (x, y) = (x.round() as i64, y.round() as i64);
        if (0..i64::from(g.width())).contains(&x) && (0..i64::from(g.height())).contains(&y) {
            g.put_pixel(x as u32, y as u32, Luma([value]));
        }
    }
    fn stroke(g: &mut GrayImage, from: (f64, f64), to: (f64, f64), width: i32, value: u8) {
        let steps = (to.0 - from.0).abs().max((to.1 - from.1).abs()).ceil() as i32 * 2;
        for i in 0..=steps {
            let t = f64::from(i) / f64::from(steps.max(1));
            let (x, y) = (from.0 + t * (to.0 - from.0), from.1 + t * (to.1 - from.1));
            for dx in 0..width {
                for dy in 0..width {
                    ink(g, x + f64::from(dx), y + f64::from(dy), value);
                }
            }
        }
    }

    #[test]
    fn fs_vision_015_printed_blank_numbers_survive_interleaving_and_ocr_order() {
        let row = |s: &str| ([0, 0, 300, 20], s.to_owned(), 0.95);
        let body = [
            row("___56___ (make) in a room with 9 windows"),
            row("___58___ (carry) by people"),
            row("___57___ (use) in a garden"),
        ];
        assert!(numbered(&body.iter().collect::<Vec<_>>()));
        assert!(!numbered(&[&body[0], &body[1]]));
    }

    /// A photographed grammar-fill page without blank numbers: the lines tilt and bend by
    /// more than a line spacing across the page, and every printed rule carries a handwritten
    /// answer whose strokes cross it. The first blank on the second line sits higher on the
    /// photo than the last blank on the first line.
    #[test]
    fn fs_vision_015_unnumbered_blanks_on_a_curled_page_are_counted_in_reading_order() {
        let text = 30;
        let mut g = GrayImage::from_pixel(1600, 520, Luma([226]));
        let base = |line: i32, x: f64| {
            80.0 + 60.0 * f64::from(line) + 0.05 * x - 10.0 * ((x - 800.0) / 800.0).powi(2)
        };
        // (line, left end) of each printed rule, in reading order.
        let blanks = [
            (0, 1380.0),
            (1, 120.0),
            (1, 700.0),
            (2, 1000.0),
            (3, 200.0),
            (3, 1300.0),
            (4, 600.0),
            (5, 90.0),
        ];
        let length = 110.0;
        for line in 0..6 {
            let mut x = 60.0;
            let mut letter = 0;
            while x < 1540.0 {
                if blanks
                    .iter()
                    .any(|&(l, b)| l == line && x > b - 14.0 && x < b + length + 10.0)
                {
                    x += 11.0;
                    continue;
                }
                let y = base(line, x);
                let top = if letter % 3 == 0 { 22.0 } else { 15.0 };
                stroke(&mut g, (x, y - top), (x, y), 3, 40);
                if letter % 2 == 0 {
                    stroke(&mut g, (x, y), (x + 6.0, y + 0.3), 2, 40);
                }
                letter += 1;
                x += if letter % 6 == 0 { 27.0 } else { 11.0 };
            }
        }
        for &(line, left) in &blanks {
            let rule = |x: f64| base(line, x) + 6.0;
            let mut x = left;
            while x < left + length {
                stroke(&mut g, (x, rule(x)), (x + 1.0, rule(x + 1.0)), 2, 70);
                x += 1.0;
            }
            for i in 0..3 {
                let x = left + 15.0 + 32.0 * f64::from(i);
                stroke(&mut g, (x, rule(x) - 24.0), (x + 9.0, rule(x) + 4.0), 3, 50);
            }
            let pen = left + 48.0;
            stroke(
                &mut g,
                (pen, rule(pen) - 3.0),
                (pen + 28.0, rule(pen + 28.0) - 3.0),
                3,
                50,
            );
        }

        let found = rules(&g, text);
        assert_eq!(found.len(), blanks.len(), "{found:?}");
        let points = found
            .iter()
            .map(|r| (f64::from(r.left), f64::from(r.y_left) - 15.0))
            .collect::<Vec<_>>();
        let slopes = Slopes::new(&g, text);
        let order = reading_order(&points, &slopes, f64::from(text), 1600.0);
        let lefts = order.iter().map(|&i| found[i].left).collect::<Vec<_>>();
        for (left, &(_, expected)) in lefts.iter().zip(&blanks) {
            assert!((f64::from(*left) - expected).abs() <= 8.0, "{lefts:?}");
        }
        // Sorting by the row on the photo alone would put line 2 before the end of line 1.
        let mut by_row = (0..found.len()).collect::<Vec<_>>();
        by_row.sort_by_key(|&i| found[i].y_left);
        assert_ne!(by_row, order);
    }
}
