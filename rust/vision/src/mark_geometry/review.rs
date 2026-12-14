//! Locate objective questions that need a second look. Return printed numbers
//! only. No pen stroke or OCR guess is a grade, a reference or an answer.
use super::*;
use crate::{bottom, ink, paper, reading_ink};
use image::{Luma, Rgb};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Review {
    pub kind: &'static str,
    pub numbers: BTreeSet<u32>,
}

pub fn inspect(ocr: &mut PageOcr, bytes: &[u8]) -> PhotoResult<Option<Review>> {
    static CACHE: LazyLock<paper::ReadCache<Review>> = LazyLock::new(paper::ReadCache::default);
    CACHE.read(bytes, |raw| paper::with_original_rows(ocr, raw, scan))
}

fn scan(
    ocr: &mut PageOcr,
    text: &str,
    rows: &[Row],
    decode: &mut dyn FnMut() -> PhotoResult<RgbImage>,
) -> PhotoResult<Option<Review>> {
    let mut kinds = ["阅读理解", "语法填空", "七选五"]
        .into_iter()
        .filter(|s| text.contains(*s));
    let Some(kind) = kinds.next() else {
        return Ok(None);
    };
    if kinds.next().is_some() || text.matches(kind).count() != 1 {
        return Ok(None);
    }
    let Some((heading, _, _)) = rows.iter().find(|(_, s, _)| s.contains(kind)) else {
        return Ok(None);
    };
    let top = center(*heading).1;
    let section: Vec<_> = rows
        .iter()
        .filter(|(b, _, _)| center(*b).1 > top)
        .cloned()
        .collect();
    let rows = section.as_slice();
    let stems = reading_ink::numbered_stems(rows);
    let blanks = grammar_blanks(rows);
    let bank = option_bank(rows);
    let complete = match kind {
        "阅读理解" => {
            stems.len() >= 2
                && rows
                    .iter()
                    .filter(|(_, t, _)| OPTION.is_match(t.trim()))
                    .count()
                    >= 6
        }
        "语法填空" => !blanks.is_empty(),
        _ => bank.is_some(),
    };
    if !complete {
        return Ok(None);
    }
    let mut review = Review {
        kind,
        ..Review::default()
    };
    let page = decode()?;
    let image = &page;
    let marks = ink::detect(image)?;
    if marks.colour == "红" {
        // Include loops that touch the border only after dilation. Never
        // insert them into the numbered list used by grading.
        let mask = &marks.mask;
        let (_, components) = ink::components(&ink::morph(mask, 15, 9, false)?)?;
        let regions: Vec<_> = components
            .iter()
            .skip(1)
            .filter(|c| c.area >= 120)
            .filter_map(|c| pixels::extent(mask, c.bbox))
            .filter(|[x, y, r, b]| *y > top && (r - x).max(b - y) >= 16)
            .collect();
        review.numbers = match kind {
            "阅读理解" => reading(image, mask, rows, &stems, &regions)?,
            "语法填空" => grammar(mask, &regions, &blanks, |tiles| {
                ocr.isolated_readings(tiles)
            })?,
            _ => gap(image, mask, rows, &regions, bank.unwrap(), |tiles| {
                ocr.isolated_readings(tiles)
            })?,
        };
    }
    Ok(Some(review))
}

fn center([x, y, r, b]: BoxRect) -> (i32, i32) {
    ((x + r) / 2, (y + b) / 2)
}

