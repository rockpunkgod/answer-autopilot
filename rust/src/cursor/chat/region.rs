use super::{Box4, Error, PhotoCheck, Result, Row, UNREAD, contrast, sub, top_pill};
use image::RgbImage;
use std::collections::{BTreeSet, HashMap};

fn panel_edge(im: &RgbImage, row: u32, right: bool) -> [u8; 3] {
    let w = im.width();
    let margin = (w / 100).max(2);
    let max_bar = (w / 100).max(8);
    let pixel = |x: u32| im.get_pixel(if right { w - 1 - x } else { x }, row).0;
    // Channel spread is 33 on the panel, 51 on the antialiased edge and over 180 in the bar.
    let spread = |[r, g, b]: [u8; 3]| r.max(g).max(b) - r.min(g).min(b);
    let probe = pixel(margin);
    if spread(probe) < 48 {
        return probe;
    }
    let start = (0..margin)
        .rev()
        .find(|&x| spread(pixel(x)) < 48)
        .map_or(0, |x| x + 1);
    for x in margin + 1..=(start + max_bar).min(w - 1) {
        let color = pixel(x);
        if spread(color) < 48 {
            if (start..x).any(|i| spread(pixel(i)) >= 70) {
                return color;
            }
            break;
        }
    }
    probe
}

