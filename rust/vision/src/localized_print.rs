//! Recover evidence whose geometry is lost when OCR serializes a page into text.
use crate::{
    detector::{PageOcr, Row},
    grade_inputs::crop,
    ink,
    photos::{self, PhotoResult},
};
use image::{Rgb, RgbImage};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::LazyLock,
};

mod circled;
mod margin;
mod table;

static START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d{1,3})[.．、)]\s*([A-Za-z].*)$").unwrap());
static END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\s|[?!.])([0-9]{1,3})\s*$").unwrap());

pub struct Recheck {
    image: RgbImage,
    rows: Vec<Row>,
}
impl Recheck {
    pub fn open(ocr: &mut PageOcr, path: &Path) -> PhotoResult<Self> {
        let image = photos::thumbnail(&photos::load(path)?, 2500);
        let (_, image) = ocr.upright(&image)?;
        let rows = ocr.rows(&image, true, false)?;
        Ok(Self { image, rows })
    }
    pub fn blank_rows(&self, wanted: &BTreeSet<u32>) -> BTreeMap<u32, String> {
        let mut found = BTreeMap::<u32, Vec<String>>::new();
        for (left, text, _) in &self.rows {
            let Some(c) = START.captures(text) else {
                continue;
            };
            let Ok(number) = c[1].parse() else { continue };
            if !wanted.contains(&number) || text.contains('_') || text.ends_with(['.', '?', '!']) {
                continue;
            }
            let h = left[3] - left[1];
            let mut candidates = self.rows.iter().filter(|(right, rest, _)| {
                let gap = right[0] - left[2];
                gap >= h / 2
                    && gap <= 5 * h
                    && (right[3] - left[3]).abs() <= h / 2
                    && !rest.contains('_')
                    && START.captures(rest).is_none()
                    && rest.starts_with(|c: char| c.is_ascii_alphabetic())
                    && self.underline(left, right)
            });
            if let Some((_, rest, _)) = candidates.next()
                && candidates.next().is_none()
            {
                found.entry(number).or_default().push(format!(
                    "{} ____ {}",
                    c[2].trim(),
                    rest.trim()
                ));
            }
        }
        found
            .into_iter()
            .filter_map(|(n, v)| match v.as_slice() {
                [row] => Some((n, row.clone())),
                _ => None,
            })
            .collect()
    }
    fn underline(&self, left: &[i32; 4], right: &[i32; 4]) -> bool {
        let x0 = left[2];
        let x1 = right[0];
        let width = x1 - x0;
        let height = (right[3] - right[1]).min(left[3] - left[1]);
        let from = (right[3] - height / 2).max(0);
        let until = (right[3] + height / 3).min(self.image.height() as i32);
        let mut best = 0;
        for y in from..until {
            for slope in -12..=12 {
                let mut run = 0;
                for x in x0..x1 {
                    let at = y + (x - x0) * slope * height / (24 * width);
                    let ink = |dy: i32| {
                        ink::grayscale(self.image.get_pixel(
                            x as u32,
                            (at + dy).clamp(0, self.image.height() as i32 - 1) as u32,
                        ))
                    };
                    if i16::from(ink(-height / 8).min(ink(height / 8))) - i16::from(ink(0)) >= 21 {
                        run += 1;
                        best = best.max(run);
                    } else {
                        run = 0;
                    }
                }
            }
        }
        best * 10 >= width * 5
    }
    pub fn cloze_options(
        &self,
        ocr: &mut PageOcr,
        wanted: &BTreeSet<u32>,
    ) -> PhotoResult<BTreeMap<u32, [String; 4]>> {
        table::options(ocr, &self.image, &self.rows, wanted)
    }
    pub fn gap_ink(
        &self,
        ocr: &mut PageOcr,
        wanted: &BTreeSet<u32>,
    ) -> PhotoResult<BTreeMap<u32, (char, char)>> {
        let mut found = BTreeMap::new();
        for (anchor, text, _) in &self.rows {
            let Some(c) = END.captures(text) else {
                continue;
            };
            let Ok(n) = c[1].parse::<u32>() else { continue };
            if !wanted.contains(&n) || c.get(0).unwrap().start() < 10 {
                continue;
            }
            let h = anchor[3] - anchor[1];
            let on_line =
                |b: &[i32; 4]| (b[3] - anchor[3]).abs() < h * 3 / 5 && b[1] < anchor[3] - h / 4;
            let letter = |s: &str| {
                s.trim()
                    .chars()
                    .next()
                    .filter(|c| "ABCDEFG".contains(*c) && s.trim().chars().count() == 1)
            };
            let students = self
                .rows
                .iter()
                .filter_map(|(b, s, _)| {
                    (on_line(b)
                        && b[0] >= anchor[2] - h / 5
                        && b[0] < anchor[2] + h
                        && b[2] - b[0] < h * 3 / 2)
                        .then(|| letter(s).map(|l| (b, l)))
                        .flatten()
                })
                .collect::<Vec<_>>();
            let [(black, original)] = students.as_slice() else {
                continue;
            };
            let next = self
                .rows
                .iter()
                .filter(|(b, s, _)| {
                    on_line(b) && b[0] > black[2] && s.split_whitespace().count() >= 2
                })
                .map(|(b, _, _)| b[0])
                .min();
            let Some(next) = next else { continue };
            if next > black[2] + h * 2 {
                continue;
            }
            let tile = crop(
                &self.image,
                [
                    (black[2] - h / 6).max(0),
                    (anchor[1] - h / 3).max(0),
                    (next + h / 7).min(self.image.width() as i32),
                    (anchor[3] + h / 5).min(self.image.height() as i32),
                ],
            );
            let colors = ink::detect(&tile)?;
            if colors.colour != "红" {
                continue;
            }
            let (labels, components) = ink::components(&colors.mask)?;
            let plausible: Vec<_> = components
                .into_iter()
                .enumerate()
                .skip(1)
                .filter(|(_, c)| c.area >= usize::try_from(h * h / 45).unwrap_or(0))
                .map(|(id, c)| (id, c.bbox))
                .filter(|(_, b)| {
                    b[3] - b[1] >= h / 4
                        && b[3] - b[1] <= h
                        && b[2] - b[0] < h
                        && b[2] - b[0] > (b[3] - b[1]) / 8
                })
                .collect();
            let [(id, b)] = plausible.as_slice() else {
                continue;
            };
            let component = crop(
                &RgbImage::from_fn(tile.width(), tile.height(), |x, y| {
                    let pen = labels[(y * tile.width() + x) as usize] as usize == *id;
                    Rgb([if pen { 0 } else { 255 }; 3])
                }),
                *b,
            );
            let Some(red) = read_letter(ocr, &component)? else {
                continue;
            };
            if red != *original {
                found
                    .entry(n)
                    .and_modify(|v| *v = None)
                    .or_insert(Some((*original, red)));
            }
        }
        Ok(found
            .into_iter()
            .filter_map(|(k, v)| v.map(|pair| (k, pair)))
            .collect())
    }
}

