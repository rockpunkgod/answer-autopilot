use crate::{
    detector::{PageOcr, Row},
    photos::{PhotoResult, thumbnail},
};
use image::RgbImage;

pub fn lines(rows: &[&Row]) -> Vec<(f64, String)> {
    let mut ordered = rows.to_vec();
    ordered.sort_by_key(|(b, _, _)| b[1] + b[3]);
    let mut grouped: Vec<(f64, Vec<(i32, &str)>)> = Vec::new();
    for (b, text, _) in ordered {
        let mid = f64::from(b[1] + b[3]) * 0.5;
        if let Some((old, parts)) = grouped.last_mut()
            && (mid - *old).abs() < f64::from(b[3] - b[1]) * 0.5
        {
            parts.push((b[0], text));
        } else {
            grouped.push((mid, vec![(b[0], text)]));
        }
    }
    grouped
        .into_iter()
        .map(|(y, mut parts)| {
            parts.sort();
            (
                y,
                parts
                    .into_iter()
                    .map(|(_, t)| t)
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        })
        .collect()
}

fn labels(text: &str) -> Vec<(usize, u8)> {
    let mut found = Vec::new();
    let mut prev = None;
    for (pos, c) in text.char_indices() {
        if ('A'..='G').contains(&c)
            && !prev.is_some_and(|c: char| c.is_ascii_alphabetic())
            && text[pos + 1..].trim_start().starts_with(['.', '．', '、'])
        {
            found.push((pos, c as u8));
        }
        prev = Some(c);
    }
    found
}

fn split<'a>(rows: &[&'a Row], gutter: i32) -> (Vec<&'a Row>, Vec<&'a Row>) {
    rows.iter()
        .copied()
        .partition(|(b, _, _)| b[0] + b[2] < 2 * gutter)
}

fn cuts_option_table(rows: &[&Row], x: i32, height: f64) -> bool {
    let (a, b) = split(rows, x);
    let a = lines(&a);
    let b = lines(&b);
    let mut carried = 0;
    for (y, text) in &b {
        if let Some((0, right)) = labels(text.trim()).first()
            && let Some((_, left)) = a.iter().rev().find(|(yy, _)| (yy - y).abs() < height * 0.5)
            && let Some((_, last)) = labels(left).last()
            && *last + 1 == *right
        {
            carried += 1;
        }
    }
    f64::from(carried) >= 2.0f64.max(b.len() as f64 * 0.2)
}

pub(crate) fn gutter(rows: &[&Row], low: i32, high: i32) -> Option<i32> {
    let mut printed: Vec<_> = rows
        .iter()
        .filter(|(_, _, s)| *s > 0.8)
        .map(|(b, _, _)| b)
        .collect();
    if printed.len() < 8 {
        return None;
    }
    let mut heights: Vec<_> = printed.iter().map(|b| b[3] - b[1]).collect();
    heights.sort_unstable();
    let n = heights.len();
    let height = f64::from(heights[(n - 1) / 2] + heights[n / 2]) * 0.5;
    printed.retain(|b| f64::from(b[3] - b[1]) <= height * 1.5);
    let total = printed.iter().map(|b| b[2] - b[0]).sum::<i32>();
    let allowed = 2.max((printed.len() as f64 * 0.05).round_ties_even() as i32);
    let mut crossing = vec![0; high as usize + 2];
    for b in &printed {
        for x in b[0].max(0)..=b[2].min(high) {
            crossing[x as usize] += 1;
        }
    }
    let mut strips = Vec::new();
    let mut x = (f64::from(low) + f64::from(high - low) * 0.25) as i32;
    let end = f64::from(low) + f64::from(high - low) * 0.75;
    while f64::from(x) < end {
        if crossing[x as usize] > allowed {
            x += 1;
            continue;
        }
        let start = x;
        while f64::from(x) < end && crossing[x as usize] <= allowed {
            x += 1;
        }
        let middle = (start..x).min_by_key(|&i| crossing[i as usize])?;
        let left = printed
            .iter()
            .filter(|b| b[0] + b[2] < 2 * middle)
            .map(|b| b[2] - b[0])
            .sum::<i32>();
        if f64::from(x - start) >= height
            && f64::from(left.min(total - left)) >= f64::from(total) * 0.25
        {
            strips.push((crossing[middle as usize], -(x - start), middle));
        }
    }
    strips.sort_unstable();
    strips
        .into_iter()
        .map(|(_, _, m)| m)
        .find(|&m| !cuts_option_table(rows, m, height))
}

pub(crate) fn columns(rows: &[&Row], low: i32, high: i32, depth: u8) -> Vec<String> {
    if depth > 0
        && let Some(x) = gutter(rows, low, high)
    {
        let (a, b) = split(rows, x);
        let mut acc = columns(&a, low, x, depth - 1);
        acc.extend(columns(&b, x, high, depth - 1));
        return acc;
    }
    lines(rows).into_iter().map(|(_, s)| s).collect()
}

pub fn paper_text(rows: &[Row], width: u32) -> String {
    let rows: Vec<_> = rows.iter().filter(|(_, _, s)| *s > 0.5).collect();
    columns(&rows, 0, width as i32, 2).join("\n")
}

pub fn photo_text(ocr: &mut PageOcr, image: &RgbImage, max_edge: u32) -> PhotoResult<String> {
    let (_, page) = ocr.upright(image)?;
    let small = thumbnail(&page, max_edge);
    Ok(paper_text(&ocr.page_rows(&small)?, small.width()))
}

type TextResult = Result<String, String>;
type Pending = std::sync::Arc<(std::sync::Mutex<Option<TextResult>>, std::sync::Condvar)>;
#[derive(Default)]
struct OriginalCache {
    completed: std::collections::VecDeque<([u8; 32], String)>,
    pending: std::collections::HashMap<[u8; 32], Pending>,
}

pub fn original_text(ocr: &mut PageOcr, path: &std::path::Path) -> PhotoResult<String> {
    use sha2::{Digest, Sha256};
    use std::sync::{Arc, LazyLock, Mutex};
    static CACHE: LazyLock<Mutex<OriginalCache>> = LazyLock::new(Mutex::default);
    let bytes = std::fs::read(path)?;
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    let (pending, owner) = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = cache.completed.iter().position(|(key, _)| key == &digest) {
            let (key, found) = cache.completed.remove(i).unwrap();
            cache.completed.push_back((key, found.clone()));
            return Ok(found);
        }
        let owner = !cache.pending.contains_key(&digest);
        let pending = Arc::clone(cache.pending.entry(digest).or_default());
        (pending, owner)
    };
    let (lock, ready) = pending.as_ref();
    if !owner {
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let value = ready
            .wait_while(guard, |v| v.is_none())
            .unwrap_or_else(|e| e.into_inner());
        return value.as_ref().unwrap().clone().map_err(Into::into);
    }
    // Wake waiters even if the OCR provider panics while unpacking a broken model.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let image = crate::photos::decode(&bytes)?;
        photo_text(ocr, &image, 2200)
    }))
    .unwrap_or_else(|_| Err("原图识别异常中断".into()));
    let shared = result.as_ref().map(Clone::clone).map_err(|e| e.to_string());
    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(text) = &result
            && !text.trim().is_empty()
        {
            cache.completed.push_back((digest, text.clone()));
            if cache.completed.len() > 64 {
                cache.completed.pop_front();
            }
        }
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(shared);
        cache.pending.remove(&digest);
    }
    ready.notify_all();
    result
}
