//! Associate corrections on a tilted cloze answer table with their printed option rows.
use crate::{detector::Row, grade_inputs::crop, ink, photos::PhotoResult};
use image::{GrayImage, Rgb, RgbImage};
use regex::Regex;
use std::{collections::BTreeMap, ops::Range, sync::LazyLock};
pub mod reading;

pub struct Table {
    pub numbers: Range<i32>,
    pub closeups: BTreeMap<i32, [RgbImage; 2]>,
    pub passage_bounds: [i32; 2],
}
#[derive(Clone, Copy)]
struct Line {
    x: i32,
    y: f64,
    slope: f64,
}
impl Line {
    fn distance(&self, x: i32, y: i32) -> f64 {
        (f64::from(y) - self.y - f64::from(x - self.x) * self.slope).abs()
    }
}
struct Grid {
    first: i32,
    step: f64,
    top: i32,
    bottom: i32,
    title_bottom: i32,
    lines: Vec<Line>,
}
static OPTION_B: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^B\s*[.．]\s*[a-zA-Z]").unwrap());
static OPTION_D: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^D\s*[.．]\s*[a-zA-Z]").unwrap());
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d+)\s*[.．、]?\s*A\s*[.．]").unwrap());
fn quantile(data: &mut [f64], q: f64) -> f64 {
    data.sort_unstable_by(f64::total_cmp);
    let pos = q * (data.len() - 1) as f64;
    let low = data[pos.floor() as usize];
    let high = data[pos.ceil() as usize];
    low + (high - low) * pos.fract()
}
fn grid(rows: &[Row], height: i32) -> Option<Grid> {
    let titles: Vec<_> = rows
        .iter()
        .filter(|(_, t, _)| t.contains("完形填空"))
        .collect();
    let [title] = titles.as_slice() else {
        return None;
    };
    let mut sorted: Vec<_> = rows.iter().filter(|(b, _, _)| b[1] > title.0[3]).collect();
    sorted.sort_by_key(|r| r.0[1]);
    let mut options = Vec::new();
    let mut ends = Vec::new();
    let mut numbers = Vec::new();
    for (b, t, _) in sorted {
        let mid = f64::from(b[1] + b[3]) / 2.;
        if OPTION_B.is_match(t) {
            options.push((b[0], mid));
        }
        if OPTION_D.is_match(t) {
            ends.push((b[0], mid));
        }
        if let Some(n) = NUMBER.captures(t) {
            numbers.push((n[1].parse::<i32>().ok()?, b[0], mid));
        }
    }
    if numbers.len() < 3 || options.len() < 3 || ends.len() != options.len() {
        return None;
    }
    options.sort_by(|a, b| a.1.total_cmp(&b.1));
    ends.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut gaps: Vec<_> = options.windows(2).map(|w| w[1].1 - w[0].1).collect();
    let step = quantile(&mut gaps, 0.5);
    if step <= 0.
        || options.windows(2).any(|w| {
            let dy = w[1].1 - w[0].1;
            f64::from((w[1].0 - w[0].0).abs()) > step || dy <= 0.6 * step || dy >= 1.5 * step
        })
    {
        return None;
    }
    let (first, ax, ay) = numbers[0];
    let offset = options[0].1 - ay;
    if offset.abs() >= step || ax >= options[0].0 {
        return None;
    }
    for (n, x, y) in numbers {
        let (i, &(bx, by)) = options.iter().enumerate().min_by(|(_, a), (_, b)| {
            (a.1 - y - offset)
                .abs()
                .total_cmp(&(b.1 - y - offset).abs())
        })?;
        let expected = first.checked_add(i as i32)?;
        if x >= bx
            || (by - y - offset).abs() > 0.55 * step
            || (expected != n && !(x == 0 && expected.to_string().ends_with(&n.to_string())))
        {
            return None;
        }
    }
    let top = (ay.min(options[0].1) - step).max(0.) as i32;
    let bottom = height.min((options.last()?.1 + 2. * step) as i32);
    if bottom <= top {
        return None;
    }
    let mut lines = Vec::new();
    for ((x, y), (right, end_y)) in options.into_iter().zip(ends) {
        if right <= x || (end_y - y).abs() > 2. * step {
            return None;
        }
        lines.push(Line {
            x,
            y: y - f64::from(top),
            slope: (end_y - y) / f64::from(right - x),
        });
    }
    Some(Grid {
        first,
        step,
        top,
        bottom,
        title_bottom: title.0[3],
        lines,
    })
}
fn assign(mask: &GrayImage, grid: &Grid) -> PhotoResult<Vec<usize>> {
    let width = mask.width() as usize;
    let mut assigned = vec![0; width * mask.height() as usize];
    for [left, top, right, bottom] in ink::red_marks(mask)? {
        let mut pixels = Vec::new();
        let mut counts = vec![0usize; grid.lines.len()];
        for y in top..bottom {
            for x in left..right {
                if mask.get_pixel(x as u32, y as u32)[0] == 0 {
                    continue;
                }
                let mut best = 0.55 * grid.step;
                let mut nearest = None;
                for (i, line) in grid.lines.iter().enumerate() {
                    let d = line.distance(x, y);
                    if d < best {
                        best = d;
                        nearest = Some(i);
                    }
                }
                if let Some(i) = nearest {
                    counts[i] += 1;
                }
                pixels.push((x, y));
            }
        }
        let peak = counts.iter().copied().max().unwrap_or(0);
        if peak < 20 {
            continue;
        }
        let hits: Vec<_> = if f64::from(bottom - top) < 1.6 * grid.step {
            counts
                .iter()
                .position(|&count| count == peak)
                .into_iter()
                .collect()
        } else {
            counts
                .iter()
                .enumerate()
                .filter(|(_, count)| **count >= 20 && **count as f64 >= 0.35 * peak as f64)
                .map(|(i, _)| i)
                .collect()
        };
        for (x, y) in pixels {
            if let Some(&idx) = hits.iter().min_by(|&&a, &&b| {
                grid.lines[a]
                    .distance(x, y)
                    .total_cmp(&grid.lines[b].distance(x, y))
            }) {
                assigned[y as usize * width + x as usize] = idx + 1;
            }
        }
    }
    Ok(assigned)
}
fn chroma(p: Rgb<u8>, colour: &str) -> f64 {
    let [r, g, b] = p.0.map(f64::from);
    match colour {
        "红" => r - g.max(b),
        "绿" => g - r.max(b),
        "蓝" => b - r.max(g),
        "紫" => r.min(b) - g,
        "金" => r.min(g) - b,
        _ => 0.,
    }
}
pub fn locate(
    ocr: &mut crate::detector::PageOcr,
    image: &RgbImage,
    rows: &[Row],
) -> PhotoResult<Option<Table>> {
    let Some(grid) = grid(rows, image.height() as i32) else {
        return Ok(None);
    };
    let w = image.width() as i32;
    let tile = crop(image, [0, grid.top, w, grid.bottom]);
    let h = tile.height() as i32;
    let (ink, _) = crate::grade_page::original_ink(ocr, &tile)?;
    let labels = assign(&ink.mask, &grid)?;
    let mut boxes: BTreeMap<usize, [i32; 4]> = BTreeMap::new();
    for (k, &id) in labels.iter().enumerate().filter(|(_, id)| **id > 0) {
        let (x, y) = ((k % w as usize) as i32, (k / w as usize) as i32);
        let b = boxes.entry(id).or_insert([x, y, x, y]);
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x);
        b[3] = b[3].max(y);
    }
    if boxes.is_empty() {
        return Ok(None);
    }
    let mut closeups = BTreeMap::new();
    for (id, [x0, y0, x1, y1]) in boxes {
        let (left, top, right, bottom) = (
            (x0 - 12).max(0),
            (y0 - 8).max(0),
            (x1 + 13).min(w),
            (y1 + 9).min(h),
        );
        let mut all = Vec::new();
        let mut pen = Vec::new();
        for y in top..bottom {
            for x in left..right {
                let strength = chroma(*tile.get_pixel(x as u32, y as u32), ink.colour);
                all.push(strength);
                if labels[(y * w + x) as usize] == id {
                    pen.push(strength);
                }
            }
        }
        let background = quantile(&mut all, 0.5);
        let scale = (quantile(&mut pen, 0.95) - background).max(1.);
        let only = RgbImage::from_fn((right - left) as u32, (bottom - top) as u32, |dx, dy| {
            let x = left as u32 + dx;
            let y = top as u32 + dy;
            let intensity = if labels[y as usize * w as usize + x as usize] == id {
                (255.
                    * (1.
                        - ((chroma(*tile.get_pixel(x, y), ink.colour) - background) / scale)
                            .clamp(0., 1.))) as u8
            } else {
                255
            };
            Rgb([intensity; 3])
        });
        let original = crop(
            &tile,
            [
                (left - (2. * grid.step) as i32).max(0),
                (top - 5).max(0),
                (right + grid.step as i32).min(w),
                (bottom + 5).min(h),
            ],
        );
        closeups.insert(grid.first + id as i32 - 1, [only, original]);
    }
    Ok(Some(Table {
        numbers: grid.first..grid.first + grid.lines.len() as i32,
        closeups,
        passage_bounds: [grid.title_bottom, grid.top],
    }))
}
