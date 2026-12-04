use super::{PrintedPosition, Recheck, printed_positions};
use crate::{detector::PageOcr, ink, photos::PhotoResult};
use image::{GrayImage, Luma, Rgb, RgbImage, imageops};
use std::collections::{BTreeMap, BTreeSet};

unsafe extern "C" {
    fn aa_question_enclosures(
        rgb: *const u8,
        width: i32,
        height: i32,
        red: bool,
        output: *mut i32,
        capacity: i32,
    ) -> i32;
}

fn enclosures(image: &RgbImage, red: bool) -> PhotoResult<Vec<[i32; 4]>> {
    let mut boxes = vec![[0; 4]; 64];
    loop {
        // SAFETY: the native function reads one contiguous RGB page and writes at most capacity boxes.
        let count = unsafe {
            aa_question_enclosures(
                image.as_ptr(),
                image.width() as i32,
                image.height() as i32,
                red,
                boxes.as_mut_ptr().cast(),
                boxes.len().try_into()?,
            )
        };
        if count < 0 {
            return Err("red circle extraction failed".into());
        }
        if count as usize <= boxes.len() {
            boxes.truncate(count as usize);
            return Ok(boxes);
        }
        boxes.resize(count as usize, [0; 4]);
    }
}

// A cropped digit is also common inside a red handwritten letter. Require numbering in the
// same exercise and the correct vertical progression independently of the local recognition.
fn numbered_here(positions: &[PrintedPosition], n: u32, [x, y, w, h]: [i32; 4]) -> bool {
    let cx = f64::from(x) + f64::from(w) / 2.;
    let cy = f64::from(y) + f64::from(h) / 2.;
    positions.iter().any(|p| {
        let d = i64::from(n) - i64::from(p.number);
        let height = f64::from(h);
        if height < 0.55 * p.glyph || height > 5. * p.glyph {
            return false;
        }
        if d == 0 {
            return (p.y - cy).abs() < height && (p.x - cx).abs() < f64::from(w) * 0.7;
        }
        let aligned = p.leading && (p.x - cx).abs() < 3. * height;
        let in_passage = !p.leading && (p.x - cx).abs() < 24. * p.glyph;
        d.abs() <= if aligned { 3 } else { 1 }
            && (aligned || in_passage)
            && (cy - p.y) * d as f64 > 0.
            && (cy - p.y).abs() < 25. * p.glyph * d.abs() as f64
    })
}

fn views(roi: &RgbImage) -> PhotoResult<Vec<RgbImage>> {
    let (w, h) = roi.dimensions();
    let mut levels: Vec<_> = roi.pixels().map(|c| c[0]).collect();
    levels.sort_unstable();
    let paper = levels[(levels.len() - 1) * 4 / 5].max(1);
    let mut crops = vec![];
    // Red-channel contrast suppresses the pen. Preserve the entire interior for adjacent digits.
    let whole = RgbImage::from_fn(w + 6, h + 6, |x, y| {
        if x < 3 || y < 3 || x >= w + 3 || y >= h + 3 {
            return Rgb([255; 3]);
        }
        let p = roi.get_pixel(x - 3, y - 3);
        let level = if i16::from(p[0]) - i16::from(p[1].max(p[2])) > 8 {
            255
        } else {
            ((f64::from(p[0]) * 255. / f64::from(paper) - 95.) * 1.8).clamp(0., 255.) as u8
        };
        Rgb([level; 3])
    });
    crops.push(whole);
    for percentile in [4, 7, 10, 14] {
        let cut = levels[(levels.len() - 1) * percentile / 100];
        if u16::from(cut) * 6 > u16::from(paper) * 5 {
            continue;
        }
        let mask = GrayImage::from_fn(w, h, |x, y| {
            Luma([if roi.get_pixel(x, y)[0] <= cut {
                255
            } else {
                0
            }])
        });
        let (_, components) = ink::components(&mask)?;
        let mut digits: Vec<_> = components
            .into_iter()
            .skip(1)
            .map(|c| (c.bbox, c.area))
            .filter(|(b, area)| {
                let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
                bw >= 3
                    && bh * 5 > h as i32
                    && bh * 5 < 4 * h as i32
                    && bw * 5 < 4 * w as i32
                    && bw * 5 < 8 * bh
                    && (*area as i32) * 5 > bw * bh
            })
            .map(|(b, _)| b)
            .collect();
        digits.sort_by_key(|b| b[0]);
        for i in 0..digits.len() {
            let mut b = digits[i];
            let height = b[3] - b[1];
            let same_line = |other: [i32; 4]| {
                (b[3] - other[3]).abs() <= height / 3
                    && (height - (other[3] - other[1])).abs() <= height / 3
            };
            if i > 0 && same_line(digits[i - 1]) && b[0] - digits[i - 1][2] < height / 2 {
                continue;
            }
            if let Some(&second) = digits.get(i + 1)
                && same_line(second)
                && second[0] - b[2] < height / 2
            {
                b = [b[0], b[1].min(second[1]), second[2], b[3].max(second[3])];
            }
            let (cw, ch) = ((b[2] - b[0]) as u32, (b[3] - b[1]) as u32);
            let crop = RgbImage::from_fn(cw + 6, ch + 6, |xx, yy| {
                if xx < 3 || yy < 3 || xx >= cw + 3 || yy >= ch + 3 {
                    return Rgb([255; 3]);
                }
                let red = roi.get_pixel(b[0] as u32 + xx - 3, b[1] as u32 + yy - 3)[0];
                Rgb([((i32::from(red) - i32::from(cut)) * 5 + 45).clamp(0, 255) as u8; 3])
            });
            // Several percentiles may have exactly the same value; counting those identical
            // views as independent readings could turn a single mistaken digit into a majority.
            if !crops.contains(&crop) {
                crops.push(crop);
            }
        }
    }
    Ok(crops)
}

