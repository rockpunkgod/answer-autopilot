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
    let mut match_at = None;
    for (offset, &score) in scores.iter().enumerate() {
        if score > ((minimum - 10) * stride * 3) as f32
            || expected.is_some_and(|e| (offset as f64 - e).abs() > 2.0f64.max(e.abs() * 0.04))
        {
            continue;
        }
        let old = &a[(offset + 5) * stride..(h - 5) * stride];
        let newer = &b[5 * stride..5 * stride + old.len()];
        let mut low = old[..stride].to_vec();
        let mut high = low.clone();
        let mut total = 0u64;
        let mut largest = 0u64;
        for (r, s) in old.chunks_exact(stride).zip(newer.chunks_exact(stride)) {
            let mut sum = 0u64;
            for k in 0..stride {
                low[k] = low[k].min(r[k]);
                high[k] = high[k].max(r[k]);
                sum += u64::from(r[k].abs_diff(s[k]));
            }
            largest = largest.max(sum);
            total += sum;
        }
        let distinctive = (0..w as usize)
            .filter(|x| (0..3).any(|i| high[3 * x + i] - low[3 * x + i] > 12))
            .take(4)
            .count()
            >= 4;
        if distinctive && (total as f64) <= 0.45 * old.len() as f64 && largest <= 3 * stride as u64
        {
            if match_at.is_some() {
                return Ok(None);
            }
            match_at = Some(offset as i32);
        }
    }
    Ok(match_at)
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
