use super::{Result, Row, err};
use image::RgbImage;

unsafe extern "C" {
    fn aa_record_samples(rgb: *const u8, w: i32, h: i32, out_width: i32, result: *mut u8) -> i32;
    fn aa_record_scores(
        a: *const u8,
        b: *const u8,
        w: i32,
        h: i32,
        minimum: i32,
        scores: *mut f32,
    ) -> i32;
}
fn sample(im: &RgbImage, width: i32) -> Result<Vec<u8>> {
    let mut out = vec![0; width as usize * im.height() as usize * 3];
    if unsafe {
        aa_record_samples(
            im.as_raw().as_ptr(),
            im.width() as i32,
            im.height() as i32,
            width,
            out.as_mut_ptr(),
        )
    } < 0
    {
        return Err(err("转发记录页面像素无法采样"));
    }
    Ok(out)
}
pub fn page_shift(
    previous: &RgbImage,
    current: &RgbImage,
    expected: Option<f64>,
) -> Result<Option<i32>> {
    if previous.dimensions() != current.dimensions()
        || current.width() < 80
        || current.height() < 100
    {
        return Ok(None);
    }
    let w = 160.min(current.width() as i32 - 22);
    let h = current.height() as usize;
    let stride = w as usize * 3;
    let a = sample(previous, w)?;
    let b = sample(current, w)?;
    if a == b && expected.is_none_or(|v| v == 0.) {
        return Ok(Some(0));
    }
    let minimum = 48.max(h / 5);
    let mut scores = vec![0.; h - minimum + 1];
    // The exact comparison below ignores the top and bottom five rows. At the
    // largest allowed scroll the template would otherwise include the old
    // window's fixed bottom edge and discard the only valid alignment. Shorten
    // both inputs equally so the search still covers exactly h - minimum + 1 shifts.
    if unsafe {
        aa_record_scores(
            a.as_ptr(),
            b.as_ptr(),
            w,
            h as i32 - 5,
            minimum as i32 - 5,
            scores.as_mut_ptr(),
        )
    } < 0
    {
        return Err(err("转发记录页面位移无法匹配"));
    }
    let fits =
        |offset: usize| expected.is_none_or(|e| (offset as f64 - e).abs() <= 2.0f64.max(e.abs() * 0.04));
    // WeCom can scroll a record by a fraction of a pixel and then redraws photos
    // and text slightly differently (photos one row off from the text, a frame
    // edge anti-aliased anew). So a row may also match the old row above or below
    // it, or the average of two neighbours, and the offsets beside a template
    // match are tried too.
    let mut seeds = std::collections::BTreeSet::new();
    let mut candidates = std::collections::BTreeSet::new();
    for (offset, &score) in scores.iter().enumerate() {
        if score <= ((minimum - 10) * stride * 3) as f32 && fits(offset) {
            seeds.insert(offset);
            candidates.extend(
                (offset.saturating_sub(1)..=(offset + 1).min(scores.len() - 1)).filter(|&o| fits(o)),
            );
        }
    }
    let row = |k: usize| &a[k * stride..(k + 1) * stride];
    let mut passing = vec![];
    let mut exact_matches = vec![];
    for offset in candidates {
        let old = &a[(offset + 5) * stride..(h - 5) * stride];
        let newer = &b[5 * stride..5 * stride + old.len()];
        let mut low = old[..stride].to_vec();
        let mut high = low.clone();
        for r in old.chunks_exact(stride) {
            for k in 0..stride {
                low[k] = low[k].min(r[k]);
                high[k] = high[k].max(r[k]);
            }
        }
        let distinctive = (0..w as usize)
            .filter(|x| (0..3).any(|i| high[3 * x + i] - low[3 * x + i] > 12))
            .take(4)
            .count()
            >= 4;
        // Sums in half levels, so the average of two rows needs no rounding.
        let (mut total, mut largest, mut moved) = (0u64, 0u64, 0usize);
        let (mut exact_total, mut exact_largest) = (0u64, 0u64);
        for (i, s) in newer.chunks_exact(stride).enumerate() {
            let k = offset + 5 + i;
            let blend = |lo: usize, hi: usize| -> u64 {
                let (x, y) = (row(lo), row(hi));
                (0..stride)
                    .map(|j| (u64::from(x[j]) + u64::from(y[j])).abs_diff(2 * u64::from(s[j])))
                    .sum()
            };
            let exact = blend(k, k);
            let mut best = exact;
            for (lo, hi) in [(k - 1, k - 1), (k + 1, k + 1), (k - 1, k), (k, k + 1)] {
                if lo >= 5 && hi < h - 5 {
                    best = best.min(blend(lo, hi));
                }
            }
            moved += usize::from(best < exact);
            total += best;
            largest = largest.max(best);
            exact_total += exact;
            exact_largest = exact_largest.max(exact);
        }
        let passes = |total: u64, largest: u64| {
            distinctive && (total as f64) <= 0.9 * old.len() as f64 && largest <= 6 * stride as u64
        };
        if seeds.contains(&offset) && passes(exact_total, exact_largest) {
            exact_matches.push(offset);
        }
        if passes(total, largest) {
            passing.push((offset, moved, total));
        }
    }
    // Where every row fits one whole-pixel offset and only one does, keep it.
    if let [only] = exact_matches[..] {
        return Ok(Some(only as i32));
    }
    // One alignment, give or take a row: the run of neighbouring offsets that pass.
    // Separate runs (repeated bands) cannot be joined.
    let (Some(first), Some(last)) = (passing.first(), passing.last()) else {
        return Ok(None);
    };
    if last.0 - first.0 > 2 || passing.len() != last.0 - first.0 + 1 {
        return Ok(None);
    }
    Ok(passing
        .iter()
        .min_by_key(|(_, moved, total)| (*moved, *total))
        .map(|(offset, _, _)| *offset as i32))
}
pub struct Page {
    pub offset: i32,
    pub image: RgbImage,
    pub rows: Vec<Row>,
}
pub fn assemble(pages: &[Page]) -> Result<(RgbImage, Vec<Row>)> {
    let last = pages.last().ok_or_else(|| err("转发记录缺少页面"))?;
    let final_height = last
        .offset
        .checked_add(last.image.height() as i32)
        .filter(|n| *n > 0)
        .ok_or_else(|| err("转发记录页面高度无效"))?;
    let mut image = RgbImage::new(last.image.width(), final_height as u32);
    let mut rows = vec![];
    let mut start = 0;
    for (i, p) in pages.iter().enumerate() {
        let mut end = p.offset + p.image.height() as i32;
        if let Some(next) = pages.get(i + 1) {
            let middle = (end + next.offset) / 2;
            let covered = p
                .rows
                .iter()
                .map(|r| (p.offset + r.0[1] - 2, p.offset + r.0[3] + 2))
                .chain(
                    next.rows
                        .iter()
                        .map(|r| (next.offset + r.0[1] - 2, next.offset + r.0[3] + 2)),
                )
                .collect::<Vec<_>>();
            end = ((next.offset + 6).max(middle - 24)..(end - 6).min(middle + 25))
                .filter(|&y| !covered.iter().any(|&(l, h)| l <= y && y <= h))
                .min_by_key(|&y| (y - middle).abs())
                .unwrap_or(middle)
                .max(start);
        }
        if start < p.offset
            || end < start
            || end > p.offset + p.image.height() as i32
            || end > final_height
            || p.image.width() != image.width()
        {
            return Err(err("转发记录页面范围无效"));
        }
        let stride = image.width() as usize * 3;
        let target = &mut image.as_mut()[start as usize * stride..end as usize * stride];
        target.copy_from_slice(
            &p.image.as_raw()
                [(start - p.offset) as usize * stride..(end - p.offset) as usize * stride],
        );
        for (b, s, c) in &p.rows {
            let middle = b[1] + b[3] + 2 * p.offset;
            if start * 2 <= middle && middle < end * 2 {
                rows.push((
                    [b[0], p.offset + b[1], b[2], p.offset + b[3]],
                    s.clone(),
                    *c,
                ));
            }
        }
        start = end;
    }
    Ok((image, rows))
}
