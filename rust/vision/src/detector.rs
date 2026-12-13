use crate::{
    ocr::{Recognizer, environment, native_session, resize_rgb},
    photos::PhotoResult,
};
use blake2::{Blake2b, Digest, digest::consts::U16};
use geo_clipper::{ClipperInt, EndType, JoinType};
use geo_types::{Coord, LineString, Polygon};
use image::{Rgb, RgbImage, imageops};
use ort::{session::Session, value::Tensor};
use std::collections::VecDeque;
use std::path::Path;

pub type Quad = [[f32; 2]; 4];
pub type Row = ([i32; 4], String, f64);
pub struct Regions {
    pub quads: Vec<Quad>,
    pub crops: Vec<RgbImage>,
    rx: f32,
    ry: f32,
    top: u32,
}
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Candidate {
    xy: [f32; 8],
    short_side: f32,
    score: f64,
}

unsafe extern "C" {
    fn aa_candidates(
        values: *const f32,
        w: i32,
        h: i32,
        threshold: f32,
        out: *mut Candidate,
        capacity: i32,
    ) -> i32;
    fn aa_min_rect(points: *const i32, len: i32, output: *mut f32, edge: *mut f32) -> bool;
    fn aa_rectify(
        src: *const u8,
        w: i32,
        h: i32,
        points: *const f32,
        dst: *mut u8,
        dw: i32,
        dh: i32,
    ) -> bool;
}

fn ordered(mut p: Quad, equal_swaps: bool) -> Quad {
    p.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let swap = |a: f32, b: f32| if equal_swaps { a >= b } else { a > b };
    if swap(p[0][1], p[1][1]) {
        p.swap(0, 1);
    }
    if swap(p[2][1], p[3][1]) {
        p.swap(2, 3);
    }
    [p[0], p[2], p[3], p[1]]
}

fn qfrom(v: [f32; 8]) -> Quad {
    std::array::from_fn(|i| [v[2 * i], v[2 * i + 1]])
}
fn norm(a: [f32; 2], b: [f32; 2]) -> f32 {
    let (x, y) = (a[0] - b[0], a[1] - b[1]);
    (x * x + y * y).sqrt()
}

fn expand(points: Quad, ratio: f64) -> PhotoResult<Option<Quad>> {
    let mut double_area = 0.0;
    let mut perimeter = 0.0;
    let mut path = Vec::with_capacity(4);
    for n in 0..4 {
        let p = points[n].map(f64::from);
        let q = points[(n + 1) % 4].map(f64::from);
        double_area += p[0] * q[1] - p[1] * q[0];
        perimeter += (p[0] - q[0]).hypot(p[1] - q[1]);
        path.push(Coord {
            x: p[0] as i64,
            y: p[1] as i64,
        });
    }
    if perimeter == 0.0 {
        return Ok(None);
    }
    let polygon = Polygon::new(LineString(path), vec![]);
    let expanded = polygon.offset(
        double_area.abs() * 0.5 * ratio / perimeter,
        JoinType::Round(0.25),
        EndType::ClosedPolygon,
    );
    let coords: Vec<[i32; 2]> = expanded
        .0
        .iter()
        .flat_map(|p| p.exterior().0.iter().map(|p| [p.x as i32, p.y as i32]))
        .collect();
    if coords.is_empty() {
        return Ok(None);
    }
    let mut box_xy = [0.0; 8];
    let mut edge = 0.0;
    // SAFETY: input comprises len pairs of i32; output is eight f32 values.
    if !unsafe {
        aa_min_rect(
            coords.as_ptr().cast(),
            coords.len().try_into()?,
            box_xy.as_mut_ptr(),
            &mut edge,
        )
    } {
        return Err("OpenCV rectangle fit failed".into());
    }
    Ok((edge >= 5.0).then(|| ordered(qfrom(box_xy), true)))
}

