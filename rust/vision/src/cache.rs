use crate::photos::{aspect, distance, load, signature};
use chrono::{DateTime, Datelike, Local, TimeDelta};
use image::RgbImage;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const SMALL_EDGE: u32 = 1000;
const FINE_MARGIN: f32 = 0.02;
// A strip is compared by its ink along the line, and on a grid as high as its own shape gives.
const STRIP_LINE: (usize, usize) = (144, 1);
const STRIP_LINE_LIMIT: f32 = 0.25;
const STRIP_GRID: usize = 96;
const STRIP_LIMIT: f32 = 0.40;

pub fn cache_dirs(root: &Path, now: DateTime<Local>, hours: i64) -> Vec<PathBuf> {
    let last = now.format("%Y-%m").to_string();
    let previous = if now.month() == 1 {
        format!("{:04}-12", now.year() - 1)
    } else {
        format!("{:04}-{:02}", now.year(), now.month() - 1)
    };
    let first = (now - TimeDelta::hours(hours))
        .format("%Y-%m")
        .to_string()
        .min(previous);
    let mut result = Vec::new();
    let Ok(accounts) = fs::read_dir(root) else {
        return result;
    };
    for account in accounts.flatten() {
        let Ok(dirs) = fs::read_dir(account.path().join("Cache").join("Image")) else {
            continue;
        };
        for d in dirs.flatten() {
            let name = d.file_name().to_string_lossy().into_owned();
            if name >= first && name <= last && d.path().is_dir() {
                result.push(d.path());
            }
        }
    }
    result
}

#[derive(Clone)]
struct Sample {
    coarse: Vec<f32>,
    fine: Vec<f32>,
    // Where the ink lies along the line, for a picture wide enough to be shown as a strip.
    line: Vec<f32>,
    ratio: f64,
    edge: u32,
}

#[derive(Clone)]
struct Match {
    path: PathBuf,
    sample: Arc<Sample>,
    distance: f64,
    edge: u32,
    size: u64,
    stamp: SystemTime,
}

/// A wide, low tile: a line or two of print, shown in the chat less than 80 pixels high.
fn strip(thumb: &RgbImage) -> bool {
    thumb.height() < 80 && thumb.width() >= 3 * thumb.height()
}

fn quality_order(a: &Match, b: &Match) -> Ordering {
    (a.edge, a.size)
        .cmp(&(b.edge, b.size))
        .then_with(|| b.distance.total_cmp(&a.distance))
}

fn family(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .split('(')
        .next()
        .unwrap_or_default()
        .into()
}

fn sharper(
    target: &[f32],
    thumb: &RgbImage,
    best: &Match,
    matches: &[Match],
    nearest: f64,
) -> Option<Match> {
    if best.edge >= SMALL_EDGE || nearest > 0.12 {
        return None;
    }
    let preview = &best.sample.fine;
    if distance(target, preview) > 0.16 {
        return None;
    }
    let ratio = aspect(thumb);
    let already_larger = best.edge > thumb.width().max(thumb.height());
    let mut families: Vec<(String, f32, &Match)> = Vec::new();
    for candidate in matches {
        if candidate.edge < SMALL_EDGE
            || candidate.distance > 0.30_f64.min(nearest + 0.25)
            || candidate.path.parent() != best.path.parent()
        {
            continue;
        }
        let dt = candidate
            .stamp
            .duration_since(best.stamp)
            .or_else(|_| best.stamp.duration_since(candidate.stamp))
            .ok()?;
        if dt.as_secs_f64() > 300.0 {
            continue;
        }
        if (candidate.sample.ratio - ratio).abs() > 0.02 * ratio {
            continue;
        }
        let fine = &candidate.sample.fine;
        let err = distance(fine, target).max(distance(fine, preview));
        // Coarse neighbors can be different pages of the same app. Before
        // upgrading one, require the fine agreement already used for previews.
        let limit = if already_larger && candidate.distance <= nearest + 0.12 {
            0.16
        } else {
            0.30
        };
        if err > limit {
            continue;
        }
        let name = family(&candidate.path);
        if let Some(slot) = families.iter_mut().find(|(n, _, _)| n == &name) {
            if (candidate.edge, candidate.size) > (slot.2.edge, slot.2.size)
                || ((candidate.edge, candidate.size) == (slot.2.edge, slot.2.size) && err < slot.1)
            {
                *slot = (name, err, candidate);
            }
        } else {
            families.push((name, err, candidate));
        }
    }
    families.sort_by(|a, b| a.1.total_cmp(&b.1));
    if families.len() > 1 && (f64::from(families[1].1) - f64::from(families[0].1)) < 0.04 {
        return None;
    }
    families.first().map(|(_, _, m)| (*m).clone())
}

