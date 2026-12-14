use super::*;
use crate::{bottom, desk, grade_inputs::crop, ink};
use image::imageops;
pub(super) fn tile(mask: &GrayImage, [x, y, r, b]: BoxRect) -> GrayImage {
    imageops::crop_imm(mask, x as u32, y as u32, (r - x) as u32, (b - y) as u32).to_image()
}
pub(crate) fn percentile(v: &mut [f64], q: f64) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    let pos = (v.len() - 1) as f64 * q;
    v[pos.floor() as usize] + pos.fract() * (v[pos.ceil() as usize] - v[pos.floor() as usize])
}
pub(super) fn extent(mask: &GrayImage, [x, y, r, b]: BoxRect) -> Option<BoxRect> {
    let mut a = [r, b, x, y];
    for yy in y..b {
        for xx in x..r {
            if mask.get_pixel(xx as u32, yy as u32)[0] > 0 {
                a[0] = a[0].min(xx);
                a[1] = a[1].min(yy);
                a[2] = a[2].max(xx + 1);
                a[3] = a[3].max(yy + 1);
            }
        }
    }
    (a[0] < a[2]).then_some(a)
}
/// The extent of a pen loop drawn around something, such as a circled option letter: its ink
/// reaches the rim in at least 20 of 24 directions from the middle of the extent, while the
/// middle itself stays nearly empty. Ticks, crosses and slashes all run through the middle.
pub(super) fn ring(mask: &GrayImage, b: BoxRect) -> Option<BoxRect> {
    let e @ [x, y, r, end] = extent(mask, b)?;
    let (w, h) = (f64::from(r - x), f64::from(end - y));
    if w.min(h) < 20. || w > 2.5 * h || h > 2.5 * w {
        return None;
    }
    let (cx, cy) = (f64::from(x + r) / 2., f64::from(y + end) / 2.);
    let mut directions = [false; 24];
    let (mut middle, mut inked) = (0, 0);
    for yy in y..end {
        for xx in x..r {
            let dx = (f64::from(xx) + 0.5 - cx) / (w / 2.);
            let dy = (f64::from(yy) + 0.5 - cy) / (h / 2.);
            let ink = mask.get_pixel(xx as u32, yy as u32)[0] != 0;
            let distance = dx.hypot(dy);
            if distance < 0.35 {
                middle += 1;
                inked += usize::from(ink);
            } else if ink && distance >= 0.55 {
                let k = (dy.atan2(dx) + std::f64::consts::PI) / std::f64::consts::TAU * 24.;
                directions[(k as usize).min(23)] = true;
            }
        }
    }
    (directions.iter().filter(|d| **d).count() >= 20 && 10 * inked <= middle).then_some(e)
}
#[derive(PartialEq, Debug, Clone, Copy)]
pub enum Shape {
    Other,
    Patch,
    Stroke,
    Tick(f64, f64),
}
pub fn shape(mask: &GrayImage, b: BoxRect) -> Shape {
    let Some([x, y, r, end]) = extent(mask, b) else {
        return Shape::Other;
    };
    let w = f64::from(r - x);
    let h = f64::from(end - y);
    if w < 14. || h < 4. {
        return Shape::Other;
    }
    let xs: Vec<_> = (0..15)
        .map(|i| f64::from(x) + f64::from(i) * (w - 1.) / 14.)
        .collect();
    let mut bands: [Vec<f64>; 15] = Default::default();
    let mut count = 0;
    for yy in y..end {
        for xx in x..r {
            if mask.get_pixel(xx as u32, yy as u32)[0] > 0 {
                count += 1;
                for (i, pos) in xs.iter().enumerate() {
                    if (f64::from(xx) - pos).abs() <= (w * 0.04).max(1.5) {
                        bands[i].push(f64::from(yy));
                    }
                }
            }
        }
    }
    if count < 30 || bands.iter().any(Vec::is_empty) {
        return Shape::Other;
    }
    let mut curve = [0.; 15];
    let mut dispersed = 0;
    for (i, band) in bands.iter_mut().enumerate() {
        curve[i] = percentile(band, 0.75);
        if percentile(band, 0.9) - percentile(band, 0.1) > 0.34 * h {
            dispersed += 1
        }
    }
    let bend = curve
        .iter()
        .enumerate()
        .reduce(|a, b| if a.1 >= b.1 { a } else { b })
        .unwrap()
        .0;
    let min = curve.iter().copied().fold(f64::INFINITY, f64::min);
    if w >= 2.4 * h && f64::from(count) >= 0.66 * w * h && curve[bend] - min <= 0.32 * h {
        return Shape::Patch;
    }
    if dispersed > 4 || h < 11. {
        return Shape::Other;
    }
    if w > 0.9 * h
        && (2..=8).contains(&bend)
        && curve[bend] - curve[0] >= 7_f64.max(0.17 * h)
        && curve[bend] - curve[14] >= 8_f64.max(0.22 * h)
        && curve[0] < curve[1]
        && curve[..=bend].windows(2).all(|p| p[0] - p[1] < 0.13 * h)
        && curve[bend..].windows(2).all(|p| p[1] - p[0] < 0.10 * h)
    {
        return Shape::Tick(xs[bend], curve[bend]);
    }
    if w > 1.1 * h
        && curve[0] - curve[14] >= 0.68 * h
        && curve.windows(2).all(|p| p[1] - p[0] <= 2_f64.max(0.09 * h))
    {
        Shape::Stroke
    } else {
        Shape::Other
    }
}
pub(super) fn crossing(mask: &GrayImage, h: i32) -> PhotoResult<Option<[i32; 2]>> {
    if mask.width() == 0 || mask.height() == 0 {
        return Ok(None);
    }
    unsafe extern "C" {
        fn aa_crossing(src: *const u8, w: i32, h: i32, line_height: i32, xy: *mut i32) -> i32;
    }
    let mut p = [0; 2];
    match unsafe {
        aa_crossing(
            mask.as_ptr(),
            mask.width() as i32,
            mask.height() as i32,
            h,
            p.as_mut_ptr(),
        )
    } {
        1 => Ok(Some(p)),
        0 => Ok(None),
        _ => Err("无法复核题号旁的交叉笔画".into()),
    }
}
pub(super) fn margin_cross(mask: &GrayImage, loc: BoxRect) -> PhotoResult<Option<[i32; 2]>> {
    let w = f64::from(mask.width());
    let x = f64::from(loc[0]);
    let y = f64::from(loc[1] + loc[3]) / 2.;
    let h = loc[3] - loc[1];
    let area = [
        (x - 0.15 * w).max(0.) as i32,
        (y - 1.8 * f64::from(h)).max(0.) as i32,
        (x + 0.012 * w).min(w) as i32,
        (y + 1.8 * f64::from(h)).min(f64::from(mask.height())) as i32,
    ];
    Ok(crossing(&tile(mask, area), h)?.map(|[x, y]| [area[0] + x, area[1] + y]))
}
pub(super) fn option_at(
    rows: &[Row],
    mask: &GrayImage,
    boxes: &[BoxRect],
    ids: &[usize],
    loc: BoxRect,
    below: i32,
    label_only: bool,
) -> Option<String> {
    let mut choices = BTreeMap::new();
    for (b, t, score) in rows {
        let t = t.trim();
        if *score < 0.70 || b[1] < loc[1] || b[3] > below || !OPTION.is_match(t) {
            continue;
        }
        if choices.insert(t.as_bytes()[0], *b).is_some() {
            return None;
        }
    }
    if choices.len() != 4 {
        return None;
    }
    let mut areas = Vec::new();
    for (key, [x, y, r, b]) in choices {
        let r = if label_only { r.min(x + b - y) } else { r };
        let mut count = 0;
        for id in ids {
            if let Some(&[a, c, d, e]) = id.checked_sub(1).and_then(|i| boxes.get(i)) {
                for yy in y.max(c)..b.min(e) {
                    for xx in x.max(a)..r.min(d) {
                        count += usize::from(mask.get_pixel(xx as u32, yy as u32)[0] != 0);
                    }
                }
            }
        }
        areas.push((key, count));
    }
    areas.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let (key, count) = areas[0];
    (count >= 20 && count >= 4 * areas[1].1.max(1)).then(|| (key as char).to_string())
}
pub(super) fn crossed_choice(
    ocr: &mut PageOcr,
    image: &RgbImage,
    mask: &GrayImage,
    boxes: &[BoxRect],
    ids: &[usize],
    loc: BoxRect,
    below: i32,
) -> PhotoResult<Option<(String, String)>> {
    let left = loc[0];
    let margin = f64::from(image.width()) * 0.12;
    let candidates = ids
        .iter()
        .filter_map(|id| id.checked_sub(1).and_then(|i| boxes.get(i)))
        .filter(|b| {
            let middle = f64::from(b[0] + b[2]) / 2.;
            f64::from(left) - margin < middle && middle < f64::from(left) && b[3] < below
        })
        .copied()
        .collect::<Vec<_>>();
    let mut found = BTreeSet::new();
    for &[x, y, r, b] in &candidates {
        let w = r - x;
        let h = b - y;
        let cy = f64::from(y + b) / 2.;
        if cy < f64::from(loc[1])
            || cy > f64::from(loc[3]) + 0.5 * f64::from(loc[3] - loc[1])
            || w.min(h) < 20
        {
            continue;
        }
        let ink = tile(mask, [x, y, r, b]);
        let aspect = f64::from(h) / f64::from(w);
        if !(aspect > 0.45 && aspect < 2.2 && bottom::diagonal(&ink))
            && crossing(&ink, h)?.is_none()
        {
            continue;
        }
        let round = |f: f64| f.round_ties_even() as i32;
        let area = [
            (x - round(0.35 * f64::from(w))).max(0),
            (y - round(0.25 * f64::from(h))).max(0),
            (left + round(0.15 * f64::from(w))).min(image.width() as i32),
            (b + round(0.25 * f64::from(h))).min(below),
        ];
        if area[0] >= area[2]
            || area[1] >= area[3]
            || !bottom::strike_hits_dark(image, &ink, [x, y, r, b])?
        {
            continue;
        }
        let student = ink::separate(&crop(image, area), &tile(mask, area))?.0;
        let Some(original) = desk::read_letter(ocr, &student, true)? else {
            continue;
        };
        for &[cx, cy, cr, cb] in &candidates {
            let under = b <= cy && cy < b + h && (cx + cr - x - r).abs() < 2 * w;
            let beside = (0..w).contains(&(cx - r).max(x - cr))
                && 2 * (b.min(cb) - y.max(cy)) > h.min(cb - cy);
            if !(under || beside) || f64::from(cb - cy) <= 0.45 * f64::from(h) || cb - cy >= 2 * h {
                continue;
            }
            let glyph = tile(mask, [cx, cy, cr, cb]);
            let (labels, parts) = ink::components(&glyph)?;
            let Some((i, largest)) = parts
                .iter()
                .enumerate()
                .skip(1)
                .max_by(|a, b| a.1.area.cmp(&b.1.area).then_with(|| b.0.cmp(&a.0)))
            else {
                continue;
            };
            let total = parts.iter().skip(1).map(|v| v.area).sum::<usize>();
            let select = largest.area as f64 >= 0.95 * total as f64;
            let letter = RgbImage::from_fn(glyph.width(), glyph.height(), |x, y| {
                let is_ink = if select {
                    labels[y as usize * glyph.width() as usize + x as usize] == i as i32
                } else {
                    glyph.get_pixel(x, y)[0] != 0
                };
                image::Rgb([if is_ink { 0 } else { 255 }; 3])
            });
            if let Some(c) = desk::read_letter(ocr, &letter, true)?.filter(|l| *l != original) {
                found.insert((original.clone(), c));
            }
        }
    }
    Ok(if found.len() == 1 {
        found.into_iter().next()
    } else {
        None
    })
}