// A two-column A/B, C/D grid lets the ink obscure one label. Pair the
// loop with a separate strike through dark handwriting next to this stem.
fn reading(
    image: &RgbImage,
    mask: &GrayImage,
    rows: &[Row],
    stems: &[(i32, BoxRect, bool)],
    regions: &[BoxRect],
) -> PhotoResult<BTreeSet<u32>> {
    let width = image.width() as i32;
    let mut out = BTreeSet::new();
    for &(n, stem, _) in stems {
        let [x, y, r, b] = stem;
        let h = b - y;
        if n <= 0
            || x > width / 5
            || h < 12
            || stems.iter().any(|&(other, loc, _)| {
                loc != stem && (other == n || (center(loc).1 - center(stem).1).abs() < h)
            })
        {
            continue;
        }
        let below = stems
            .iter()
            .filter(|(_, v, _)| v[1] > y)
            .map(|(_, v, _)| center(*v).1)
            .min()
            .unwrap_or(b + 3 * h);
        let mut strike = false;
        for &rect @ [l, t, end, d] in regions {
            let (cx, cy) = center(rect);
            if cx <= r
                || cx > r + 3 * h
                || cy < y
                || cy > b + h / 2
                || cy >= below
                || (end - l).min(d - t) < h / 3
                || (end - l).max(d - t) > 2 * h
            {
                continue;
            }
            let tile = pixels::tile(mask, rect);
            if bottom::diagonal(&tile) && bottom::strike_hits_dark(image, &tile, rect)? {
                strike = true;
                break;
            }
        }
        if !strike {
            continue;
        }
        let choices: Vec<_> = rows
            .iter()
            .filter(|(v, t, score)| {
                let cy = center(*v).1;
                *score >= 0.55
                    && cy > b
                    && cy < below
                    && cy <= b + 3 * h
                    && t.chars().filter(char::is_ascii_alphabetic).count() >= 3
            })
            .collect();
        if choices.len() != 4 {
            continue;
        }
        let mut grid = choices;
        grid.sort_by_key(|(v, _, _)| v[0]);
        for pair in grid.chunks_mut(2) {
            pair.sort_by_key(|(v, _, _)| center(*v).1);
        }
        let [a, c, p, d] = [grid[0].0, grid[1].0, grid[2].0, grid[3].0];
        if a[0] > x + h
            || c[0] > x + h
            || p[0] - a[0] < 3 * h
            || (p[0] - d[0]).abs() > h
            || (center(a).1 - center(p).1).abs() > h / 2
            || (center(c).1 - center(d).1).abs() > h / 2
            || center(c).1 - center(a).1 < h / 2
            || center(d).1 - center(p).1 < h / 2
        {
            continue;
        }
        let mut labels = 0;
        let mut loops = 0;
        for ((loc, t, _), label) in grid.into_iter().zip(['A', 'C', 'B', 'D']) {
            let known = OPTION.is_match(t.trim());
            if known && !t.trim().starts_with(label) {
                labels = 0;
                break;
            }
            labels += usize::from(known);
            let y0 = center(*loc).1;
            let circled = regions.iter().any(|&e @ [left, top, right, end]| {
                let (cx, cy) = center(e);
                if (cy - y0).abs() > h / 2
                    || cy >= below
                    || cx < loc[0] - h / 2
                    || cx > loc[0] + h
                    || (right - left).max(end - top) > 2 * h
                    || pixels::ring(mask, e).is_none()
                {
                    return false;
                }
                let inset = (right - left).min(end - top) / 4;
                (top + inset..end - inset)
                    .flat_map(|yy| {
                        (left + inset..right - inset).map(move |xx| (xx as u32, yy as u32))
                    })
                    .filter(|&(xx, yy)| {
                        mask.get_pixel(xx, yy)[0] == 0
                            && ink::grayscale(image.get_pixel(xx, yy)) < 115
                    })
                    .take(8)
                    .count()
                    == 8
            });
            if !known && !circled {
                labels = 0;
                break;
            }
            loops += usize::from(circled);
        }
        if labels >= 3 && loops == 1 {
            out.insert(n as u32);
        }
    }
    Ok(out)
}

