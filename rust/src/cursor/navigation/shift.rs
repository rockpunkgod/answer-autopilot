use super::controls::Rect;
use image::RgbImage;

/// Python uses Pillow BOX in luminance at 64 columns, then compares only rows containing ink.
fn sample(im: &RgbImage) -> Vec<[u8; 64]> {
    let w = im.width() as usize;
    let ratios = (0..64)
        .map(|x| {
            let scale = w as f64 / 64.;
            let center = (x as f64 + 0.5) * scale;
            let support = 0.5 * scale.max(1.);
            let l = ((center - support + 0.5) as isize).clamp(0, w as isize) as usize;
            let r = ((center + support + 0.5) as isize).clamp(0, w as isize) as usize;
            (l, r)
        })
        .collect::<Vec<_>>();
    im.as_raw()
        .chunks_exact(w * 3)
        .map(|row| {
            let lum = row
                .chunks_exact(3)
                .map(|p| {
                    (19595 * u32::from(p[0])
                        + 38470 * u32::from(p[1])
                        + 7471 * u32::from(p[2])
                        + 32768)
                        >> 16
                })
                .collect::<Vec<_>>();
            let mut out = [0; 64];
            for (x, &(l, r)) in ratios.iter().enumerate() {
                if r > l {
                    let weight = ((1 << 22) as f64 / (r - l) as f64 + 0.5) as u64;
                    out[x] = ((u64::from(lum[l..r].iter().sum::<u32>()) * weight + (1 << 21)) >> 22)
                        .min(255) as u8;
                }
            }
            out
        })
        .collect()
}
pub fn content_shift(
    old: &RgbImage,
    old_chat: Rect,
    new: &RgbImage,
    new_chat: Rect,
) -> Option<i32> {
    measured(old, old_chat, new, new_chat, false)
}

/// Only a history read may use an exact match around one changing patch.
/// Delivery, receipt search and navigation keep their original pixel checks.
pub(crate) fn history_content_shift(
    old: &RgbImage,
    old_chat: Rect,
    new: &RgbImage,
    new_chat: Rect,
) -> Option<i32> {
    measured(old, old_chat, new, new_chat, true)
}

fn measured(
    old: &RgbImage,
    old_chat: Rect,
    new: &RgbImage,
    new_chat: Rect,
    history: bool,
) -> Option<i32> {
    if old_chat != new_chat || old.dimensions() != new.dimensions() || old.width() == 0 {
        return None;
    }
    let a = sample(old);
    let b = sample(new);
    let h = a.len();
    let shortest = 8.max((h as f64 * 0.15) as usize);
    if shortest >= h {
        return None;
    }
    let drawn: Vec<_> = a
        .iter()
        .map(|row| {
            let sum = row.iter().map(|&v| u64::from(v)).sum::<u64>();
            let squares = row
                .iter()
                .map(|&v| u64::from(v) * u64::from(v))
                .sum::<u64>();
            64 * squares - sum * sum > 4 * 64 * 64
        })
        .collect();
    if drawn.iter().filter(|&&v| v).count() < 10 {
        return None;
    }
    let mut errors = vec![f32::INFINITY; h];
    let mut best = 0;
    for shift in 0..h - shortest {
        let mut count = 0;
        let mut sum = 0u64;
        for (i, active) in drawn[..h - shift].iter().enumerate() {
            if *active {
                count += 1;
                sum += a[i]
                    .iter()
                    .zip(&b[i + shift])
                    .map(|(&x, &y)| u64::from(x.abs_diff(y)))
                    .sum::<u64>();
            }
        }
        if count < 6.max(shortest / 10) {
            continue;
        }
        errors[shift] = sum as f32 / (64 * count) as f32;
        if errors[shift] < errors[best] {
            best = shift;
        }
    }
    if !errors[best].is_finite() {
        return None;
    }
    if errors[best] > 6. {
        return Some(-1);
    }
    let other = errors
        .iter()
        .enumerate()
        .filter(|(i, _)| i.abs_diff(best) > 6)
        .map(|(_, e)| *e)
        .fold(f32::INFINITY, f32::min);
    if other < errors[best] * 2. + 1. {
        None
    } else if errors[best] <= 1.5
        || history && best > 0 && isolated_patch(&a[..h - best], &b[best..], &drawn[..h - best])
    {
        Some(best as i32)
    } else {
        None
    }
}

// Require matching ink above and below the patch and an exact match in
// every other sample. Do not infer a scroll from a blank or redrawn page.
fn isolated_patch(a: &[[u8; 64]], b: &[[u8; 64]], drawn: &[bool]) -> bool {
    let (mut left, mut right, mut top, mut bottom) = (64, 0, a.len(), 0);
    for (y, (old, new)) in a.iter().zip(b).enumerate() {
        if old == new {
            continue;
        }
        top = top.min(y);
        bottom = y + 1;
        for (x, (p, q)) in old.iter().zip(new).enumerate() {
            if p != q {
                left = left.min(x);
                right = right.max(x + 1);
            }
        }
        if right - left > 16 || bottom - top > a.len() / 4 {
            return false;
        }
    }
    top < bottom
        && drawn[..top].iter().filter(|&&v| v).count() >= 8
        && drawn[bottom..].iter().filter(|&&v| v).count() >= 8
}