fn interior_views(roi: &RgbImage) -> Vec<RgbImage> {
    let (w, h) = roi.dimensions();
    let mut result = vec![];
    // Handwritten loops need not center the baseline. Read both the center and lower
    // half at two widths, keeping only genuinely different pixel rectangles.
    let mut distinct = BTreeSet::new();
    for (fw, fh, fy) in [
        (2. / 3., 0.45, 0.5),
        (2. / 3., 0.45, 0.55),
        (0.75, 0.45, 0.5),
        (0.75, 0.45, 0.55),
        (0.75, 0.4, 0.55),
        (2. / 3., 0.5, 0.55),
    ] {
        let (cw, ch) = (
            (w as f64 * fw).round() as u32,
            (h as f64 * fh).round() as u32,
        );
        if cw < 5 || ch < 4 {
            continue;
        }
        let left = (w - cw) / 2;
        let top = ((h as f64 * fy).round() as u32)
            .saturating_sub(ch / 2)
            .min(h - ch);
        if !distinct.insert((left, top, cw, ch)) {
            continue;
        }
        let crop = imageops::crop_imm(roi, left, top, cw, ch).to_image();
        let (mut min, mut max) = (255, 0);
        for p in crop.pixels() {
            let g = ink::grayscale(p);
            min = min.min(g);
            max = max.max(g);
        }
        if max - min < 25 {
            continue;
        }
        result.push(RgbImage::from_fn(cw + 2, ch + 2, |x, y| {
            if x == 0 || y == 0 || x > cw || y > ch {
                return Rgb([255; 3]);
            }
            let g = ink::grayscale(crop.get_pixel(x - 1, y - 1));
            Rgb([(255 * u32::from(g - min) / u32::from(max - min)) as u8; 3])
        }));
    }
    result
}

pub(super) fn read(page: &Recheck, ocr: &mut PageOcr, red: bool) -> PhotoResult<BTreeSet<u32>> {
    let positions: Vec<_> = page.rows.iter().flat_map(printed_positions).collect();
    let mut found = BTreeSet::new();
    for bbox in enclosures(&page.image, red)? {
        let [x, y, w, h] = bbox;
        if !positions.iter().any(|p| {
            let dy = (p.y - f64::from(y + h / 2)).abs();
            let dx = (p.x - f64::from(x + w / 2)).abs();
            if red {
                dy < 75. * p.glyph && dx < 24. * p.glyph
            } else {
                p.leading
                    && !p.detached
                    && dy < 22. * p.glyph
                    && dx < 2. * p.glyph
                    && f64::from(h) > 0.8 * p.glyph
                    && f64::from(h) < 3. * p.glyph
            }
        }) {
            continue;
        }
        let roi =
            imageops::crop_imm(&page.image, x as u32, y as u32, w as u32, h as u32).to_image();
        let mut candidates = BTreeMap::<u32, (usize, f64)>::new();
        let mut readings = if red {
            views(&roi)?
        } else {
            interior_views(&roi)
        };
        for (index, (text, confidence)) in ocr
            .isolated_readings(&mut readings)?
            .into_iter()
            .enumerate()
        {
            let token = text
                .trim()
                .trim_matches(|c: char| matches!(c, '.' | '．' | '_' | '(' | ')' | '（' | '）'));
            if confidence < 0.75
                || token.is_empty()
                || token.len() > 2
                || !token.bytes().all(|c| c.is_ascii_digit())
            {
                continue;
            }
            let number = token.parse::<u32>()?;
            if number == 0 || !numbered_here(&positions, number, bbox) {
                continue;
            }
            if !red
                && !positions.iter().any(|p| {
                    p.leading
                        && !p.detached
                        && (i64::from(number) - i64::from(p.number)).abs() == 1
                        && (p.x - f64::from(x + w / 2)).abs() < 2. * p.glyph
                        && (f64::from(y + h / 2) - p.y)
                            * (i64::from(number) - i64::from(p.number)) as f64
                            > 0.
                })
            {
                continue;
            }
            let vote = candidates.entry(number).or_default();
            vote.0 += if red && index == 0 && confidence >= 0.94 {
                2
            } else {
                1
            };
            vote.1 = vote.1.max(confidence);
        }
        let mut good = candidates
            .into_iter()
            .filter(|(_, (votes, score))| *votes >= 2 && *score >= if red { 0.85 } else { 0.94 });
        if let Some((number, _)) = good.next()
            && good.next().is_none()
        {
            found.insert(number);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printed_digit_reread_accepts_a_red_oval_but_not_a_red_box() {
        for rectangle in [false, true] {
            let image = RgbImage::from_fn(360, 300, |x, y| {
                let u = (f64::from(x) - 100.) / 16.;
                let v = (f64::from(y) - 115.) / 11.;
                let radius = if rectangle {
                    u.abs().max(v.abs())
                } else {
                    u.hypot(v)
                };
                Rgb(if (0.87..=1.05).contains(&radius) {
                    [178, 31, 37]
                } else {
                    [242; 3]
                })
            });
            assert_eq!(!enclosures(&image, true).unwrap().is_empty(), !rectangle);
        }
    }

    #[test]
    fn fs_vision_008_red_digit_views_do_not_repeat_identical_threshold_crops() {
        // 4th, 7th and 10th percentile all fall on the same dark level of this synthetic
        // cropped stroke. There is just one component view, in addition to the whole ROI.
        let roi = RgbImage::from_fn(48, 32, |x, y| {
            Rgb(if (19..29).contains(&x) && (6..26).contains(&y) {
                [25; 3]
            } else {
                [240; 3]
            })
        });
        assert_eq!(views(&roi).unwrap().len(), 2);
    }
}
