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
        let letter = match c {
            'A'..='G' => Some(c as u8),
            'Ａ'..='Ｇ' => Some((c as u32 - 'Ａ' as u32) as u8 + b'A'),
            _ => None,
        };
        if let Some(letter) = letter
            && !prev.is_some_and(|c: char| c.is_ascii_alphabetic())
            && text[pos + c.len_utf8()..]
                .trim_start()
                .starts_with(['.', '．', '、', ')', '）', ':', '：'])
        {
            found.push((pos, letter));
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
        let first = text.trim().trim_start_matches(['(', '（']).trim_start();
        if let Some((0, right)) = labels(first).first()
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

type Outcome<T> = Result<Option<T>, String>;
type Pending<T> = std::sync::Arc<(std::sync::Mutex<Option<Outcome<T>>>, std::sync::Condvar)>;

#[derive(Default)]
struct Entries<T> {
    completed: std::collections::VecDeque<([u8; 32], T)>,
    pending: std::collections::HashMap<[u8; 32], Pending<T>>,
}

/// One bounded cache per visual pass. Only nonempty successful readings are
/// kept. A page-specific acceptance decision must be made by the caller.
#[derive(Default)]
pub struct ReadCache<T>(std::sync::Mutex<Entries<T>>);

impl<T: Clone> ReadCache<T> {
    pub fn read(
        &self,
        bytes: &[u8],
        read: impl FnOnce(&[u8]) -> PhotoResult<Option<T>>,
    ) -> PhotoResult<Option<T>> {
        use sha2::{Digest, Sha256};
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        let (pending, owner) = {
            let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = cache.completed.iter().position(|(key, _)| key == &digest) {
                let (key, found) = cache.completed.remove(i).unwrap();
                cache.completed.push_back((key, found.clone()));
                return Ok(Some(found));
            }
            let owner = !cache.pending.contains_key(&digest);
            let pending = std::sync::Arc::clone(cache.pending.entry(digest).or_default());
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
        // Release all waiters on a decoder or inference failure. No model
        // call runs under the cache lock.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(bytes)))
            .unwrap_or_else(|_| Err("原图识别异常中断".into()));
        let shared = result.as_ref().map(Clone::clone).map_err(|e| e.to_string());
        {
            let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(Some(text)) = &result {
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
}

pub fn original_text(ocr: &mut PageOcr, path: &std::path::Path) -> PhotoResult<String> {
    original_text_from_bytes(ocr, &std::fs::read(path)?)
}

// Keep the measured coordinates alongside the existing text cache. The
// pixels themselves are never cached. The angle belongs to these exact bytes.
#[derive(Default)]
struct Reading {
    angle: u16,
    width: u32,
    lines: Vec<Row>,
    text: String,
}
type SharedReading = std::sync::Arc<Reading>;
const ORIGINAL_EDGE: u32 = 2200;

// The print image is separated from the same EXIF-oriented byte snapshot
// as the regular intake reading. Changing the ink does not rotate the page.
static ORIGINAL: std::sync::LazyLock<ReadCache<SharedReading>> =
    std::sync::LazyLock::new(ReadCache::default);

pub fn known_angle(bytes: &[u8]) -> Option<u16> {
    use sha2::{Digest, Sha256};
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    let cache = ORIGINAL.0.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .completed
        .iter()
        .rev()
        .find(|(key, _)| *key == digest)
        .map(|(_, v)| v.angle)
}

/// Apply the measured orientation before inspecting horizontal blanks.
/// The same upright raster can be used for OCR and a permitted image retry.
pub fn orient_print(page: RgbImage, angle: Option<u16>) -> RgbImage {
    match angle {
        Some(a @ (90 | 180 | 270)) => PageOcr::turn(&page, a),
        _ => page,
    }
}

pub fn print_text(ocr: &mut PageOcr, upright: bool, page: &RgbImage) -> PhotoResult<String> {
    if upright {
        if let Ok(rows) = ocr.page_rows(page) {
            let text = paper_text(&rows, page.width());
            if !text.trim().is_empty() {
                return Ok(text);
            }
        }
    }
    photo_text(ocr, page, ORIGINAL_EDGE)
}

fn original_reading(
    ocr: &mut PageOcr,
    bytes: &[u8],
    capture: Option<&mut Option<RgbImage>>,
) -> PhotoResult<Option<SharedReading>> {
    ORIGINAL.read(bytes, |raw| {
        let image = crate::photos::decode(raw)?;
        let (angle, oriented) = ocr.upright(&image)?;
        let small = thumbnail(&oriented, ORIGINAL_EDGE);
        let lines = ocr.page_rows(&small)?;
        let width = small.width();
        let text = paper_text(&lines, width);
        if let Some(page) = capture {
            *page = Some(small);
        }
        Ok((!text.trim().is_empty()).then(|| {
            std::sync::Arc::new(Reading {
                angle,
                width,
                lines,
                text,
            })
        }))
    })
}

pub fn original_text_from_bytes(ocr: &mut PageOcr, bytes: &[u8]) -> PhotoResult<String> {
    Ok(original_reading(ocr, bytes, None)?
        .map(|v| v.text.clone())
        .unwrap_or_default())
}

// These layout readings only locate an edition. They never replace the
// transcript or the original question numbers and labels passed to alignment.
fn layout_views(rows: &[Row], width: u32, original: &str) -> Vec<String> {
    let mut alternatives = Vec::new();
    let full = rows.iter().filter(|r| r.2 > 0.5).collect::<Vec<_>>();
    let mut heights = full
        .iter()
        .map(|r| (r.0[3] - r.0[1]).max(1))
        .collect::<Vec<_>>();
    if heights.len() < 8 {
        return alternatives;
    }
    let mid = heights.len() / 2;
    let height = *heights.select_nth_unstable(mid).1;
    let center = width as i32 / 2;
    let (left, right) = split(&full, center);
    let spans = full
        .iter()
        .filter(|r| r.0[0] + height / 3 < center && r.0[2] > center + height / 3)
        .count();
    let prose = |side: &[&Row]| {
        side.iter()
            .filter(|r| r.2 > 0.8 && r.1.bytes().filter(u8::is_ascii_alphabetic).count() >= 12)
            .count()
    };
    let columns = spans <= 2.max(full.len() / 6)
        && prose(&left) >= 4
        && prose(&right) >= 4
        && !cuts_option_table(&full, center, f64::from(height));
    let build = |side: &[&Row], threshold: f64| {
        let rows = side
            .iter()
            .copied()
            .filter(|r| r.2 >= threshold)
            .collect::<Vec<_>>();
        lines(&rows)
            .into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut push = |text: String| {
        if text.len() >= 100 && text != original && !alternatives.contains(&text) {
            alternatives.push(text)
        }
    };
    if columns {
        let (a, b) = (build(&left, 0.5), build(&right, 0.5));
        push(format!("{a}\n{b}"));
        // A second passage in the other physical column must not dilute
        // the full-column coverage of this one.
        push(a);
        push(b);
    }
    // A low confidence annotation can split a printed sentence. Omitting
    // it is only a search hint. It never authorizes a new answer mapping.
    if full.iter().any(|r| r.2 < 0.92) {
        push(build(&full, 0.92));
        if columns {
            push(build(&left, 0.92) + "\n" + &build(&right, 0.92));
        }
    }
    alternatives
}

pub fn search_views(ocr: &mut PageOcr, bytes: &[u8], raw: &str) -> PhotoResult<Vec<String>> {
    let Some(page) = original_reading(ocr, bytes, None)? else {
        return Ok(vec![]);
    };
    let mut views = layout_views(&page.lines, page.width, raw);
    if !page.text.is_empty() && page.text != raw && !views.contains(&page.text) {
        views.insert(0, page.text.clone());
    }
    Ok(views)
}

// Only needed if the inexpensive re-layout of the intake rows did not
// resolve a near match. Reuse orientation and recognition caches.
pub fn tight_search_view(ocr: &mut PageOcr, bytes: &[u8]) -> PhotoResult<Option<String>> {
    with_original_rows(ocr, bytes, |ocr, original, _, get| {
        let image = get()?;
        let tight = ocr.rows(&image, true, true)?;
        let body = paper_text(&tight, image.width());
        Ok((body != original && body.len() >= 100).then_some(body))
    })
}

pub(crate) fn with_original_rows<T, F>(
    ocr: &mut PageOcr,
    bytes: &[u8],
    read: F,
) -> PhotoResult<Option<T>>
where
    F: FnOnce(
        &mut PageOcr,
        &str,
        &[Row],
        &mut dyn FnMut() -> PhotoResult<RgbImage>,
    ) -> PhotoResult<Option<T>>,
{
    let mut image = None;
    let Some(rows) = original_reading(ocr, bytes, Some(&mut image))? else {
        return Ok(None);
    };
    read(ocr, &rows.text, &rows.lines, &mut || {
        if let Some(page) = image.take() {
            return Ok(page);
        }
        // Resize before turning to avoid a second full-resolution RGB copy.
        let page = thumbnail(&crate::photos::decode(bytes)?, ORIGINAL_EDGE);
        Ok(orient_print(page, Some(rows.angle)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_vision_076_print_direction_only_follows_exact_original_bytes() {
        let original = b"synthetic:print-direction-page";
        let other = b"synthetic:print-direction-page!";
        assert_eq!(known_angle(other), None);
        ORIGINAL
            .read(original, |_| {
                Ok(Some(std::sync::Arc::new(Reading {
                    angle: 90,
                    width: 17,
                    lines: vec![],
                    text: "synthetic".into(),
                })))
            })
            .unwrap();
        assert_eq!(known_angle(original), Some(90));
        assert_eq!(known_angle(other), None);
        let page = RgbImage::from_fn(17, 8, |x, y| image::Rgb([x as u8, y as u8, 13]));
        let tilted = image::imageops::rotate90(&page);
        assert_eq!(orient_print(tilted.clone(), known_angle(original)), page);
        assert_eq!(orient_print(tilted.clone(), known_angle(other)), tilted);
        assert_eq!(orient_print(page.clone(), Some(0)), page);
    }

    #[test]
    fn fs_vision_073_only_use_intact_columns_as_separate_search_views() {
        let mut rows = Vec::new();
        for i in 0..8 {
            let y = 10 + i * 40;
            for (x, name) in [(15, "Left"), (525, "Right")] {
                rows.push((
                    [x, y, x + 420, y + 30],
                    format!("{name} passage line {i} continues with printed words."),
                    0.99,
                ));
            }
        }
        let original = paper_text(&rows, 1000);
        let snapshots = rows.clone();
        let alts = layout_views(&rows, 1000, &original);
        assert!(
            alts.iter()
                .any(|v| v.contains("Left passage line 7") && !v.contains("Right passage"))
        );
        assert!(
            alts.iter()
                .any(|v| v.contains("Right passage line 7") && !v.contains("Left passage"))
        );
        assert_eq!(snapshots, rows);
        for (i, row) in rows.iter_mut().enumerate() {
            row.1 = if i % 2 == 0 {
                format!("A. First printed choice B. Second answer {i}")
            } else {
                format!("C. Another possible choice D. The final one {i}")
            };
        }
        assert!(layout_views(&rows, 1000, "").is_empty());
        for (a, b) in [
            (
                "A) first choice B) second choice",
                "C) third choice D) final choice",
            ),
            (
                "Ａ）first choice Ｂ）second choice",
                "Ｃ）third choice Ｄ）final choice",
            ),
            (
                "（Ａ）first choice （Ｂ）second choice",
                "（Ｃ）third choice （Ｄ）final choice",
            ),
            (
                "(A) first choice (B) second choice",
                "(C) third choice (D) final choice",
            ),
        ] {
            for (i, row) in rows.iter_mut().enumerate() {
                row.1 = if i % 2 == 0 { a.into() } else { b.into() }
            }
            assert!(layout_views(&rows, 1000, "").is_empty());
        }
        for (i, r) in rows.iter_mut().enumerate() {
            r.0 = [5, 10 + i as i32 * 24, 985, 32 + i as i32 * 24];
            r.1 = format!("One wide normal printed sentence number {i}.");
        }
        assert!(layout_views(&rows, 1000, "").is_empty());
        rows[5].2 = 0.65;
        let views = layout_views(&rows, 1000, "");
        assert_eq!(views.len(), 1);
        assert!(!views[0].contains("number 5."));
        assert!(paper_text(&rows, 1000).contains("number 5."));
    }

    #[test]
    fn fs_vision_058_readings_follow_bytes_and_retry_empty_or_failed_reads() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = ReadCache::<String>::default();
        assert!(cache.read(b"snapshot", |_| Ok(None)).unwrap().is_none());
        assert!(cache.read(b"snapshot", |_| Err("retry".into())).is_err());
        assert!(
            cache
                .read(b"snapshot", |_| panic!("decoder failed"))
                .is_err()
        );
        let calls = AtomicUsize::new(0);
        let start = std::sync::Barrier::new(6);
        std::thread::scope(|threads| {
            for _ in 0..6 {
                threads.spawn(|| {
                    start.wait();
                    let got = cache
                        .read(b"snapshot", |b| {
                            calls.fetch_add(1, Ordering::Relaxed);
                            std::thread::sleep(std::time::Duration::from_millis(15));
                            Ok(Some(String::from_utf8(b.to_vec())?))
                        })
                        .unwrap();
                    assert_eq!(got.as_deref(), Some("snapshot"));
                });
            }
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same.bmp");
        let a = RgbImage::from_pixel(32, 16, image::Rgb([15, 41, 12]));
        let b = RgbImage::from_pixel(32, 16, image::Rgb([29, 43, 50]));
        a.save(&path).unwrap();
        let prior = std::fs::read(&path).unwrap();
        b.save(&path).unwrap();
        let current = std::fs::read(&path).unwrap();
        assert_eq!(current.len(), prior.len());
        let read = |bytes: &[u8]| Ok(Some(crate::photos::decode(bytes)?[(0, 0)][0].to_string()));
        assert_eq!(cache.read(&prior, read).unwrap().as_deref(), Some("15"));
        assert_eq!(cache.read(&current, read).unwrap().as_deref(), Some("29"));
        let other = ReadCache::<String>::default();
        assert_eq!(
            other
                .read(&prior, |_| Ok(Some("print".into())))
                .unwrap()
                .as_deref(),
            Some("print")
        );
        assert_eq!(
            cache.read(&prior, |_| panic!("hit")).unwrap().as_deref(),
            Some("15")
        );
        for n in 0..65u8 {
            cache.read(&[n], |_| Ok(Some(n.to_string()))).unwrap();
        }
        assert_eq!(cache.0.lock().unwrap().completed.len(), 64);
        assert_eq!(
            cache
                .read(&prior, |_| Ok(Some("evicted".into())))
                .unwrap()
                .as_deref(),
            Some("evicted")
        );
    }
}