// Keep only isolated printed numbers in a run. Dates and repeated labels
// do not identify a blank. Use the relative position in its own OCR line.
fn grammar_blanks(rows: &[Row]) -> BTreeMap<u32, (i32, i32, i32)> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
    let mut printed = BTreeMap::<u32, Vec<_>>::new();
    for &([x, y, r, b], ref text, conf) in rows {
        if conf < 0.55 || text.chars().filter(char::is_ascii_alphabetic).count() < 4 || b - y < 12 {
            continue;
        }
        for m in NUMBER.find_iter(text) {
            let Ok(n @ 1..=99) = m.as_str().parse::<u32>() else {
                continue;
            };
            let left = text[..m.start()].chars().count() as i32;
            let col = x + (r - x) * left / text.chars().count() as i32;
            printed
                .entry(n)
                .or_default()
                .push((col, (y + b) / 2, b - y));
        }
    }
    // Only the uniquely longest ordered run can anchor this section.
    // Numbers in the prose (distances, dates) are often consecutive too.
    let mut best = BTreeMap::new();
    let mut tied = false;
    for &first in printed.keys() {
        let mut run = BTreeMap::new();
        let mut last: Option<(i32, i32)> = None;
        for n in first..=99 {
            let Some(&[(x, y, h)]) = printed.get(&n).map(Vec::as_slice) else {
                break;
            };
            if last.is_some_and(|(px, py)| y + h / 3 < py || (y - py).abs() < h / 3 && x <= px) {
                break;
            }
            last = Some((x, y));
            run.insert(n, (x, y, h));
        }
        if run.len() > best.len() {
            best = run;
            tied = false
        } else if run.len() == best.len() {
            tied = true
        }
    }
    if tied || best.len() < 3 {
        best.clear();
    }
    best
}

pub(super) fn isolated(mask: &GrayImage, e: BoxRect, pads: [u32; 2]) -> [RgbImage; 2] {
    let tile = pixels::tile(mask, e);
    pads.map(|pad| {
        let mut im = RgbImage::from_pixel(
            tile.width() + 2 * pad,
            tile.height() + 2 * pad,
            Rgb([255; 3]),
        );
        for (x, y, p) in tile.enumerate_pixels() {
            if p[0] != 0 {
                im.put_pixel(x + pad, y + pad, Rgb([0; 3]))
            }
        }
        im
    })
}

fn grammar(
    mask: &GrayImage,
    regions: &[BoxRect],
    blanks: &BTreeMap<u32, (i32, i32, i32)>,
    mut read: impl FnMut(&mut [RgbImage]) -> PhotoResult<Vec<(String, f64)>>,
) -> PhotoResult<BTreeSet<u32>> {
    let mut out = BTreeSet::new();
    for &e @ [x, y, r, b] in regions {
        let (w, h) = (r - x, b - y);
        if h < 16 || w < h || w > 8 * h || matches!(shape(mask, e), Shape::Tick(..) | Shape::Stroke)
        {
            continue;
        }
        let (cx, cy) = center(e);
        let mut possible = blanks.iter().filter(|(_, pos)| {
            let (left, mid, line) = **pos;
            cx >= left + line / 2
                && x <= left + 4 * line
                && (mid - cy).abs() * 5 <= line * 3
                && h >= line / 3
                && h <= line * 3 / 2
        });
        let Some((&n, _)) = possible.next() else {
            continue;
        };
        if possible.next().is_some() || out.contains(&n) {
            continue;
        }
        let readings = read(&mut isolated(mask, e, [10, 16]))?;
        if readings.len() == 2
            && readings.iter().all(|(s, conf)| {
                *conf >= 0.60
                    && s.chars().filter(char::is_ascii_alphabetic).count() >= 2
                    && s.chars().filter(|c| !c.is_ascii_alphabetic()).count() <= 1
            })
        {
            out.insert(n);
        }
    }
    Ok(out)
}

// An ordered A–G bank below the passage. The first two labels can lose
// their period at the edge of a crop.
fn option_bank(rows: &[Row]) -> Option<i32> {
    let mut labels = Vec::new();
    for (b, text, conf) in rows {
        let text = text.trim();
        let Some(c @ 'A'..='G') = text.chars().next() else {
            continue;
        };
        if *conf < 0.55 || text.chars().filter(char::is_ascii_alphabetic).count() < 6 {
            continue;
        }
        if c <= 'B' || text[1..].starts_with(['.', '．', '、']) {
            labels.push((c, *b))
        }
    }
    labels.sort_by_key(|(_, b)| center(*b).1);
    let mut runs = labels.windows(7).filter(|run| {
        run.iter().map(|(c, _)| *c).eq('A'..='G')
            && run.windows(2).all(|pair| {
                let (a, b) = (pair[0].1, pair[1].1);
                let h = (a[3] - a[1]).max(b[3] - b[1]);
                (a[0] - b[0]).abs() < h && (h / 2..=2 * h).contains(&(center(b).1 - center(a).1))
            })
    });
    let top = runs.next()?[0].1[1];
    (runs.next().is_none()
        && rows
            .iter()
            .filter(|(b, s, _)| b[3] < top && s.len() > 25)
            .count()
            >= 3)
        .then_some(top)
}