fn rectified(image: &RgbImage, q: Quad) -> PhotoResult<RgbImage> {
    let w = norm(q[0], q[1]).max(norm(q[2], q[3])) as u32;
    let h = norm(q[0], q[3]).max(norm(q[1], q[2])) as u32;
    let mut out = RgbImage::new(w, h);
    // SAFETY: input and output are distinct packed RGB images and q contains four x/y pairs.
    if !unsafe {
        aa_rectify(
            image.as_ptr(),
            image.width().try_into()?,
            image.height().try_into()?,
            q.as_ptr().cast(),
            out.as_mut_ptr(),
            w.try_into()?,
            h.try_into()?,
        )
    } {
        return Err("OpenCV region crop failed".into());
    }
    Ok(if f64::from(h) >= 1.5 * f64::from(w) {
        imageops::rotate270(&out)
    } else {
        out
    })
}

fn pad_right(image: &RgbImage) -> RgbImage {
    let (w, h) = image.dimensions();
    if h <= 8 * w {
        return image.clone();
    }
    let mut last = [0; 3];
    for c in 0..3 {
        let mut edge: Vec<_> = (0..h).map(|y| image.get_pixel(w - 1, y)[c]).collect();
        edge.sort_unstable();
        last[c] =
            ((u16::from(edge[(edge.len() - 1) / 2]) + u16::from(edge[edge.len() / 2])) / 2) as u8;
    }
    let mut out = RgbImage::from_pixel(h.div_ceil(8), h, Rgb(last));
    imageops::replace(&mut out, image, 0, 0);
    out
}

fn padded_page(image: &RgbImage) -> PhotoResult<(RgbImage, f32, f32, u32)> {
    let mut p = pad_right(image);
    let (mut rx, mut ry) = (1.0, 1.0);
    for upper in [true, false] {
        let (w, h) = p.dimensions();
        let scale = if upper && w.max(h) > 2000 {
            2000.0 / f64::from(w.max(h))
        } else if !upper && w.min(h) < 30 {
            30.0 / f64::from(w.min(h))
        } else {
            continue;
        };
        let dw = dimension(w, scale);
        let dh = dimension(h, scale);
        p = resize_rgb(&p, dw, dh)?;
        rx = (f64::from(w) / dw as f64) as f32;
        ry = (f64::from(h) / dh as f64) as f32;
    }
    let (w, h) = p.dimensions();
    let top = if h <= 30 || f64::from(w) / f64::from(h) > 8.0 {
        (2 * (w / 8).max(30)).abs_diff(h) / 2
    } else {
        0
    };
    if top > 0 {
        let mut block = RgbImage::new(w, h + top * 2);
        imageops::replace(&mut block, &p, 0, i64::from(top));
        p = block;
    }
    Ok((p, rx, ry, top))
}

fn dimension(size: u32, ratio: f64) -> usize {
    (((f64::from(size) * ratio).trunc() / 32.0).round_ties_even() * 32.0) as usize
}

/// The default pass rejected these boxes, so a reading must be clearly legible to count.
const GAP_CONFIDENCE: f64 = 0.8;

fn bounds(q: Quad, rx: f32, ry: f32, top: u32, image: &RgbImage) -> [i32; 4] {
    let x = q.map(|p| (p[0] * rx).clamp(0.0, (image.width() - 1) as f32) as i32);
    let y = q.map(|p| ((p[1] - top as f32) * ry).clamp(0.0, image.height() as f32) as i32);
    [
        *x.iter().min().unwrap(),
        *y.iter().min().unwrap(),
        *x.iter().max().unwrap(),
        *y.iter().max().unwrap(),
    ]
}

