//! The printed lines around one question, with the colour of every stroke exaggerated. A student
//! who checks their answers often does it with another pen: black B crossed out, blue C beside
//! it. On a whole page the model told the two pens apart in two readings out of eight, on these
//! lines in thirty-one out of thirty-two (AA-207).
use crate::{
    detector::{PageOcr, Row},
    ink::{linear, paper_estimate},
    photos::{self, PhotoResult},
};
use image::{Rgb, RgbImage, imageops};
use regex::Regex;
use std::{path::Path, sync::LazyLock};

/// A question number at the start of its line, also where the letter written before it was read
/// along with it, as in `B27. What is the text?`
static STEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[^0-9A-Za-z]{0,3}[A-Ga-g]{0,2}[^0-9A-Za-z]{0,3}(\d{1,3})\s*[.．、:：,，]").unwrap()
});

/// Where the handwriting for `number` can be: before its first line, behind it or under it.
/// None where the number does not begin exactly one line.
fn zone(rows: &[Row], number: u32, (width, height): (u32, u32)) -> Option<[u32; 4]> {
    let mut lines = rows.iter().filter(|(_, text, _)| {
        STEM.captures(text).is_some_and(|c| c[1].parse() == Ok(number))
    });
    let ([left, top, right, bottom], ..) = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let line = f64::from((bottom - top).max(1));
    let at = |v: i32, lines: f64, limit: u32| {
        (f64::from(v) + lines * line).clamp(0., f64::from(limit)) as u32
    };
    let zone = [
        at(*left, -6., width),
        at(*top, -2.2, height),
        at(*right, 9., width).max(at(*left, 34., width)),
        at(*bottom, 4.5, height),
    ];
    (zone[2] > zone[0] + 40 && zone[3] > zone[1] + 20).then_some(zone)
}

/// Blurs `values`, weighted by `weight`, over about two pixels: a camera keeps colour in blocks.
fn smooth(values: &[f32], weight: &[f32], width: usize, height: usize) -> Vec<f32> {
    const KERNEL: [f32; 7] = [1.0, 0.902, 0.662, 0.395, 0.191, 0.075, 0.024];
    let pass = |source: &[f32], step: usize, length: usize, starts: usize, gap: usize| {
        let mut out = vec![0f32; source.len()];
        for s in 0..starts {
            for i in 0..length {
                let mut sum = 0.;
                for (d, k) in KERNEL.iter().enumerate() {
                    if i >= d {
                        sum += k * source[s * gap + (i - d) * step];
                    }
                    if d > 0 && i + d < length {
                        sum += k * source[s * gap + (i + d) * step];
                    }
                }
                out[s * gap + i * step] = sum;
            }
        }
        out
    };
    let blur = |source: Vec<f32>| {
        let across = pass(&source, 1, width, height, width);
        pass(&across, width, height, width, 1)
    };
    let total = blur(weight.to_vec());
    let sum = blur(values.iter().zip(weight).map(|(v, w)| v * w).collect());
    sum.iter().zip(total).map(|(s, t)| s / t.max(1e-6)).collect()
}

/// Every stroke against the paper beside it: black and pencil turn grey, a coloured pen gets a
/// colour nobody can mistake. What tints the whole photo, lamp light or a yellow page, is gone.
pub fn exaggerate(image: &RgbImage) -> PhotoResult<RgbImage> {
    const FLOOR: f32 = 0.05;
    const GAIN: f32 = 6.0;
    let (width, height) = (image.width() as usize, image.height() as usize);
    let (_, paper) = paper_estimate(image)?;
    let linear = linear();
    let kept: Vec<[f32; 3]> = image
        .pixels()
        .zip(paper.pixels())
        .map(|(p, bg)| {
            std::array::from_fn(|i| {
                (linear[usize::from(p[i])] / linear[usize::from(bg[i])].max(1e-4)).min(1.1)
            })
        })
        .collect();
    let dark: Vec<f32> = kept.iter().map(|k| (1. - k.iter().sum::<f32>() / 3.).clamp(0., 1.)).collect();
    let grey: Vec<f32> = kept.iter().map(|k| k.iter().map(|v| (v + FLOOR).ln()).sum::<f32>() / 3.).collect();
    let weight: Vec<f32> = dark.iter().map(|d| d + 1e-3).collect();
    let mut hue: [Vec<f32>; 3] = std::array::from_fn(|i| {
        let own: Vec<f32> = kept.iter().zip(&grey).map(|(k, g)| (k[i] + FLOOR).ln() - g).collect();
        smooth(&own, &weight, width, height)
    });
    // Most ink is print: its hue is the grey of this photo.
    for channel in &mut hue {
        let mut print: Vec<f32> = channel.iter().zip(&dark).filter(|(_, d)| **d > 0.3).map(|(h, _)| *h).collect();
        if print.len() > 500 {
            let middle = print.len() / 2;
            let (_, median, _) = print.select_nth_unstable_by(middle, f32::total_cmp);
            let median = *median;
            channel.iter_mut().for_each(|h| *h -= median);
        }
    }
    let level = |v: f32| {
        let v = v.clamp(0., 1.);
        let s = if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1. / 2.4) - 0.055 };
        (s * 255.) as u8
    };
    Ok(RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let i = y as usize * width + x as usize;
        let light = (grey[i] + 0.35 * (dark[i] * 2.).min(1.)).min(0.);
        let strength = (dark[i] * 2.5).min(1.);
        Rgb(std::array::from_fn(|c| {
            level((light + (hue[c][i] * GAIN).clamp(-2.2, 2.2) * strength).exp() - FLOOR)
        }))
    }))
}