fn blue_loop(image: &RgbImage, number: BoxRect, letter: BoxRect) -> PhotoResult<bool> {
    let (cx, cy) = center(letter);
    let radius = (4 * (letter[3] - letter[1])).clamp(64, 480);
    let (left, top) = ((cx - radius).max(0), (cy - radius).max(0));
    let w = (cx + radius).min(image.width() as i32) - left;
    let h = (cy + radius).min(image.height() as i32) - top;
    let blue = GrayImage::from_fn(w as u32, h as u32, |x, y| {
        let [r, g, b] = image
            .get_pixel(x + left as u32, y + top as u32)
            .0
            .map(i32::from);
        Luma([u8::from(b - r > 50 && g - r > 18 && b > g)])
    });
    let (_, cs) = ink::components(&ink::morph(&blue, 5, 5, false)?)?;
    Ok(cs.iter().skip(1).filter(|c| c.area >= 120).any(|c| {
        let [x, y, r, b] = c.bbox;
        let contains = |rect: BoxRect| {
            let (a, d) = center(rect);
            (2 * (a - left) - x - r).abs() * 3 <= 2 * (r - x)
                && (2 * (d - top) - y - b).abs() * 3 <= 2 * (b - y)
        };
        contains(number) && contains(letter) && pixels::ring(&blue, c.bbox).is_some()
    }))
}

fn numbered_run(rows: &[Row], bank: i32, n: u32) -> bool {
    let anchors: BTreeSet<_> = rows
        .iter()
        .filter(|(b, _, score)| b[3] < bank && *score >= 0.55)
        .filter_map(|(_, s, _)| s.trim().parse::<u32>().ok())
        .collect();
    (n.saturating_sub(4)..=n).any(|first| (first..first + 5).all(|k| anchors.contains(&k)))
}

fn gap(
    image: &RgbImage,
    mask: &GrayImage,
    rows: &[Row],
    regions: &[BoxRect],
    bank: i32,
    mut read: impl FnMut(&mut [RgbImage]) -> PhotoResult<Vec<(String, f64)>>,
) -> PhotoResult<BTreeSet<u32>> {
    let mut out = BTreeSet::new();
    for &e @ [x, y, r, b] in regions {
        let h = b - y;
        if b >= bank
            || h < 20
            || r - x > h
            || matches!(shape(mask, e), Shape::Tick(..) | Shape::Stroke)
        {
            continue;
        }
        let mut near = rows.iter().filter_map(|(v, t, conf)| {
            let n = t.trim().parse::<u32>().ok()?;
            let (a, d) = center(*v);
            (*conf >= 0.55
                && (1..=99).contains(&n)
                && (x - h..x).contains(&a)
                && (y..b).contains(&d)
                && (h / 4..=h).contains(&(v[3] - v[1])))
            .then_some((n, *v))
        });
        let Some((n, number)) = near.next() else {
            continue;
        };
        // Require passage lines spanning the printed number both above
        // and below. A number in the adjacent column is not this blank.
        let has_line = |above: bool| {
            let (a, d) = center(number);
            rows.iter().any(|(v, t, _)| {
                let y = center(*v).1;
                v[0] < a
                    && a < v[2]
                    && t.len() > 25
                    && v[3] < bank
                    && (y < d) == above
                    && y != d
                    && (y - d).abs() < 5 * h
            })
        };
        if !has_line(true)
            || !has_line(false)
            || n > 5 && !numbered_run(rows, bank, n)
            || near.next().is_some()
            || !blue_loop(image, number, e)?
        {
            continue;
        }
        let reads = read(&mut isolated(mask, e, [4, 12]))?;
        if let [(a, p), (b, q)] = reads.as_slice()
            && a == b
            && a.len() == 1
            && matches!(a.as_bytes()[0], b'A'..=b'G')
            && p.min(*q) >= 0.85
        {
            out.insert(n);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