/// Whether found boxes cover the target. Only found boxes on the same text line count,
/// meaning their centres lie within half the shorter height, and they
/// must span at least half the width. Words split from a found line stay covered, while a
/// line grazed by the tall boxes of skewed neighbours or by a margin note does not.
fn covered(found: &[[i32; 4]], b: &[i32; 4]) -> bool {
    if b[2] <= b[0] || b[3] <= b[1] {
        return false;
    }
    let middle = |b: &[i32; 4]| b[1] + b[3];
    let mut spans = found
        .iter()
        .filter(|f| (middle(b) - middle(f)).abs() < (b[3] - b[1]).min(f[3] - f[1]))
        .filter_map(|f| {
            let (l, r) = (b[0].max(f[0]), b[2].min(f[2]));
            (l < r).then_some((l, r))
        })
        .collect::<Vec<_>>();
    spans.sort_unstable();
    let mut spanned = 0;
    let mut end = b[0];
    for (l, r) in spans {
        // Overlapping default boxes must not count the same stretch of print twice.
        spanned += (r - l.max(end)).max(0);
        end = end.max(r);
    }
    2 * spanned >= b[2] - b[0]
}

/// Indexes of valid boxes not covered by any combination of found boxes.
fn uncovered(found: &[[i32; 4]], boxes: &[[i32; 4]]) -> Vec<usize> {
    boxes
        .iter()
        .enumerate()
        .filter(|(_, b)| b[2] > b[0] && b[3] > b[1] && !covered(found, b))
        .map(|(i, _)| i)
        .collect()
}

/// Merge default rows with tight readings of the boxes clear rows left uncovered. Tight
/// readings must be clear. A weak default row gives way when clear readings cover it;
/// otherwise it stays and the readings inside it are dropped, so no text appears twice.
fn combine(rows: Vec<Row>, extra: Vec<Row>) -> Vec<Row> {
    let mut extra = extra
        .into_iter()
        .filter(|r| !r.1.trim().is_empty() && r.2 >= GAP_CONFIDENCE)
        .collect::<Vec<_>>();
    // A supplement discarded as part of a retained weak row cannot also justify deleting
    // another weak row. Resolve the retained rows against the actual remaining supplements
    // until no more supplements are removed, independently of the input row order.
    let read = loop {
        let read = extra.iter().map(|r| r.0).collect::<Vec<_>>();
        let retained = rows
            .iter()
            .filter(|r| r.2 < GAP_CONFIDENCE && !covered(&read, &r.0))
            .map(|r| r.0)
            .collect::<Vec<_>>();
        let before = extra.len();
        extra.retain(|e| !retained.iter().any(|b| covered(&[*b], &e.0)));
        if extra.len() == before {
            break read;
        }
    };
    let mut kept = rows;
    kept.retain(|r| r.2 >= GAP_CONFIDENCE || !covered(&read, &r.0));
    kept.extend(extra);
    kept
}

fn finish_page_rows(rows: Vec<Row>, supplement: PhotoResult<Vec<Row>>) -> Vec<Row> {
    match supplement {
        Ok(extra) => combine(rows, extra),
        Err(e) => {
            eprintln!("整页 OCR 补读失败，保留默认识别结果：{e}");
            rows
        }
    }
}

#[derive(PartialEq)]
struct Key(u32, u32, [u8; 16], bool, bool);
pub struct PageOcr {
    detector: Session,
    recognizer: Recognizer,
    cache: VecDeque<(Key, Vec<Row>)>,
}
impl PageOcr {
    pub fn open(runtime: &Path, models: &Path) -> PhotoResult<Self> {
        let env = environment(runtime)?;
        Ok(Self {
            detector: native_session(&env, &models.join("PP-OCRv6_det_small.onnx"))?,
            recognizer: Recognizer::with_environment(&env, models)?,
            cache: VecDeque::new(),
        })
    }

