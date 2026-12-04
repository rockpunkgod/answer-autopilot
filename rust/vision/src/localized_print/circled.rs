use super::{Recheck, START};
use crate::{detector::Row, ink, photos::PhotoResult};
use image::{GenericImageView, GrayImage, Luma, RgbImage};
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};

type Rect = [i32; 4];
mod local_digits;
unsafe extern "C" {
    fn aa_question_oval(
        rgb: *const u8,
        width: i32,
        height: i32,
        x: f64,
        y: f64,
        glyph: f64,
        uncertainty: f64,
        line_height: f64,
        red: bool,
    ) -> i32;
}
static LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([1-9][0-9]{0,2})[.．、)]?\s*$").unwrap());
static OPTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([A-D])(?:[.．、)]|\s|$)").unwrap());

struct Anchor {
    n: u32,
    label: Rect,
    stem: bool,
}

fn anchor((b, s, score): &Row) -> Option<Anchor> {
    if *score < 0.8 {
        return None;
    }
    if let Some(c) = LABEL.captures(s) {
        return Some(Anchor {
            n: c[1].parse().ok()?,
            label: *b,
            stem: false,
        });
    }
    let c = START.captures(s)?;
    if c[2]
        .split_whitespace()
        .filter(|w| w.chars().any(|v| v.is_ascii_alphabetic()))
        .take(3)
        .count()
        < 3
    {
        return None;
    }
    // Full-row OCR includes the stem. Restrict the pixel test to its leading digits.
    let advance = ((b[2] - b[0]) / s.chars().count() as i32).max(1);
    let left = b[0] + advance / 2;
    Some(Anchor {
        n: c[1].parse().ok()?,
        label: [left, b[1], left + advance * (c[1].len() as i32 + 1), b[3]],
        stem: true,
    })
}

impl Recheck {
    pub fn circled_question_numbers(
        &self,
        red: bool,
        ocr: &mut crate::detector::PageOcr,
    ) -> PhotoResult<BTreeSet<u32>> {
        let mut found = self.circled_question_numbers_in(red)?;
        found.extend(local_digits::read(self, ocr, red)?);
        Ok(found)
    }
    /// Read circles of the requested colour around locally corroborated printed question numbers.
    pub fn circled_question_numbers_in(&self, red: bool) -> PhotoResult<BTreeSet<u32>> {
        let anchors: Vec<_> = self.rows.iter().filter_map(anchor).collect();
        let mut found = BTreeSet::new();
        for a in &anchors {
            let [x, y, _, bottom] = a.label;
            let h = bottom - y;
            if h < 6
                || !anchors.iter().any(|b| {
                    let delta = b.n as i32 - a.n as i32;
                    let dy = (b.label[1] - y) * delta;
                    b.stem
                        && delta.abs() == 1
                        && (b.label[0] - x).abs() <= h
                        && dy > h
                        && dy <= 20 * h
                })
            {
                continue;
            }
            // A detached number needs its own choice block. This rules out numeric
            // answers and table cells which happen to align with a question elsewhere.
            if !a.stem {
                let limit = anchors
                    .iter()
                    .filter(|b| b.stem && (b.label[0] - x).abs() <= h && b.label[1] > bottom)
                    .map(|b| b.label[1])
                    .min()
                    .unwrap_or(y + 20 * h);
                let options: BTreeSet<_> = self
                    .rows
                    .iter()
                    .filter(|(b, _, score)| {
                        *score >= 0.7
                            && b[1] >= bottom - h / 2
                            && b[1] < limit
                            && b[0] >= x - h / 3
                            && b[0] <= x + 4 * h
                    })
                    .filter_map(|(_, s, _)| OPTION.captures(s).map(|c| c[1].as_bytes()[0]))
                    .collect();
                if options.len() < 2 {
                    continue;
                }
            }
            if enclosed_digits(&self.image, a.label, red)? {
                found.insert(a.n);
            }
        }
        let positions: Vec<_> = self.rows.iter().flat_map(printed_positions).collect();
        for p in &positions {
            if found.contains(&p.number)
                || !red && (!p.leading || p.detached)
                || !positions.iter().any(|b| {
                    let delta = i64::from(b.number) - i64::from(p.number);
                    delta.abs() == 1
                        && (b.y - p.y) * delta as f64 > 0.
                        && (b.y - p.y).abs() < (32. * p.glyph).max(200.)
                        && (b.line_left - p.line_left).abs() < 5. * p.glyph
                })
            {
                continue;
            }
            // SAFETY: the native check borrows the contiguous RGB page for this call.
            match unsafe {
                aa_question_oval(
                    self.image.as_ptr(),
                    self.image.width() as i32,
                    self.image.height() as i32,
                    p.x,
                    p.y,
                    p.glyph,
                    p.uncertainty,
                    p.line_height,
                    red,
                )
            } {
                1 => {
                    found.insert(p.number);
                }
                0 => {}
                _ => return Err("question circle comparison failed".into()),
            }
        }
        Ok(found)
    }
}