#[derive(Default)]
pub struct OriginalMatcher {
    signatures: Mutex<HashMap<(PathBuf, SystemTime), Option<Arc<Sample>>>>,
    aligned: Mutex<VecDeque<Aligned>>,
}

// A verified high-resolution page must survive another cache download
// between reading the frame and retaining the original for this ticket.
struct Aligned {
    digest: [u8; 32],
    root: PathBuf,
    file: PathBuf,
    modified: SystemTime,
    checked: DateTime<Local>,
}

fn tile_key(thumb: &RgbImage) -> [u8; 32] {
    Sha256::new()
        .chain_update(thumb.width().to_le_bytes())
        .chain_update(thumb.as_raw())
        .finalize()
        .into()
}

impl OriginalMatcher {
    fn sample(&self, path: &Path, stamp: SystemTime) -> Option<Arc<Sample>> {
        let key = (path.to_owned(), stamp);
        if let Some(sample) = self
            .signatures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return sample.clone();
        }
        let sample = load(path).ok().map(|image| {
            Arc::new(Sample {
                coarse: signature(&image, (24, 32)),
                fine: signature(&image, (80, 80)),
                line: if 2 * image.width() >= 5 * image.height() {
                    signature(&image, STRIP_LINE)
                } else {
                    Vec::new()
                },
                ratio: aspect(&image),
                edge: image.width().max(image.height()),
            })
        });
        self.signatures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, sample.clone());
        sample
    }

    pub fn find_original(
        &self,
        thumb: &RgbImage,
        root: &Path,
        now: DateTime<Local>,
        hours: i64,
    ) -> Option<PathBuf> {
        let cutoff: SystemTime = (now - TimeDelta::hours(hours)).into();
        {
            let mut pins = self.aligned.lock().unwrap_or_else(|e| e.into_inner());
            pins.retain(|p| (0..180).contains(&(now - p.checked).num_seconds()));
            if !pins.is_empty() {
                let key = tile_key(thumb);
                if let Some(p) = pins
                    .iter()
                    .find(|p| p.root == root && p.digest == key && p.modified >= cutoff)
                    && fs::metadata(&p.file).and_then(|m| m.modified()).ok() == Some(p.modified)
                {
                    return Some(p.file.clone());
                }
            }
        }
        let target = signature(thumb, (24, 32));
        let ratio = aspect(thumb);
        self.signatures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(_, stamp), _| *stamp >= cutoff);
        let mut matches = Vec::new();
        for dir in cache_dirs(root, now, hours) {
            let Ok(files) = fs::read_dir(dir) else {
                continue;
            };
            for f in files.flatten() {
                let path = f.path();
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                let Ok(stamp) = meta.modified() else { continue };
                if !meta.is_file() || stamp < cutoff || meta.len() <= 2000 {
                    continue;
                }
                let Some(sample) = self.sample(&path, stamp) else {
                    continue;
                };
                if (sample.ratio - ratio).abs() <= 0.08 * ratio {
                    matches.push(Match {
                        path,
                        distance: f64::from(distance(&target, &sample.coarse)),
                        edge: sample.edge,
                        size: meta.len(),
                        stamp,
                        sample,
                    });
                }
            }
        }
        // Two strips of the same layout are nearly alike on the square grids below, which
        // would pick either. What tells them apart is where the ink lies along the line.
        if strip(thumb) {
            let line = signature(thumb, STRIP_LINE);
            let near: Vec<_> = matches
                .iter()
                .filter(|m| !m.sample.line.is_empty())
                .map(|m| (m, distance(&line, &m.sample.line)))
                .filter(|(_, d)| *d <= STRIP_LINE_LIMIT)
                .collect();
            if let Some(closest) = near.iter().map(|(_, d)| *d).min_by(f32::total_cmp) {
                return near
                    .into_iter()
                    .filter(|(_, d)| *d <= closest + FINE_MARGIN)
                    .map(|(m, _)| m)
                    .reduce(|a, b| if quality_order(b, a).is_gt() { b } else { a })
                    .map(|m| m.path.clone());
            }
        }
        let nearest = matches.iter().map(|m| m.distance).min_by(f64::total_cmp)?;
        if nearest > 0.45 {
            return None;
        }
        let fine = signature(thumb, (80, 80));
        let candidates: Vec<_> = matches
            .iter()
            .filter(|m| m.distance <= nearest + 0.12)
            .map(|m| (m, distance(&fine, &m.sample.fine)))
            .collect();
        let closest = candidates.iter().map(|(_, d)| *d).min_by(f32::total_cmp)?;
        let best = candidates
            .into_iter()
            .filter(|(_, d)| *d <= closest + FINE_MARGIN)
            .map(|(m, _)| m)
            .reduce(|a, b| if quality_order(b, a).is_gt() { b } else { a })?;
        let mut best =
            sharper(&fine, thumb, best, &matches, nearest).unwrap_or_else(|| best.clone());
        let stem = family(&best.path);
        let family_limit = distance(&fine, &best.sample.fine) + FINE_MARGIN;
        if let Some(siblings) = best.path.parent().and_then(|p| fs::read_dir(p).ok()) {
            for sibling in siblings.flatten() {
                let path = sibling.path();
                if path == best.path || family(&path) != stem {
                    continue;
                }
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                let Ok(stamp) = meta.modified() else { continue };
                let Some(sample) = self.sample(&path, stamp) else {
                    continue;
                };
                if (sample.edge, meta.len()) > (best.edge, best.size)
                    && (sample.ratio - ratio).abs() <= 0.08 * ratio
                    && f64::from(distance(&sample.coarse, &target)) <= (nearest + 0.12).min(0.45)
                    && distance(&fine, &sample.fine) <= family_limit
                {
                    best.path = path;
                    best.edge = sample.edge;
                    best.size = meta.len();
                }
            }
        }
        Some(best.path)
    }

    pub fn matches_cached_photo(
        &self,
        thumb: &RgbImage,
        root: &Path,
        now: DateTime<Local>,
        hours: i64,
    ) -> bool {
        let Some(path) = self.find_original(thumb, root, now, hours) else {
            return false;
        };
        let Ok(stamp) = fs::metadata(&path).and_then(|m| m.modified()) else {
            return false;
        };
        // The search already decoded this original and indexed both signatures.
        let Some(original) = self.sample(&path, stamp) else {
            return false;
        };
        let ratio_error = (original.ratio / aspect(thumb) - 1.0).abs();
        if ratio_error > 0.08 {
            return false;
        }
        let fine = distance(&original.fine, &signature(thumb, (80, 80)));
        if fine <= 0.30 {
            return true;
        }
        let (w, h) = thumb.dimensions();
        // A wide strip holding a line or two of print is all thin strokes. Scaled by another
        // program and squeezed onto the square grid, its preview differs from its original by
        // more than that limit. Compare a strip by where its ink lies along the line, and on a
        // grid of its own shape. On saved chat frames a strip and its original measured 0.16 and
        // 0.25; text bubbles against cached strips, and against each other unless they shared
        // most of a sentence, measured 0.5 or more on the first.
        if strip(thumb) {
            let grid = (
                STRIP_GRID,
                ((STRIP_GRID as f64 / aspect(thumb)).round() as usize).max(4),
            );
            // The original is decoded again only for a tile that already passed along the line.
            return ratio_error <= 0.05
                && !original.line.is_empty()
                && distance(&original.line, &signature(thumb, STRIP_LINE)) <= STRIP_LINE_LIMIT
                && load(&path).is_ok_and(|image| {
                    distance(&signature(thumb, grid), &signature(&image, grid)) <= STRIP_LIMIT
                });
        }
        // A rounded preview can include a one-pixel edge. Retry only the same
        // high-resolution candidate, with close geometry and a strong coarse
        // match. Both signatures must improve, under the original fine limit.
        if w.min(h) < 80 || original.edge < SMALL_EDGE || ratio_error > 0.01 || fine > 0.40 {
            return false;
        }
        let coarse = distance(&original.coarse, &signature(thumb, (24, 32)));
        let aligned = coarse <= 0.16
            && [
                (0, 1, w, h - 1),
                (0, 0, w, h - 1),
                (1, 0, w - 1, h),
                (0, 0, w - 1, h),
            ]
            .into_iter()
            .any(|(x, y, width, height)| {
                let aligned = image::imageops::crop_imm(thumb, x, y, width, height).to_image();
                distance(&original.coarse, &signature(&aligned, (24, 32))) < coarse
                    && distance(&original.fine, &signature(&aligned, (80, 80)))
                        <= 0.30_f32.min(fine - FINE_MARGIN)
            });
        if aligned {
            let mut pins = self.aligned.lock().unwrap_or_else(|e| e.into_inner());
            let digest = tile_key(thumb);
            pins.retain(|p| p.root != root || p.digest != digest);
            pins.push_front(Aligned {
                digest,
                root: root.to_owned(),
                file: path,
                modified: stamp,
                checked: now,
            });
            pins.truncate(16);
        }
        aligned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::photos::{jpeg_bytes, thumbnail};
    use image::Rgb;

    fn screenshot(variant: u32) -> RgbImage {
        RgbImage::from_fn(480, 1040, |x, y| {
            let row = y / 24;
            let indent = 24 + (row % 3) * 8;
            let ink = y > 128
                && y < 960
                && (2..10).contains(&(y % 24))
                && (indent..448 - row % 5 * 12).contains(&x)
                && (x + variant * (row % 3 == 0) as u32 * (7 + row % 11)) % 35 < 23;
            Rgb(if y < 90 {
                [90, 122, 160]
            } else if ink {
                [40; 3]
            } else {
                [248; 3]
            })
        })
    }

    #[test]
    fn fs_vision_042_one_pixel_photo_border_keeps_the_matching_printed_page() {
        let root = tempfile::tempdir().unwrap();
        let now = Local::now();
        let dir = root
            .path()
            .join("test/Cache/Image")
            .join(now.format("%Y-%m").to_string());
        fs::create_dir_all(&dir).unwrap();
        let page = |gap| {
            RgbImage::from_fn(900, 1436, |x, y| {
                let row = y / gap;
                let ink = y > 56
                    && y < 1386
                    && y % gap < gap / 3
                    && x > 32 + (row % 5) * 5
                    && x < 850 - (row % 4) * 50
                    && (x + row * 7) % 19 < 11;
                Rgb(if ink { [45; 3] } else { [250; 3] })
            })
        };
        let original = page(31);
        let preview = RgbImage::from_raw(
            128,
            204,
            crate::photos::resize_pixels(original.as_raw(), 900, 1436, 3, 128, 204),
        )
        .unwrap();
        let mut thumb = RgbImage::from_pixel(128, 205, Rgb([247; 3]));
        image::imageops::replace(&mut thumb, &preview, 0, 1);
        let raw = distance(
            &signature(&thumb, (80, 80)),
            &signature(&original, (80, 80)),
        );
        assert!(raw > 0.30, "unaligned distance {raw}");
        let matcher = OriginalMatcher::default();
        page(24).save(dir.join("other.png")).unwrap();
        assert!(!matcher.matches_cached_photo(&thumb, root.path(), now, 72));
        let expected = dir.join("second.png");
        original.save(&expected).unwrap();
        assert_eq!(
            matcher.find_original(&thumb, root.path(), now, 72),
            Some(expected.clone())
        );
        assert!(matcher.matches_cached_photo(&thumb, root.path(), now, 72));
        let late = dir.join("late.png");
        thumb.save(&late).unwrap();
        assert_eq!(
            OriginalMatcher::default().find_original(&thumb, root.path(), now, 72),
            Some(late.clone())
        );
        assert_eq!(
            matcher.find_original(&thumb, root.path(), now, 72),
            Some(expected)
        );
        assert_eq!(
            matcher.find_original(&thumb, root.path(), now + TimeDelta::minutes(4), 72),
            Some(late)
        );
        let mut wrong = thumb.clone();
        for (x, y, p) in wrong.enumerate_pixels_mut() {
            if y > 75 && y < 120 && x < 95 {
                *p = Rgb([30; 3]);
            }
        }
        assert!(!matcher.matches_cached_photo(&wrong, root.path(), now, 72));
    }

    #[test]
    fn fs_vision_086_a_one_line_strip_matches_its_original() {
        let root = tempfile::tempdir().unwrap();
        let now = Local::now();
        let dir = root
            .path()
            .join("test/Cache/Image")
            .join(now.format("%Y-%m").to_string());
        fs::create_dir_all(&dir).unwrap();
        // A screenshot of one printed line on grey paper: words of uneven width, each letter
        // a stem with thin bars at its own heights.
        let strip = |seed: u32| {
            let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(12_345);
            let mut next = |m: u32| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 16) % m
            };
            let mut ink = RgbImage::from_pixel(1080, 182, Rgb([211, 210, 206]));
            let mut x = 40;
            while x < 1000 {
                let word = x + 40 + next(90);
                while x < word {
                    let width = 9 + next(8);
                    let bars = [72 + next(12), 86 + next(12), 100 + next(10)];
                    for py in 70..112 {
                        for px in x..x + width {
                            if px < x + 3 || bars.iter().any(|b| (*b..*b + 3).contains(&py)) {
                                ink.put_pixel(px, py, Rgb([38; 3]));
                            }
                        }
                    }
                    x += width + 4;
                }
                x += 16 + next(20);
            }
            ink
        };
        let original = strip(0);
        // The chat shows it 301 by 51: scaled by another program that keeps only some rows,
        // and cut two pixels lower.
        let shown = |image: &RgbImage| {
            let narrow = image::imageops::resize(image, 301, 182, image::imageops::FilterType::Triangle);
            RgbImage::from_fn(301, 51, |x, y| *narrow.get_pixel(x, (y * 182 / 51 + 7).min(181)))
        };
        let preview = shown(&original);
        let apart = |other: &RgbImage, size| distance(&signature(&preview, size), &signature(other, size));
        // The square grid alone turns its own original down, and would take another strip of
        // the same layout on the grid of its shape.
        assert!(apart(&original, (80, 80)) > 0.30 && apart(&original, (24, 32)) <= 0.45);
        assert!(apart(&strip(1), (96, 16)) <= STRIP_LIMIT && apart(&strip(1), STRIP_LINE) > 0.5);
        strip(1).save(dir.join("other.png")).unwrap();
        let matcher = OriginalMatcher::default();
        assert!(!matcher.matches_cached_photo(&preview, root.path(), now, 72));
        let own = dir.join("strip.png");
        original.save(&own).unwrap();
        assert!(matcher.matches_cached_photo(&preview, root.path(), now, 72));
        // With both strips cached it is its own original that is fetched.
        assert_eq!(matcher.find_original(&preview, root.path(), now, 72), Some(own));
        // A bubble of the same shape holding other words is still not a picture.
        let bubble = shown(&strip(2));
        assert!(!matcher.matches_cached_photo(&bubble, root.path(), now, 72));
    }

    #[test]
    fn fs_vision_031_screenshot_original() {
        let root = tempfile::tempdir().unwrap();
        let now = Local::now();
        let dir = root
            .path()
            .join("test/Cache/Image")
            .join(now.format("%Y-%m").to_string());
        fs::create_dir_all(&dir).unwrap();
        let page = screenshot(0);
        let thumb = thumbnail(&page, 256);
        let original = dir.join("page.jpg");
        let preview = dir.join("preview.bmp");
        let other = dir.join("other.bmp");
        fs::write(&original, jpeg_bytes(&page, 84, true).unwrap()).unwrap();
        screenshot(1).save(&other).unwrap();
        assert!(fs::metadata(&other).unwrap().len() > fs::metadata(&original).unwrap().len());
        let error = |path: &Path, size| {
            distance(
                &signature(&thumb, size),
                &signature(&load(path).unwrap(), size),
            )
        };
        let a = error(&original, (80, 80));
        let b = error(&other, (80, 80));
        assert!(error(&other, (24, 32)) <= error(&original, (24, 32)) + 0.12);
        assert!(
            a <= FINE_MARGIN && b > a + FINE_MARGIN,
            "original={a}, other={b}"
        );
        let matcher = OriginalMatcher::default();
        let find = || matcher.find_original(&thumb, root.path(), now, 72);
        assert_eq!(find(), Some(original.clone()));
        thumb.save(&preview).unwrap();
        assert_eq!(find(), Some(original.clone()));
        fs::remove_file(&other).unwrap();
        let sibling = dir.join("page(1).bmp");
        screenshot(1).save(&sibling).unwrap();
        assert_eq!(find(), Some(original.clone()));
        fs::remove_file(&sibling).unwrap();
        page.save(&sibling).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&sibling)
            .unwrap()
            .set_modified((now - TimeDelta::hours(80)).into())
            .unwrap();
        assert_eq!(find(), Some(sibling.clone()));
        fs::remove_file(&sibling).unwrap();
        let small = thumbnail(&page, 124);
        let d = distance(&signature(&small, (80, 80)), &signature(&page, (80, 80)));
        assert!(d > 0.16 && d < 0.30, "sharper distance={d}");
        let tiny = dir.join("small.bmp");
        small.save(&tiny).unwrap();
        fs::remove_file(&preview).unwrap();
        assert_eq!(
            matcher.find_original(&small, root.path(), now, 72),
            Some(original.clone())
        );
        fs::remove_file(&original).unwrap();
        assert_eq!(
            matcher.find_original(&small, root.path(), now, 72),
            Some(tiny.clone())
        );
        fs::remove_file(tiny).unwrap();
        let compact = dir.join("compact.jpg");
        fs::write(
            &compact,
            jpeg_bytes(&thumbnail(&page, 780), 84, true).unwrap(),
        )
        .unwrap();
        screenshot(1).save(&other).unwrap();
        assert_eq!(find(), Some(compact));
    }
}