/// The group announcement stays fixed while bubbles scroll underneath it.
pub(super) fn pinned_bottom(im: &RgbImage, background: [u8; 3], rows: &[Row]) -> Option<u32> {
    let (w, h) = im.dimensions();
    if w < 16 || h < 16 {
        return None;
    }
    for (bounds, text, _) in rows {
        let [left, top, _, bottom] = *bounds;
        let line_height = bottom - top;
        if !text.trim_end().ends_with("置顶了")
            || line_height <= 0
            || top < 0
            || top > 2 * line_height
            || left > w as i32 / 4
        {
            continue;
        }
        let y = ((top + bottom) / 2) as u32;
        if y >= h {
            continue;
        }
        let fill = panel_edge(im, y, false);
        if fill[0] >= fill[1]
            || fill[1] >= fill[2]
            || fill == background
            || panel_edge(im, y, true) != fill
        {
            continue;
        }
        let margin = (w / 100).max(2);
        let last_probe = (margin + (w / 100).max(8)).min(w - 1);
        // The antialiased bar tips can be 11 levels off the fill, the chat background at least 24.
        let spans_panel = |row| {
            [false, true].into_iter().all(|right| {
                (margin..=last_probe).any(|offset| {
                    let x = if right { w - 1 - offset } else { offset };
                    contrast(im.get_pixel(x, row).0, fill) <= 12
                })
            })
        };
        let start = (0..y).rev().take_while(|&row| spans_panel(row)).count() as u32;
        let end = (y..h).find(|&row| !spans_panel(row)).unwrap_or(h);
        if y - start <= line_height as u32
            && end > bottom as u32
            && end < h
            && end <= (bottom + 4 * line_height) as u32
        {
            return Some(end);
        }
    }
    None
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Component {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub id: i32,
    pub square: i32,
    pub area: f64,
}
unsafe extern "C" {
    fn aa_chat_regions(
        mask: *const u8,
        width: i32,
        height: i32,
        op: i32,
        out: *mut Component,
        capacity: i32,
        labels: *mut i32,
    ) -> i32;
}

pub(crate) fn components(
    mask: &[u8],
    w: i32,
    h: i32,
    op: i32,
    labels: Option<&mut [i32]>,
) -> Result<Vec<Component>> {
    if w <= 0
        || h <= 0
        || mask.len() != w as usize * h as usize
        || labels.as_ref().is_some_and(|l| l.len() != mask.len())
    {
        return Err(Error::Navigation("聊天像素区域尺寸无效".into()));
    }
    let label_ptr = labels.map_or(std::ptr::null_mut(), |l| l.as_mut_ptr());
    let mut output = vec![Component::default(); 64];
    loop {
        let count = unsafe {
            aa_chat_regions(
                mask.as_ptr(),
                w,
                h,
                op,
                output.as_mut_ptr(),
                output.len() as i32,
                label_ptr,
            )
        };
        if count < 0 {
            return Err(Error::Navigation("聊天区域轮廓提取失败".into()));
        }
        if count as usize <= output.len() {
            output.truncate(count as usize);
            return Ok(output);
        }
        output.resize(count as usize, Component::default());
    }
}
pub(super) fn tiles(
    im: &RgbImage,
    diff: &[u8],
    photo: &mut Option<&mut PhotoCheck<'_>>,
) -> Result<(BTreeSet<Box4>, BTreeSet<Box4>)> {
    let (w, h) = (im.width() as i32, im.height() as i32);
    let mask = diff
        .iter()
        .enumerate()
        .map(|(i, &d)| {
            let x = (i % w as usize) as i32;
            u8::from(d > 1 && x >= 14 && x < w - 14)
        })
        .collect::<Vec<_>>();
    let mut paper = BTreeSet::new();
    let mut other = BTreeSet::new();
    for c in components(&mask, w, h, 0, None)? {
        let short_strip = c.h < 60 && c.h >= 32 && c.w >= 3 * c.h && photo.is_some();
        if f64::from(c.x) >= 0.3 * w as f64
            || c.w < 60
            || c.h < 60 && !short_strip
            || c.area < 0.95 * f64::from((c.w - 1) * (c.h - 1))
        {
            continue;
        }
        let b = [c.x, c.y, c.x + c.w - 1, c.y + c.h - 1];
        let tile = sub(im, b);
        if tile
            .pixels()
            .filter(|p| p.0.iter().all(|&v| v < 160))
            .take(30)
            .count()
            < 30
        {
            continue;
        }
        let pale = tile
            .pixels()
            .filter(|p| p.0.iter().all(|&v| v >= 240))
            .count();
        // Short photo strips need the same cache witness as text-like dark tiles.
        if short_strip || 2 * pale < (c.w * c.h) as usize {
            if photo.is_some() {
                other.insert(b);
            }
        } else if c.square != 0 || photo.as_mut().is_some_and(|check| check(&tile)) {
            paper.insert(b);
        }
    }
    Ok((paper, other))
}
pub(super) fn pill(im: &RgbImage, diff: &[u8], rows: &[Row]) -> Result<Vec<usize>> {
    let (w, h) = (im.width() as i32, im.height() as i32);
    for &(b, ref text, score) in rows {
        if score < 0.4 || !UNREAD.is_match(text.trim()) || !top_pill(b, w, h) {
            continue;
        }
        let [x0, y0, x1, y1] = b;
        let pad = (y1 - y0).max(12) * 2;
        let (l, t, r, bt) = (
            (x0 - pad).max(0),
            (y0 - pad).max(0),
            (x1 + pad).min(w),
            (y1 + pad).min(h),
        );
        if l >= r || t >= bt {
            continue;
        }
        let positions: Vec<_> = (t..bt)
            .flat_map(|y| (l..r).map(move |x| (y * w + x) as usize))
            .collect();
        let mask = positions
            .iter()
            .map(|&i| u8::from(diff[i] > 3))
            .collect::<Vec<_>>();
        let mut labels = vec![0; mask.len()];
        for c in components(&mask, r - l, bt - t, 1, Some(&mut labels))? {
            if !(c.x > 0
                && c.x + c.w < r - l
                && c.y > 0
                && c.y + c.h < bt - t
                && c.x + l <= x0 + 2
                && c.x + c.w + l >= x1 - 2
                && c.y + t <= y0 + 2
                && c.y + c.h + t >= y1 - 2
                && f64::from(c.h) <= 3.2 * f64::from(y1 - y0)
                && c.w <= x1 - x0 + pad * 2
                && c.area > 0.65 * f64::from(c.w * c.h))
            {
                continue;
            }
            let chosen: Vec<_> = positions
                .iter()
                .zip(&labels)
                .filter_map(|(&p, &id)| (c.id == id).then_some(p))
                .collect();
            let mut white = 0;
            let mut blue = 0;
            for &i in &chosen {
                let p = &im.as_raw()[3 * i..3 * i + 3];
                white += usize::from(p.iter().all(|&v| v >= 250));
                blue += usize::from(i32::from(p[2]) - i32::from(p[0]) > 70);
            }
            if white as f64 > 0.35 * chosen.len() as f64 && blue >= 12 {
                return Ok(chosen);
            }
        }
    }
    Ok(vec![])
}
pub(super) struct Statistics {
    pub flat: f64,
    pub dominant: f64,
    pub main: [u8; 3],
    pub name: bool,
}
pub(super) fn stats(region: &RgbImage, bg: [u8; 3]) -> Statistics {
    let mut counts = HashMap::new();
    let mut flat = 0;
    let mut green = 0;
    let mut dark = 0;
    let mut dark_sum = 0u64;
    for p in region.pixels() {
        let c = p.0;
        *counts.entry(c).or_insert(0usize) += 1;
        flat += usize::from(contrast(c, bg) <= 10);
        green += usize::from(i32::from(c[1]) - i32::from(c[0]) > 50);
        let sum = c.iter().map(|&x| u64::from(x)).sum::<u64>();
        if sum < 600 {
            dark += 1;
            dark_sum += sum;
        }
    }
    let (&main, &n) = counts
        .iter()
        .max_by(|(a, n), (b, m)| n.cmp(m).then_with(|| b.cmp(a)))
        .unwrap();
    let total = f64::from(region.width() * region.height());
    Statistics {
        flat: flat as f64 / total,
        dominant: n as f64 / total,
        main,
        name: dark > 0 && (green as f64 / total > 0.02 || dark_sum > dark * 330),
    }
}