struct PrintedPosition {
    number: u32,
    x: f64,
    y: f64,
    glyph: f64,
    leading: bool,
    detached: bool,
    uncertainty: f64,
    line_left: f64,
    line_height: f64,
}

fn printed_positions((b, text, score): &Row) -> Vec<PrintedPosition> {
    static NUMERAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
    if *score < 0.79 || b[2] <= b[0] || b[3] <= b[1] {
        return vec![];
    }
    let width = f64::from(b[2] - b[0]);
    let height = f64::from(b[3] - b[1]);
    let advance = width / text.chars().count().max(1) as f64;
    NUMERAL
        .find_iter(text)
        .filter_map(|m| {
            let prefix = &text[..m.start()];
            let number = m.as_str().parse::<u32>().ok()?;
            if number == 0 || m.len() > 2 || prefix.ends_with(|c: char| c.is_ascii_alphanumeric()) {
                return None;
            }
            let leading = prefix.trim().is_empty();
            if !leading && !text.chars().any(|c| c.is_ascii_lowercase()) {
                return None;
            }
            let detached = text.trim().chars().count() <= m.len() + 1;
            let glyph = if detached {
                height * 0.6
            } else {
                (height * 0.8).min((advance * 1.6).max(11.))
            };
            if glyph < 6. {
                return None;
            }
            let x = f64::from(b[0])
                + if detached {
                    width * 0.5
                } else {
                    advance * (prefix.chars().count() as f64 + m.len() as f64 * 0.5 + 0.5)
                };
            Some(PrintedPosition {
                number,
                x,
                y: f64::from(b[1] + b[3]) * 0.5,
                glyph,
                leading,
                detached,
                uncertainty: if leading {
                    0.
                } else {
                    (3. * glyph).min(width * 0.18)
                },
                line_left: f64::from(b[0]),
                line_height: height,
            })
        })
        .collect()
}