    fn detect(&mut self, image: &RgbImage, tight: bool) -> PhotoResult<Vec<Quad>> {
        let (w, h) = image.dimensions();
        let scale = (736.0 / f64::from(w.min(h))).max(1.0);
        let (dw, dh) = (dimension(w, scale), dimension(h, scale));
        let resized = resize_rgb(image, dw, dh)?;
        let pixels = dw * dh;
        let mut input = vec![0.0; 3 * pixels];
        for (i, p) in resized.pixels().enumerate() {
            for c in 0..3 {
                input[c * pixels + i] =
                    ((f64::from(f32::from(p[c]) * (1f32 / 255.0)) - 0.5) / 0.5) as f32;
            }
        }
        let tensor = Tensor::from_array(([1, 3, dh, dw], input))?;
        let out = self.detector.run(ort::inputs![tensor])?;
        let (shape, scores) = out[0].try_extract_tensor::<f32>()?;
        if shape.len() != 4 || shape[0] != 1 || shape[1] != 1 {
            return Err("unexpected detector output".into());
        }
        let (mw, mh) = (i32::try_from(shape[3])?, i32::try_from(shape[2])?);
        let mut raw = vec![Candidate::default(); 1000];
        // SAFETY: output has capacity for 1000 Candidate values and scores contains a full 1x1xHxW tensor.
        let count = unsafe { aa_candidates(scores.as_ptr(), mw, mh, 0.3, raw.as_mut_ptr(), 1000) };
        if count < 0 {
            return Err("OpenCV contours failed".into());
        }
        let mut boxes = Vec::new();
        for candidate in &raw[..count as usize] {
            if candidate.short_side < 3.0 || candidate.score < if tight { 0.25 } else { 0.5 } {
                continue;
            }
            let Some(mut quad) = expand(
                ordered(qfrom(candidate.xy), true),
                if tight { 0.45 } else { 1.6 },
            )?
            else {
                continue;
            };
            for p in &mut quad {
                p[0] = (p[0] / mw as f32 * w as f32)
                    .round_ties_even()
                    .clamp(0.0, w as f32);
                p[1] = (p[1] / mh as f32 * h as f32)
                    .round_ties_even()
                    .clamp(0.0, h as f32);
            }
            let mut q = ordered(quad, false);
            for p in &mut q {
                p[0] = p[0].min((w - 1) as f32);
                p[1] = p[1].min((h - 1) as f32);
            }
            if norm(q[0], q[1]) as i32 > 3 && norm(q[0], q[3]) as i32 > 3 {
                boxes.push(q);
            }
        }
        boxes.sort_by(|a, b| a[0][1].total_cmp(&b[0][1]));
        let mut start = 0;
        for i in 1..=boxes.len() {
            if i == boxes.len() || boxes[i][0][1] - boxes[i - 1][0][1] >= 10.0 {
                boxes[start..i].sort_by(|a, b| a[0][0].total_cmp(&b[0][0]));
                start = i;
            }
        }
        Ok(boxes)
    }

    pub fn regions(&mut self, image: &RgbImage, tight: bool) -> PhotoResult<Regions> {
        if image.is_empty() {
            return Err("empty OCR image".into());
        }
        let (page, rx, ry, top) = padded_page(image)?;
        let quads = self.detect(&page, tight)?;
        let crops = quads
            .iter()
            .map(|&q| rectified(&page, q))
            .collect::<PhotoResult<Vec<_>>>()?;
        Ok(Regions {
            quads,
            crops,
            rx,
            ry,
            top,
        })
    }

    fn read_rows(&mut self, image: &RgbImage, upright: bool, tight: bool) -> PhotoResult<Vec<Row>> {
        let Regions {
            quads,
            mut crops,
            rx,
            ry,
            top,
        } = self.regions(image, tight)?;
        let readings = self.recognizer.recognize(&mut crops, !upright)?;
        let mut result = Vec::new();
        for (q, (text, conf)) in quads.into_iter().zip(readings) {
            if text.trim().is_empty() || conf < 0.5 {
                continue;
            }
            result.push((bounds(q, rx, ry, top, image), text, conf));
        }
        Ok(result)
    }

