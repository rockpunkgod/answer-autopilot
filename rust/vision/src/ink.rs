use crate::photos::PhotoResult;
use image::{GrayImage, Rgb, RgbImage};

unsafe extern "C" {
    fn aa_morph(
        src: *const u8,
        w: i32,
        h: i32,
        dst: *mut u8,
        kw: i32,
        kh: i32,
        close: bool,
    ) -> bool;
    fn aa_components(src: *const u8, w: i32, h: i32, labels: *mut i32) -> i32;
    fn aa_smooth_paper(
        src: *const u8,
        w: i32,
        h: i32,
        small: *mut u8,
        sw: i32,
        sh: i32,
        large: *mut u8,
    ) -> bool;
    fn aa_inpaint(src: *const u8, mask: *const u8, w: i32, h: i32, dst: *mut u8) -> bool;
}

pub type BoxRect = [i32; 4];
#[derive(Clone)]
pub struct Ink {
    pub mask: GrayImage,
    pub colour: &'static str,
    pub recovered_sparse: bool,
}
#[derive(Clone)]
pub(crate) struct Component {
    pub bbox: BoxRect,
    pub area: usize,
}

pub(crate) fn grayscale(p: &Rgb<u8>) -> u8 {
    ((19595 * u32::from(p[0]) + 38470 * u32::from(p[1]) + 7471 * u32::from(p[2]) + 32768) >> 16)
        as u8
}

fn med(hist: &[usize; 256], n: usize) -> f64 {
    if n == 0 {
        return f64::NAN;
    }
    let mut total = 0;
    let mut lower = 0;
    let mut set = false;
    for (i, &count) in hist.iter().enumerate() {
        total += count;
        if !set && total > (n - 1) / 2 {
            lower = i;
            set = true;
        }
        if total > n / 2 {
            return (lower + i) as f64 * 0.5;
        }
    }
    unreachable!()
}

pub(crate) fn morph(mask: &GrayImage, kw: i32, kh: i32, close: bool) -> PhotoResult<GrayImage> {
    let (w, h) = mask.dimensions();
    let mut dst = GrayImage::new(w, h);
    // SAFETY: the source and destination are disjoint packed, equally-sized 8-bit planes.
    if !unsafe {
        aa_morph(
            mask.as_ptr(),
            w.try_into()?,
            h.try_into()?,
            dst.as_mut_ptr(),
            kw,
            kh,
            close,
        )
    } {
        return Err("morphology failed".into());
    }
    Ok(dst)
}

pub(crate) fn components(mask: &GrayImage) -> PhotoResult<(Vec<i32>, Vec<Component>)> {
    let (w, h) = mask.dimensions();
    let mut labels = vec![0; mask.as_raw().len()];
    // SAFETY: one output i32 label per source pixel.
    let count = unsafe {
        aa_components(
            mask.as_ptr(),
            w.try_into()?,
            h.try_into()?,
            labels.as_mut_ptr(),
        )
    };
    if count < 0 {
        return Err("component labeling failed".into());
    }
    let mut stats = vec![
        Component {
            bbox: [w as i32, h as i32, 0, 0],
            area: 0
        };
        count as usize
    ];
    for (i, &label) in labels.iter().enumerate() {
        let stat = &mut stats[label as usize];
        let x = (i % w as usize) as i32;
        let y = (i / w as usize) as i32;
        let r = &mut stat.bbox;
        r[0] = r[0].min(x);
        r[1] = r[1].min(y);
        r[2] = r[2].max(x + 1);
        r[3] = r[3].max(y + 1);
        stat.area += 1;
    }
    Ok((labels, stats))
}

fn plane(w: u32, h: u32, values: impl IntoIterator<Item = u8>) -> GrayImage {
    GrayImage::from_raw(w, h, values.into_iter().collect()).unwrap()
}

pub(crate) fn hysteresis(w: u32, h: u32, score: &[f64], extra: &[bool]) -> PhotoResult<GrayImage> {
    let weak = plane(
        w,
        h,
        score
            .iter()
            .zip(extra)
            .map(|(s, e)| u8::from(*s > 16.0 && *e)),
    );
    let closed = morph(&weak, 3, 3, true)?;
    let (labels, stats) = components(&closed)?;
    let mut cores = vec![0; stats.len()];
    for ((s, p), &k) in score.iter().zip(closed.as_raw()).zip(&labels) {
        if *s > 30.0 && *p > 0 {
            cores[k as usize] += 1;
        }
    }
    cores[0] = 0;
    morph(
        &plane(
            w,
            h,
            labels.iter().map(|k| u8::from(cores[*k as usize] >= 12)),
        ),
        3,
        3,
        false,
    )
}