fn enclosed_digits(image: &RgbImage, [x, y, r, b]: Rect, red: bool) -> PhotoResult<bool> {
    let h = b - y;
    let w = r - x;
    if w <= 0 || w > 4 * h {
        return Ok(false);
    }
    let left = (x - 3 * h).max(0);
    let top = (y - 3 * h).max(0);
    let width = (r + 3 * h).min(image.width() as i32) - left;
    let height = (b + 3 * h).min(image.height() as i32) - top;
    if width <= 0 || height <= 0 {
        return Ok(false);
    }
    let tile =
        image::imageops::crop_imm(image, left as u32, top as u32, width as u32, height as u32);
    let mut hist = [[0i32; 256]; 3];
    for p in tile.pixels() {
        for (channel, &v) in p.2.0.iter().enumerate() {
            hist[channel][v as usize] += 1;
        }
    }
    let paper = hist.map(|bins| {
        let mut sum = 0;
        bins.iter()
            .position(|v| {
                sum += v;
                sum >= width * height * 3 / 4
            })
            .unwrap_or(255) as i32
    });
    let strokes = GrayImage::from_fn(width as u32, height as u32, |xx, yy| {
        let p = image.get_pixel(xx + left as u32, yy + top as u32);
        let dark = std::array::from_fn::<_, 3, _>(|i| {
            255 * (paper[i] - i32::from(p[i])) / paper[i].max(1)
        });
        // Normalize against nearby paper before separating dark ink and red pen.
        let stroke = if red {
            dark[1].min(dark[2]) - dark[0] > 28
        } else {
            dark.iter().all(|v| *v > 55) && dark[1] <= dark[0] * 3 / 2 + 12
        };
        Luma([if stroke { 255 } else { 0 }])
    });
    // A thin coloured pen can disappear for a few pixels where it crosses print.
    let gap = if red { (h / 20).clamp(1, 5) | 1 } else { 1 };
    let mut background = if gap > 1 {
        ink::morph(&strokes, gap, gap, true)?
    } else {
        strokes
    };
    image::imageops::invert(&mut background);
    let (labels, parts) = ink::components(&background)?;
    let cx = (x + r) / 2 - left;
    let cy = (y + b) / 2 - top;
    for (id, part) in parts.iter().enumerate().skip(1) {
        let [l, t, rr, bb] = part.bbox;
        let (pw, ph) = (rr - l, bb - t);
        if l == 0
            || t == 0
            || rr == width
            || bb == height
            || pw < w * 2 / 3
            || pw > 5 * h
            || ph < h
            || ph > 5 * h
            || cx < l + w / 6
            || cx >= rr - w / 6
            || cy < t + h / 4
            || cy >= bb - h / 4
        {
            continue;
        }
        let at = |xx: i32, yy: i32| labels[(yy * width + xx) as usize] == id as i32;
        let mut overlap = 0;
        let mut samples = 0;
        for yy in cy - h / 4..=cy + h / 4 {
            for xx in cx - w / 4..=cx + w / 4 {
                samples += 1;
                if xx >= l && xx < rr && yy >= t && yy < bb && at(xx, yy) {
                    overlap += 1;
                }
            }
        }
        if overlap * 3 < samples {
            continue;
        }
        // Ellipses taper at both ends. A closed table cell can also enclose
        // a number, but its horizontal spans extend across its top and bottom.
        let mut spans = [(0, 0); 3];
        for yy in t..bb {
            let mut line = (l..rr).filter(|xx| at(*xx, yy));
            if let Some(first) = line.next() {
                let fifth = 5 * (yy - t) / ph;
                let band = if fifth == 0 {
                    0
                } else if fifth == 4 {
                    2
                } else {
                    1
                };
                spans[band].0 += line.next_back().unwrap_or(first) - first + 1;
                spans[band].1 += 1;
            }
        }
        let avg = spans.map(|(sum, n)| sum as f64 / f64::from(n.max(1)));
        if avg[0].max(avg[2]) < 0.82 * avg[1] {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn marked_page(center: (i32, i32), color: [u8; 3], rectangular: bool) -> Recheck {
        let rows = [
            ([40, 35, 60, 50], "17"),
            ([56, 62, 110, 76], "A. North"),
            ([56, 82, 120, 96], "B. South"),
            ([40, 124, 250, 141], "18. Which direction did they take?"),
        ];
        let image = RgbImage::from_fn(260, 170, |x, y| {
            let u = (x as i32 - center.0) as f64 / 19.;
            let v = (y as i32 - center.1) as f64 / 15.;
            let dist = if rectangular {
                u.abs().max(v.abs())
            } else {
                u.hypot(v)
            };
            Rgb(if (0.88..=1.04).contains(&dist) {
                color
            } else {
                [242; 3]
            })
        });
        Recheck {
            image,
            rows: rows
                .into_iter()
                .map(|(b, s)| (b, s.to_owned(), 0.99))
                .collect(),
        }
    }

    #[test]
    fn number_requires_an_enclosing_dark_loop_and_numbered_choice_context() {
        let page = marked_page((50, 42), [32; 3], false);
        assert_eq!(
            page.circled_question_numbers_in(false).unwrap(),
            BTreeSet::from([17])
        );
        for (center, color, rectangular) in [
            ((65, 69), [32; 3], false),       // selected option
            ((96, 69), [32; 3], false),       // circled word
            ((50, 42), [200, 30, 30], false), // red correction
            ((50, 42), [32; 3], true),        // table cell
        ] {
            assert!(
                marked_page(center, color, rectangular)
                    .circled_question_numbers_in(false)
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            marked_page((50, 42), [175, 30, 30], false)
                .circled_question_numbers_in(true)
                .unwrap(),
            BTreeSet::from([17])
        );
        assert!(
            marked_page((65, 69), [175, 30, 30], false)
                .circled_question_numbers_in(true)
                .unwrap()
                .is_empty()
        );
        assert!(page.circled_question_numbers_in(true).unwrap().is_empty());
        let mut unanchored = page;
        unanchored.rows.pop();
        assert!(
            unanchored
                .circled_question_numbers_in(false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn open_pen_arc_at_an_ocr_choice_row_requires_a_numbered_neighbor() {
        let image = RgbImage::from_fn(400, 180, |x, y| {
            let dx = (f64::from(x) - 61.) / 19.;
            let dy = (f64::from(y) - 92.) / 16.;
            let angle = dy.atan2(dx);
            Rgb(
                if (0.91..1.06).contains(&dx.hypot(dy)) && !(0.7..1.1).contains(&angle) {
                    [36; 3]
                } else {
                    [234; 3]
                },
            )
        });
        let mut page = Recheck {
            image,
            rows: vec![
                ([37, 40, 169, 65], "71. A. attempt".into(), 0.99),
                ([40, 78, 175, 105], "72A. regarded".into(), 0.98),
            ],
        };
        assert_eq!(
            page.circled_question_numbers_in(false).unwrap(),
            BTreeSet::from([72])
        );
        assert!(page.circled_question_numbers_in(true).unwrap().is_empty());
        page.rows.remove(0);
        assert!(page.circled_question_numbers_in(false).unwrap().is_empty());
    }
}