    /// Rows of an upright worksheet page. Light or skewed print can score between the
    /// tight and default box thresholds, so printed lines vanish from the default pass or
    /// come back as weak readings that lose blank numbers. Clearly read default rows stay;
    /// the tight boxes they do not cover are read and fill the gaps.
    pub fn page_rows(&mut self, image: &RgbImage) -> PhotoResult<Vec<Row>> {
        let rows = self.rows(image, true, false)?;
        let extra = self.page_supplement(image, &rows);
        Ok(finish_page_rows(rows, extra))
    }

    fn page_supplement(&mut self, image: &RgbImage, rows: &[Row]) -> PhotoResult<Vec<Row>> {
        let (page, rx, ry, top) = padded_page(image)?;
        let quads = self.detect(&page, true)?;
        let clear = rows
            .iter()
            .filter(|r| r.2 >= GAP_CONFIDENCE)
            .map(|r| r.0)
            .collect::<Vec<_>>();
        let boxes = quads
            .iter()
            .map(|&q| bounds(q, rx, ry, top, image))
            .collect::<Vec<_>>();
        let missing = uncovered(&clear, &boxes);
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        // Only rectify the gaps; cropping all the already covered regions is wasted work.
        let mut picked = missing
            .iter()
            .map(|&i| rectified(&page, quads[i]))
            .collect::<PhotoResult<Vec<_>>>()?;
        let readings = self.recognizer.recognize(&mut picked, false)?;
        let extra = missing
            .into_iter()
            .zip(readings)
            .map(|(i, (text, conf))| (boxes[i], text, conf))
            .collect();
        Ok(extra)
    }

    pub(crate) fn isolated_text(&mut self, image: RgbImage) -> PhotoResult<Option<String>> {
        let mut crops = [image];
        let readings = self.recognizer.recognize(&mut crops, false)?;
        Ok(readings
            .into_iter()
            .next()
            .filter(|(_, confidence)| *confidence >= 0.60)
            .map(|(text, _)| text))
    }

    pub(crate) fn isolated_readings(
        &mut self,
        crops: &mut [RgbImage],
    ) -> PhotoResult<Vec<(String, f64)>> {
        self.recognizer.recognize(crops, false)
    }

    pub fn rows(&mut self, image: &RgbImage, upright: bool, tight: bool) -> PhotoResult<Vec<Row>> {
        let key = Key(
            image.width(),
            image.height(),
            Blake2b::<U16>::digest(image.as_raw()).into(),
            upright,
            tight,
        );
        if let Some(i) = self.cache.iter().position(|(k, _)| *k == key) {
            let entry = self.cache.remove(i).unwrap();
            let rows = entry.1.clone();
            self.cache.push_back(entry);
            return Ok(rows);
        }
        let rows = self.read_rows(image, upright, tight).or_else(|_| {
            std::thread::sleep(std::time::Duration::from_secs(1));
            self.read_rows(image, upright, tight)
        })?;
        if self.cache.len() >= 256 {
            self.cache.pop_front();
        }
        self.cache.push_back((key, rows.clone()));
        Ok(rows)
    }

    pub(crate) fn turn(p: &RgbImage, angle: u16) -> RgbImage {
        match angle {
            90 => imageops::rotate270(p),
            270 => imageops::rotate90(p),
            180 => imageops::rotate180(p),
            _ => p.clone(),
        }
    }
    pub fn orientation(&mut self, image: &RgbImage) -> PhotoResult<u16> {
        let small = crate::photos::thumbnail(image, 1000);
        let (mut selected, mut best) = (0, 0);
        for angle in [0, 90, 270, 180] {
            let score: usize = self
                .rows(&Self::turn(&small, angle), true, false)?
                .iter()
                .filter(|(b, _, s)| *s > 0.8 && b[2] - b[0] >= b[3] - b[1])
                .map(|(_, t, _)| t.chars().count())
                .sum();
            if score > best {
                selected = angle;
                best = score;
            }
        }
        Ok(selected)
    }
    pub fn upright(&mut self, image: &RgbImage) -> PhotoResult<(u16, RgbImage)> {
        let selected = self.orientation(image)?;
        Ok((selected, Self::turn(image, selected)))
    }
}