fn read_letter(ocr: &mut PageOcr, image: &RgbImage) -> PhotoResult<Option<char>> {
    let width = image.width();
    let height = image.height();
    let mut votes = Vec::new();
    for padding in [3, 7] {
        let padded = RgbImage::from_fn(width + padding * 2, height + padding * 2, |x, y| {
            if x >= padding && x < padding + width && y >= padding && y < padding + height {
                *image.get_pixel(x - padding, y - padding)
            } else {
                Rgb([255; 3])
            }
        });
        if let Some(text) = ocr.isolated_text(padded)? {
            let text = text.trim();
            if text.len() == 1 && "ABCDEFG".contains(text) {
                votes.push(text.chars().next().unwrap());
            }
        }
    }
    Ok(match votes.as_slice() {
        [a, b] if a == b => Some(*a),
        [] | ['F'] if shape_f(image) => Some('F'),
        _ => None,
    })
}

fn shape_f(image: &RgbImage) -> bool {
    let (w, h) = image.dimensions();
    if h < 16 || w < 8 || w * 3 > h * 2 || w * 5 < h {
        return false;
    }
    let band = |n: u32| {
        let mut right = 0;
        let mut spine = 0;
        for y in n * h / 8..(n + 1) * h / 8 {
            let mut stem = false;
            for x in 0..w {
                if image.get_pixel(x, y)[0] < 128 {
                    right = right.max(x);
                    stem |= x * 2 < w;
                }
            }
            spine += u32::from(stem);
        }
        (right, spine)
    };
    let widths = (0..8).map(band).collect::<Vec<_>>();
    widths.iter().all(|(_, spine)| *spine >= h / 16)
        && widths[0].0.max(widths[1].0) * 4 >= w * 3
        && widths[2].0.max(widths[3].0) * 4 >= w * 3
        && widths[4..].iter().all(|(right, _)| right * 2 < w)
}