pub fn red_marks(mask: &GrayImage) -> PhotoResult<Vec<BoxRect>> {
    let (w, h) = mask.dimensions();
    let joined = morph(mask, 15, 9, false)?;
    let (labels, stats) = components(&joined)?;
    let mut count = vec![0; stats.len()];
    for (&p, &k) in mask.as_raw().iter().zip(&labels) {
        count[k as usize] += u32::from(p != 0);
    }
    let boxes: Vec<_> = stats
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(k, s)| {
            count[*k] >= 30 && (s.bbox[2] - s.bbox[0]).max(s.bbox[3] - s.bbox[1]) >= 12
        })
        .map(|(_, s)| s.bbox)
        .collect();
    let mut outside: Vec<bool> = boxes
        .iter()
        .map(|b| b[0] <= 0 || b[1] <= 0 || b[2] >= w as i32 || b[3] >= h as i32)
        .collect();
    loop {
        let mut changed = false;
        for (i, b) in boxes.iter().enumerate() {
            if outside[i] {
                continue;
            }
            if boxes.iter().zip(&outside).any(|(a, flag)| {
                *flag
                    && b[0] <= a[2] + 4
                    && a[0] <= b[2] + 4
                    && b[1] <= a[3] + 4
                    && a[1] <= b[3] + 4
            }) {
                outside[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut result: Vec<_> = boxes
        .into_iter()
        .zip(outside)
        .filter_map(|(b, out)| (!out).then_some(b))
        .collect();
    result.sort_by_key(|b| (b[1] / 40, b[0]));
    Ok(result)
}

fn tinted(image: &RgbImage, bias: [f64; 3], name: &str) -> (Vec<f64>, Vec<bool>) {
    let [pr, pg, pb] = bias;
    image
        .pixels()
        .map(|p| {
            let [r, g, b] = p.0.map(f64::from);
            match name {
                "红" => (
                    r - g.max(b) - (pr - pg.max(pb)),
                    r > 80.0 && r - g > 1.3 * (g - b).abs(),
                ),
                "绿" => (g - r.max(b) - (pg - pr.max(pb)), g > 70.0),
                "紫" => (r.min(b) - g - (pr.min(pb) - pg), b > 0.7 * r && r > 0.6 * b),
                _ => (b - r.max(g) - (pb - pr.max(pg)), b > 60.0),
            }
        })
        .unzip()
}

/// Gold gel pen keeps red and green near the paper while blue drops, with red and green
/// almost equal; light wood and skin lean to red. Score it against the local paper colour,
/// so warm lamp light or a yellow page cast is not read as ink, and only where that local
/// colour is still the page's paper rather than a desk showing past the page edge.
fn gold(image: &RgbImage, bias: [f64; 3]) -> PhotoResult<(Vec<f64>, Vec<bool>)> {
    let (_, paper) = paper_estimate(image)?;
    let page = bias[0].min(bias[1]) - bias[2];
    Ok(image
        .pixels()
        .zip(paper.pixels())
        .map(|(p, bg)| {
            let [r, g, b] = p.0.map(f64::from);
            let [pr, pg, pb] = bg.0.map(f64::from);
            let local = pr.min(pg) - pb;
            (
                r.min(g) - b - local,
                r > 100.0 && g > 85.0 && (r - g).abs() < 0.35 * (g - b) && local - page < 12.0,
            )
        })
        .unzip())
}

/// Faint or dull red pen, such as a thin stroke or one in the page's shadow, stays below the
/// red cores when measured against the photo's median paper. Measure each channel instead as
/// the share of the local paper's light it keeps: red ink keeps most of the red and loses green
/// at least as much as blue. Dark print keeps almost nothing of any channel, so it scores low,
/// and brown page edges or desks lose more blue than green. Only local paper with the page's
/// hue and at least half its brightness counts, so a desk or cloth past the page edge does not,
/// and nothing brighter than its paper.
fn faint(image: &RgbImage, bias: [f64; 3]) -> PhotoResult<(Vec<f64>, Vec<bool>)> {
    let (_, paper) = paper_estimate(image)?;
    let [pr, pg, pb] = bias;
    let luma = |[r, g, b]: [f64; 3]| 0.299 * r + 0.587 * g + 0.114 * b;
    let page = luma(bias);
    let linear = linear();
    Ok(image
        .pixels()
        .zip(paper.pixels())
        .map(|(p, bg)| {
            let [r, g, b]: [f64; 3] = std::array::from_fn(|i| {
                let kept = linear[usize::from(p[i])] / linear[usize::from(bg[i])].max(1e-6);
                f64::from(kept.min(1.0))
            });
            let local = bg.0.map(f64::from);
            let [lr, lg, lb] = local;
            let on_page = ((lr - lg) - (pr - pg)).abs() < 12.0
                && ((lb - lg) - (pb - pg)).abs() < 12.0
                && luma(local) >= 0.5 * page;
            (
                255.0 * (r - g.max(b)),
                r - g > 1.3 * (g - b).abs() && b >= g - 0.03 && on_page,
            )
        })
        .unzip())
}

/// Faint red counts only with a mark clear of the photo's edge and a stroke longer than two
/// and a half printed glyphs, so a line of small red-printed characters, such as the notice on
/// an answer sheet, is not taken for pen.
fn pen_sized(image: &RgbImage, mask: &GrayImage, tint: &[f64]) -> PhotoResult<bool> {
    let boxes = red_marks(mask)?;
    if boxes.is_empty() {
        return Ok(false);
    }
    let (w, h) = image.dimensions();
    let gray: Vec<_> = image.pixels().map(grayscale).collect();
    let (_, _, glyph) = glyphs(w, h, &gray, tint)?;
    let (_, stats) = components(mask)?;
    Ok(stats.iter().skip(1).any(|s| {
        let [x, y, r, b] = s.bbox;
        // The qualifying long stroke must belong to an accepted (non-edge) mark.
        // Otherwise a page-edge stroke can make an unrelated tiny printed glyph pass.
        f64::from((r - x).max(b - y)) >= 2.5 * glyph
            && boxes
                .iter()
                .any(|a| a[0] <= x && a[1] <= y && r <= a[2] && b <= a[3])
    }))
}

/// Keep coloured ink that looks like pen strokes. Wide bands such as a highlighter are dropped,
/// and so are colour fringes that hug printed glyphs (`print`) in rendered or sharpened pages.
fn strokes(mask: &GrayImage, print: &GrayImage) -> PhotoResult<GrayImage> {
    let (w, h) = mask.dimensions();
    let print = morph(print, 5, 5, false)?;
    let (labels, stats) = components(mask)?;
    let mut hugging = vec![0usize; stats.len()];
    for (&k, &near) in labels.iter().zip(print.as_raw()) {
        if near != 0 {
            hugging[k as usize] += 1;
        }
    }
    let keep: Vec<_> = stats
        .iter()
        .enumerate()
        .map(|(k, s)| {
            let span = (s.bbox[2] - s.bbox[0]) + (s.bbox[3] - s.bbox[1]);
            k != 0 && span > 0 && s.area as f64 <= 9.0 * f64::from(span) && 2 * hugging[k] < s.area
        })
        .collect();
    Ok(plane(
        w,
        h,
        labels.iter().map(|&k| u8::from(keep[k as usize])),
    ))
}

fn mark_count(mask: &GrayImage) -> usize {
    mask.as_raw().iter().map(|&p| usize::from(p != 0)).sum()
}

/// Dark components clear of the scored ink, with their median height as the printed glyph size.
fn glyphs(
    w: u32,
    h: u32,
    gray: &[u8],
    tint: &[f64],
) -> PhotoResult<(Vec<i32>, Vec<Component>, f64)> {
    let near = morph(
        &plane(w, h, tint.iter().map(|s| u8::from(*s > 8.0))),
        5,
        5,
        false,
    )?;
    let black = plane(
        w,
        h,
        gray.iter()
            .zip(near.as_raw())
            .map(|(&v, &n)| u8::from(v < 110 && n == 0)),
    );
    let (labels, stats) = components(&black)?;
    let mut heights: Vec<_> = stats
        .iter()
        .skip(1)
        .map(|s| s.bbox[3] - s.bbox[1])
        .filter(|h| (6..=60).contains(h))
        .collect();
    heights.sort_unstable();
    let n = heights.len();
    let glyph = if n == 0 {
        20.0
    } else {
        f64::from(heights[(n - 1) / 2] + heights[n / 2]) * 0.5
    };
    Ok((labels, stats, glyph))
}

fn beside(
    image: &RgbImage,
    tint: &[f64],
    mask: &GrayImage,
    max_h: f64,
) -> PhotoResult<Option<GrayImage>> {
    let boxes = red_marks(mask)?;
    if boxes.is_empty() {
        return Ok(None);
    }
    let (w, h) = image.dimensions();
    let gray: Vec<_> = image.pixels().map(grayscale).collect();
    let mut hist = [0; 256];
    for &v in &gray {
        hist[usize::from(v)] += 1;
    }
    let paper = med(&hist, gray.len());
    let (labels, stats, glyph) = glyphs(w, h, &gray, tint)?;
    let mut tints = vec![0.0; stats.len()];
    for (&k, &v) in labels.iter().zip(tint) {
        tints[k as usize] += v;
    }
    let letters: Vec<_> = stats
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(i, s)| {
            let [x, y, r, b] = s.bbox;
            let ww = f64::from(r - x);
            (f64::from(b - y) >= 2.2 * glyph
                && 0.8 * glyph <= ww
                && ww <= 12.0 * glyph
                && tints[i] < 6.0 * s.area as f64)
                .then_some(s.bbox)
        })
        .collect();
    let mut out = GrayImage::new(w, h);
    for b in boxes {
        let mut hist = [0; 256];
        let mut n = 0;
        for y in (b[1] - 25).max(0)..(b[3] + 25).min(h as i32) {
            for x in (b[0] - 25).max(0)..(b[2] + 25).min(w as i32) {
                hist[gray[(y * w as i32 + x) as usize] as usize] += 1;
                n += 1;
            }
        }
        if med(&hist, n) < 0.85 * paper {
            continue;
        }
        let bh = b[3] - b[1];
        if letters.iter().any(|a| {
            let ah = a[3] - a[1];
            let ratio = f64::from(bh) / f64::from(ah);
            f64::from(b[3].min(a[3]) - b[1].max(a[1])) >= 0.5 * f64::from(bh.min(ah))
                && f64::from((a[0] - b[2]).max(b[0] - a[2]).max(0)) <= 2.5 * f64::from(bh.max(ah))
                && (0.6..=max_h).contains(&ratio)
        }) {
            for y in b[1]..b[3] {
                for x in b[0]..b[2] {
                    let i = (y * w as i32 + x) as usize;
                    out.as_mut()[i] |= mask.as_raw()[i];
                }
            }
        }
    }
    Ok((mark_count(&out) > 0).then_some(out))
}

pub(crate) fn paper_estimate(image: &RgbImage) -> PhotoResult<(RgbImage, RgbImage)> {
    let (w, h) = image.dimensions();
    let mut small = RgbImage::new((w / 8).max(1), (h / 8).max(1));
    let mut large = RgbImage::new(w, h);
    // SAFETY: tightly packed RGB data and destination sizes match the supplied dimensions.
    if !unsafe {
        aa_smooth_paper(
            image.as_ptr(),
            w.try_into()?,
            h.try_into()?,
            small.as_mut_ptr(),
            small.width().try_into()?,
            small.height().try_into()?,
            large.as_mut_ptr(),
        )
    } {
        return Err("paper estimate failed".into());
    }
    Ok((small, large))
}

/// sRGB levels as linear light.
pub(crate) fn linear() -> [f32; 256] {
    std::array::from_fn(|i| {
        let s = i as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
}

fn sparse(
    image: &RgbImage,
    seed: &GrayImage,
    score: &[f64],
    extra: &[bool],
) -> PhotoResult<Option<GrayImage>> {
    let (w, h) = image.dimensions();
    let (_, paper) = paper_estimate(image)?;
    let linear = linear();
    let weak = morph(
        &plane(
            w,
            h,
            score
                .iter()
                .zip(extra)
                .map(|(&s, &e)| u8::from(s > 16.0 && e)),
        ),
        3,
        3,
        false,
    )?;
    let (tint, flags): (Vec<_>, Vec<_>) = image
        .pixels()
        .zip(paper.pixels())
        .zip(weak.as_raw())
        .map(|((p, bg), &weak)| {
            let ratio: [f32; 3] =
                std::array::from_fn(|i| linear[p[i] as usize] / linear[bg[i] as usize].max(1e-6));
            let peak = ratio[0].max(ratio[1]).max(ratio[2]).max(1e-6);
            let [r, g, b] = ratio.map(|v| f64::from((255.0 * v / peak) as i16));
            (
                r - g.max(b),
                weak > 0 && r > 80.0 && r - g > 1.3 * (g - b).abs(),
            )
        })
        .unzip();
    let mask = hysteresis(w, h, &tint, &flags)?;
    let keep = beside(image, &tint, &mask, 2.5)?;
    Ok(keep
        .filter(|m| {
            m.as_raw()
                .iter()
                .zip(seed.as_raw())
                .any(|(&a, &b)| a != 0 && b != 0)
        })
        .map(|_| mask))
}

pub fn detect(image: &RgbImage) -> PhotoResult<Ink> {
    let (w, h) = image.dimensions();
    let n = w as usize * h as usize;
    let mut hist = [[0; 256]; 3];
    for p in image.pixels() {
        for c in 0..3 {
            hist[c][usize::from(p[c])] += 1;
        }
    }
    let bias = hist.map(|ch| med(&ch, n));
    let mut red = None;
    let mut best = None;
    let mut bestcount = 0;
    for name in ["红", "绿", "紫"] {
        let (score, extra) = tinted(image, bias, name);
        let mask = hysteresis(w, h, &score, &extra)?;
        let size = mark_count(&mask);
        if f64::from(size as u32) / (n as f64) > 0.0002 && (best.is_none() || size > bestcount * 2)
        {
            bestcount = size;
            best = Some(Ink {
                mask: mask.clone(),
                colour: name,
                recovered_sparse: false,
            });
        }
        if name == "红" {
            red = Some((mask, score, extra));
        }
    }
    let (red, score, extra) = red.unwrap();
    if let Some(selected) = best {
        if selected.colour != "红"
            && mark_count(&red) > 0
            && beside(image, &score, &red, 2.5)?.is_some()
        {
            return Ok(Ink {
                mask: red,
                colour: "红",
                recovered_sparse: false,
            });
        }
        return Ok(selected);
    }
    let (blue_score, blue_extra) = tinted(image, bias, "蓝");
    let blue = hysteresis(w, h, &blue_score, &blue_extra)?;
    if let Some(mask) = beside(image, &blue_score, &blue, 1.7)? {
        return Ok(Ink {
            mask,
            colour: "蓝",
            recovered_sparse: false,
        });
    }
    if mark_count(&red) > 0
        && !red_marks(&red)?.is_empty()
        && let Some(mask) = sparse(image, &red, &score, &extra)?
    {
        return Ok(Ink {
            mask,
            colour: "红",
            recovered_sparse: true,
        });
    }
    // Gold gel pen is tried last, so it never displaces ink found by the checks above.
    let (gold_score, gold_extra) = gold(image, bias)?;
    let print = plane(w, h, image.pixels().map(|p| u8::from(grayscale(p) < 110)));
    let gold = strokes(&hysteresis(w, h, &gold_score, &gold_extra)?, &print)?;
    if f64::from(mark_count(&gold) as u32) / (n as f64) > 0.0002 {
        return Ok(Ink {
            mask: gold,
            colour: "金",
            recovered_sparse: false,
        });
    }
    // Faint red comes after gold, so it only fills a result that is still blank. Its strokes are
    // as dark as print, so print excludes the pixels scored as faint red themselves.
    let (faint_score, faint_extra) = faint(image, bias)?;
    let print = plane(
        w,
        h,
        image
            .pixels()
            .zip(&faint_score)
            .map(|(p, s)| u8::from(grayscale(p) < 110 && *s < 15.0)),
    );
    let faint = strokes(&hysteresis(w, h, &faint_score, &faint_extra)?, &print)?;
    if f64::from(mark_count(&faint) as u32) / (n as f64) > 0.0002
        && pen_sized(image, &faint, &faint_score)?
    {
        return Ok(Ink {
            mask: faint,
            colour: "红",
            recovered_sparse: false,
        });
    }
    Ok(Ink {
        mask: GrayImage::new(w, h),
        colour: "",
        recovered_sparse: false,
    })
}

/// Restore the page without allocating the red annotation preview.
pub fn print_layer(image: &RgbImage, mask: &GrayImage) -> PhotoResult<RgbImage> {
    let (w, h) = image.dimensions();
    if mask.dimensions() != (w, h) {
        return Err("mask/image size mismatch".into());
    }
    let wide = morph(mask, 5, 5, false)?;
    let mut student = RgbImage::new(w, h);
    // SAFETY: all input and output buffers have the same width and height; strides match their channel counts.
    if !unsafe {
        aa_inpaint(
            image.as_ptr(),
            wide.as_ptr(),
            w.try_into()?,
            h.try_into()?,
            student.as_mut_ptr(),
        )
    } {
        return Err("inpaint failed".into());
    }
    Ok(student)
}

pub fn separate(image: &RgbImage, mask: &GrayImage) -> PhotoResult<(RgbImage, RgbImage)> {
    let student = print_layer(image, mask)?;
    let (w, h) = image.dimensions();
    let red = RgbImage::from_fn(w, h, |x, y| {
        if mask.get_pixel(x, y)[0] > 0 {
            Rgb([215, 0, 0])
        } else {
            let v = (255.0 - (255.0 - f64::from(grayscale(image.get_pixel(x, y)))) * 0.22) as u8;
            Rgb([v; 3])
        }
    });
    Ok((student, red))
}

pub fn photo_ink(path: &std::path::Path, side: u32) -> PhotoResult<Ink> {
    let raw = crate::photos::decode_orientation(&std::fs::read(path)?, false)?;
    detect(&crate::photos::thumbnail(&raw, side))
}

pub fn has_marks(
    ocr: &mut crate::detector::PageOcr,
    path: &std::path::Path,
    side: u32,
) -> PhotoResult<bool> {
    let observed = photo_ink(path, side)?;
    let boxes = red_marks(&observed.mask)?;
    let red = observed.colour == "红";
    let barrel = red && crate::desk::barrel(&observed.mask, &boxes)?;
    let edge = || {
        let (w, h) = observed.mask.dimensions();
        (0..w).any(|x| observed.mask[(x, 0)][0] != 0 || observed.mask[(x, h - 1)][0] != 0)
            || (0..h).any(|y| observed.mask[(0, y)][0] != 0 || observed.mask[(w - 1, y)][0] != 0)
    };
    if !barrel && (!boxes.is_empty() || !red || !edge()) {
        return Ok(!boxes.is_empty());
    }
    let raw = crate::photos::load(path)?;
    let (_, upright) = ocr.upright(&raw)?;
    let page = crate::photos::thumbnail(&upright, 2048);
    let mut ink = detect(&page)?;
    let desk = crate::desk::recover(ocr, &page, &mut ink)?;
    if barrel {
        if let Some(info) = desk {
            return Ok(!info.boxes.is_empty());
        }
        if !boxes.is_empty() {
            return Ok(true);
        }
    }
    Ok(crate::bottom::find(ocr, &page, &ink)?.is_some())
}

pub fn can_reuse_grade(prior: &serde_json::Value, path: &std::path::Path) -> PhotoResult<bool> {
    can_reuse_with(prior, || photo_ink(path, 1600))
}

pub(crate) fn can_reuse_with(
    prior: &serde_json::Value,
    read: impl FnOnce() -> PhotoResult<Ink>,
) -> PhotoResult<bool> {
    if prior["status"] != "GRADED" || !prior["materials"].is_array() {
        return Ok(false);
    }
    if prior["red_marks"] != 0 || crate::checked_papers::truthy(&prior["sparse_red_checked"]) {
        return Ok(true);
    }
    Ok(!read()?.recovered_sparse)
}

#[cfg(test)]
mod tests {
    use super::{detect, red_marks};
    use image::{Rgb, RgbImage};

    /// A sideways worksheet on lavender paper with rows of printed glyphs.
    fn page(paper: impl Fn(u32) -> [u8; 3]) -> RgbImage {
        let mut img = RgbImage::from_fn(900, 1600, |x, _| Rgb(paper(x)));
        for row in 0..30 {
            for col in 0..40 {
                let (x0, y0) = (120 + col * 17, 80 + row * 48);
                for y in y0..y0 + 16 {
                    for x in x0..x0 + 9 {
                        img.put_pixel(x, y, Rgb([40, 40, 48]));
                    }
                }
            }
        }
        img
    }

    fn stroke(img: &mut RgbImage, points: impl Iterator<Item = (f64, f64)>, ink: [u8; 3]) {
        for (x, y) in points {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    img.put_pixel((x as i32 + dx) as u32, (y as i32 + dy) as u32, Rgb(ink));
                }
            }
        }
    }

    fn line(a: (f64, f64), b: (f64, f64)) -> impl Iterator<Item = (f64, f64)> {
        (0..=200).map(move |i| {
            let t = f64::from(i) / 200.0;
            (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
        })
    }

    const LAVENDER: [u8; 3] = [188, 185, 199];

    #[test]
    fn fs_vision_041_overlapping_red_correction_keeps_blue_student_ink() {
        let mut img = RgbImage::from_pixel(640, 480, Rgb([244, 244, 242]));
        let blue = [32, 65, 180];
        stroke(&mut img, line((80., 180.), (320., 180.)), blue);
        stroke(&mut img, line((136., 136.), (224., 224.)), [204, 26, 39]);
        stroke(&mut img, line((136., 224.), (224., 136.)), [204, 26, 39]);
        let ink = detect(&img).unwrap();
        assert_eq!(ink.colour, "红");
        assert_ne!(ink.mask.get_pixel(180, 180)[0], 0);
        assert_eq!(ink.mask.get_pixel(260, 180)[0], 0);
        let (student, _) = super::separate(&img, &ink.mask).unwrap();
        assert_eq!(student.get_pixel(260, 180).0, blue);
        assert_ne!(student.get_pixel(180, 180).0, [204, 26, 39]);
    }

    #[test]
    fn fs_vision_010_gold_correction_letters_count_as_marking_ink() {
        let mut img = page(|_| LAVENDER);
        let gold = [196, 191, 145];
        // A gold "C" and "A" written beside two question numbers.
        let arc = (0..=300).map(|i| {
            let a = 0.8 + 4.6 * f64::from(i) / 300.0;
            (60.0 + 22.0 * a.cos(), 300.0 + 22.0 * a.sin())
        });
        stroke(&mut img, arc, gold);
        stroke(&mut img, line((40.0, 460.0), (60.0, 410.0)), gold);
        stroke(&mut img, line((60.0, 410.0), (80.0, 460.0)), gold);
        stroke(&mut img, line((48.0, 440.0), (72.0, 440.0)), gold);
        let ink = detect(&img).unwrap();
        assert_eq!(ink.colour, "金");
        assert_eq!(red_marks(&ink.mask).unwrap().len(), 2);
    }

    #[test]
    fn fs_vision_010_lamp_cast_highlighter_and_glyph_fringes_are_not_gold_ink() {
        // Warm lamp light turns the right of the page yellow; no ink was added.
        let lamp = page(|x| {
            let t = f64::from(x) / 899.0;
            let mix = |a: f64, b: f64| (a + (b - a) * t) as u8;
            [mix(188.0, 206.0), mix(185.0, 196.0), mix(199.0, 160.0)]
        });
        assert_eq!(detect(&lamp).unwrap().colour, "");
        // A yellow highlighter band over a printed line is a wide band, not a pen stroke.
        let mut marked = page(|_| LAVENDER);
        for y in 222..250 {
            for x in 110..720 {
                let p = marked.get_pixel_mut(x, y);
                if p[0] > 100 {
                    *p = Rgb([226, 216, 112]);
                }
            }
        }
        assert_eq!(detect(&marked).unwrap().colour, "");
        // A rendered page whose anti-aliased glyphs carry warm colour fringes.
        let mut rendered = page(|_| [255, 255, 255]);
        for row in 0..30 {
            for col in 0..40 {
                let (x0, y0) = (120 + col * 17, 80 + row * 48);
                for y in y0..y0 + 16 {
                    rendered.put_pixel(x0 + 9, y, Rgb([187, 153, 117]));
                }
            }
        }
        assert_eq!(detect(&rendered).unwrap().colour, "");
        // A light wooden desk with darker grain showing past the corner of the page.
        let mut desk = page(|_| LAVENDER);
        for y in 0..220 {
            for x in 0..110 - y / 2 {
                let grain = (x + 2 * y) % 7 < 2;
                let wood = if grain {
                    [196, 180, 128]
                } else {
                    [206, 196, 158]
                };
                desk.put_pixel(x, y, Rgb(wood));
            }
        }
        assert_eq!(detect(&desk).unwrap().colour, "");
    }

    #[test]
    fn fs_vision_010_gold_is_only_read_on_the_page_paper() {
        // Wood fills the left of the photo; a gold stroke sits on the page to the right.
        // Pale wood whose hue alone would pass as gold.
        let mut img = page(|x| if x < 300 { [206, 196, 158] } else { LAVENDER });
        stroke(
            &mut img,
            line((760.0, 300.0), (800.0, 380.0)),
            [196, 191, 145],
        );
        let (_, flags) = super::gold(&img, LAVENDER.map(f64::from)).unwrap();
        let at = |x: u32, y: u32| flags[(y * img.width() + x) as usize];
        assert!(at(780, 340));
        assert!(!at(150, 800));
    }

    /// Paper and pen colour measured on the ticket 394 page: a dull, faint dark red.
    const GREY_PAPER: [u8; 3] = [201, 195, 197];
    const DULL_RED: [u8; 3] = [130, 89, 101];

    /// A tick beside one question number and a loop around another, in the left margin.
    fn margin_marks(img: &mut RgbImage, ink: [u8; 3]) {
        stroke(img, line((40.0, 300.0), (55.0, 330.0)), ink);
        stroke(img, line((55.0, 330.0), (90.0, 260.0)), ink);
        let around = (0..=300).map(|i| {
            let a = std::f64::consts::TAU * f64::from(i) / 300.0;
            (65.0 + 24.0 * a.cos(), 460.0 + 30.0 * a.sin())
        });
        stroke(img, around, ink);
    }

    #[test]
    fn fs_vision_011_faint_dull_red_pen_counts_as_marking_ink() {
        let mut img = page(|_| GREY_PAPER);
        margin_marks(&mut img, DULL_RED);
        let ink = detect(&img).unwrap();
        assert_eq!(ink.colour, "红");
        assert!(!ink.recovered_sparse);
        assert_eq!(red_marks(&ink.mask).unwrap().len(), 2);
    }

    #[test]
    fn fs_vision_011_edge_strokes_cannot_make_small_print_qualify_as_pen() {
        let image = page(|_| GREY_PAPER);
        let mut mask = image::GrayImage::from_fn(image.width(), image.height(), |x, y| {
            image::Luma([u8::from(
                (x < 4 && (100..200).contains(&y))
                    || ((50..59).contains(&x) && (300..316).contains(&y)),
            )])
        });
        let tint = vec![0.0; mask.as_raw().len()];
        assert_eq!(red_marks(&mask).unwrap().len(), 1);
        assert!(!super::pen_sized(&image, &mask, &tint).unwrap());

        // A long stroke away from the edge now really is evidence of a pen-sized mark.
        for y in 400..470 {
            for x in 50..54 {
                mask.put_pixel(x, y, image::Luma([1]));
            }
        }
        assert!(super::pen_sized(&image, &mask, &tint).unwrap());
    }

    #[test]
    fn fs_vision_011_warm_print_page_edges_and_printed_red_notices_are_not_faint_red() {
        // Dark print with a warm cast keeps almost none of the paper's light in any channel.
        let mut warm = page(|_| [201, 193, 186]);
        for p in warm.pixels_mut() {
            if p[0] < 100 {
                *p = Rgb([40, 31, 27]);
            }
        }
        assert_eq!(detect(&warm).unwrap().colour, "");
        // Brown shading along stacked page edges on cream paper loses more blue than green.
        let mut cream = page(|_| [200, 198, 178]);
        margin_marks(&mut cream, [150, 128, 100]);
        assert_eq!(detect(&cream).unwrap().colour, "");
        // Greyish shapes on a teal cloth showing past the page edge, red only against the teal.
        let mut cloth = page(|_| GREY_PAPER);
        for y in 200..560 {
            for x in 0..110 {
                cloth.put_pixel(x, y, Rgb([90, 150, 160]));
            }
        }
        margin_marks(&mut cloth, [110, 95, 105]);
        assert_eq!(detect(&cloth).unwrap().colour, "");
        // A notice line printed in the same dull red, glyph for glyph the size of the print.
        let mut notice = page(|_| GREY_PAPER);
        for col in 0..40 {
            let x0 = 120 + col * 17;
            for y in 40..56 {
                for x in x0..x0 + 9 {
                    notice.put_pixel(x, y, Rgb(DULL_RED));
                }
            }
        }
        assert_eq!(detect(&notice).unwrap().colour, "");
    }
}