#[cfg(test)]
mod tests {
    use super::uncovered;

    #[test]
    fn fs_vision_009_faint_printed_lines_fill_only_uncovered_page_gaps() {
        // Default rows of a sideways, skewed worksheet photo: heading, margin answers and
        // the lines below a faint paragraph. The paragraph itself produced no default box.
        let found = [
            [329, 20, 969, 80],
            [1000, 30, 1131, 73],
            [1002, 87, 1084, 123],
            [1028, 106, 1106, 132],
            [201, 211, 453, 255],
            [233, 231, 1112, 291],
            [183, 340, 1046, 408],
            // Tilted neighbours whose tall boxes surround the line holding blank 58.
            [168, 275, 286, 306],
            [191, 315, 668, 364],
            [696, 301, 756, 330],
            [660, 313, 1078, 350],
        ];
        let tight = [
            [340, 31, 957, 69],
            [255, 62, 1089, 111],
            [216, 96, 1009, 148],
            [212, 131, 1037, 180],
            [209, 167, 1053, 216],
            [208, 217, 447, 249],
            [243, 242, 1103, 281],
            [1008, 94, 1078, 117],
            [194, 351, 600, 397],
            [610, 351, 1035, 397],
            [0, 0, 0, 0],
            [199, 277, 1005, 322],
        ];
        assert_eq!(uncovered(&found, &tight), [1, 2, 3, 4, 11]);
        assert_eq!(uncovered(&[], &tight[..2]), [0, 1]);
        assert!(uncovered(&found, &[]).is_empty());
    }

    #[test]
    fn fs_vision_009_clear_tight_readings_replace_weak_rows_without_duplicates() {
        let row = |b: [i32; 4], t: &str, c: f64| (b, t.to_owned(), c);
        let rows = vec![
            row([329, 20, 969, 80], "heading", 0.99),
            row([187, 265, 1017, 334], "esh (fresh) of the meat", 0.69),
            row([1021, 316, 1179, 371], "aer are added", 0.69),
            row([600, 600, 900, 640], "faint line", 0.6),
        ];
        let extra = vec![
            row([255, 62, 1089, 111], "one of the 56", 0.98),
            row([199, 277, 1005, 322], "58 (fresh) of the meat", 0.99),
            row([1030, 325, 1170, 361], "er are added", 0.97),
            row([210, 700, 500, 730], "noise", 0.6),
            row([620, 605, 700, 630], "part", 0.95),
            row([210, 760, 500, 790], " ", 0.99),
        ];
        let texts = super::combine(rows, extra)
            .into_iter()
            .map(|r| r.1)
            .collect::<Vec<_>>();
        assert_eq!(
            texts,
            [
                "heading",
                "faint line",
                "one of the 56",
                "58 (fresh) of the meat",
                "er are added"
            ]
        );
    }

    #[test]
    fn fs_vision_009_overlap_does_not_double_count_covered_width() {
        let found = [[5, 0, 35, 20], [10, 0, 40, 20]];
        assert_eq!(uncovered(&found, &[[0, 0, 100, 20]]), [0]);
    }

    #[test]
    fn fs_vision_009_discarded_supplement_cannot_remove_weak_rows() {
        let long = ([0, 0, 100, 20], "long weak row".into(), 0.6);
        let short = ([10, 0, 40, 20], "short weak row".into(), 0.7);
        let supplement = ([10, 0, 40, 20], "partial reading".into(), 0.9);
        for rows in [vec![long.clone(), short.clone()], vec![short, long]] {
            assert_eq!(
                super::combine(rows.clone(), vec![supplement.clone()]),
                rows
            );
        }
    }

    #[test]
    fn fs_vision_009_failed_supplement_keeps_successful_default_rows() {
        let rows = vec![([0, 0, 100, 20], "default line".into(), 0.98)];
        assert_eq!(
            super::finish_page_rows(rows.clone(), Err("synthetic detector failure".into())),
            rows
        );
    }
}