/// The lines around question `number` on the page at `path`, in those colours and enlarged.
/// None where the page does not show which line the question begins on.
pub fn question_lines(ocr: &mut PageOcr, path: &Path, number: u32) -> PhotoResult<Option<RgbImage>> {
    // The size `localized_print` reads pages at: its rows are then in the cache already.
    let page = photos::thumbnail(&photos::load(path)?, 2500);
    let (_, page) = ocr.upright(&page)?;
    let rows = ocr.rows(&page, true, false)?;
    let Some([left, top, right, bottom]) = zone(&rows, number, page.dimensions()) else {
        return Ok(None);
    };
    // The paper and the print around are what the strokes are compared with.
    let margin = (bottom - top) / 2;
    let (x, y) = (left.saturating_sub(margin), top.saturating_sub(margin));
    let (w, h) = ((right + margin).min(page.width()) - x, (bottom + margin).min(page.height()) - y);
    let around = exaggerate(&imageops::crop_imm(&page, x, y, w, h).to_image())?;
    let (w, h) = (right - left, bottom - top);
    let lines = imageops::crop_imm(&around, left - x, top - y, w, h).to_image();
    let scale = (1500. / f64::from(w)).min(3.);
    let size = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    Ok(Some(imageops::resize(&lines, size(w), size(h), imageops::FilterType::Lanczos3)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_vision_090_a_second_pen_shows_on_dim_tinted_paper() {
        // Yellow lamp light that falls off to one side; print, a black letter and a blue one that
        // differs from it by a few levels only.
        let paper = |x: u32| {
            let light = 1. - f64::from(x) / 1600.;
            [210. * light, 196. * light, 160. * light]
        };
        let page = RgbImage::from_fn(640, 240, |x, y| {
            let bg = paper(x);
            let print = y % 24 < 10 && x % 9 < 4 && x < 360;
            let stroke = |from: u32| (from..from + 60).contains(&x) && (60..160).contains(&y) && ((x - from) % 20 < 7 || y % 34 < 7);
            let keep = if print { [0.16; 3] } else if stroke(400) { [0.30; 3] } else if stroke(520) { [0.30, 0.32, 0.44] } else { [1.; 3] };
            Rgb(std::array::from_fn(|i| (bg[i] * keep[i]) as u8))
        });
        let shown = exaggerate(&page).unwrap();
        let blue = |from: u32| {
            let strokes: Vec<i32> = (from..from + 60).flat_map(|x| (60..160).map(move |y| (x, y)))
                .filter(|&(x, y)| page.get_pixel(x, y)[1] < 80)
                .map(|(x, y)| i32::from(shown.get_pixel(x, y)[2]) - i32::from(shown.get_pixel(x, y)[0]))
                .collect();
            strokes.iter().sum::<i32>() / strokes.len() as i32
        };
        assert!(blue(400).abs() < 25 && blue(520) > 110, "{} {}", blue(400), blue(520));
    }

    #[test]
    fn fs_vision_090_the_lines_of_one_question_only() {
        let row = |top: i32, text: &str| ([100, top, 500, top + 20], text.to_owned(), 0.9);
        let rows = [row(100, "D. It was attacked by two animals."), row(130, "B29. What does paragraph 3 talk about?"), row(160, "A. The scene."), row(300, "(C) 30. What is the best title?")];
        assert_eq!(zone(&rows, 29, (1000, 800)), Some([0, 86, 780, 240]));
        assert!(zone(&rows, 30, (1000, 800)).is_some());
        assert_eq!(zone(&rows, 3, (1000, 800)), None);
        // The number begins a line of two passages: nobody knows which one is meant.
        let twice = [row(130, "1. What does he want?"), row(400, "1. Why did she leave?")];
        assert_eq!(zone(&twice, 1, (1000, 800)), None);
    }
}
