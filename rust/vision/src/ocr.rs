use crate::photos::{PhotoResult, aspect};
use image::RgbImage;
use ort::environment::Environment;
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::Tensor;
use std::io;
use std::path::Path;
use std::sync::Mutex;

/// The intake, grading and answer workers own separate sessions, but ONNX Runtime
/// permits only one environment in the process. Keep it alive across worker restarts.
pub(crate) fn environment(runtime: &Path) -> PhotoResult<Environment> {
    static PROCESS_ENV: Mutex<Option<Environment>> = Mutex::new(None);
    let mut shared = PROCESS_ENV.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(env) = shared.as_ref() {
        return Ok(env.clone());
    }
    let env = ort::init_from(runtime)?
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
        .build()?;
    *shared = Some(env.clone());
    Ok(env)
}

unsafe extern "C" {
    fn aa_batch_order(ratios: *mut f64, indices: *mut usize, len: usize) -> bool;
    fn aa_resize_rgb(
        source: *const u8,
        width: i32,
        height: i32,
        target: *mut u8,
        dw: i32,
        dh: i32,
    ) -> bool;
}

pub(crate) fn resize_rgb(src: &RgbImage, w: usize, h: usize) -> PhotoResult<RgbImage> {
    let (w, h) = (u32::try_from(w)?, u32::try_from(h)?);
    if w == 0 || h == 0 || src.is_empty() {
        return Err("empty resize".into());
    }
    let mut out = RgbImage::new(w, h);
    // SAFETY: dimensions come from the corresponding three-channel buffers. Both
    // borrows outlive the synchronous call and the C++ wrapper catches exceptions.
    let ok = unsafe {
        aa_resize_rgb(
            src.as_ptr(),
            src.width().try_into()?,
            src.height().try_into()?,
            out.as_mut_ptr(),
            w.try_into()?,
            h.try_into()?,
        )
    };
    if !ok {
        return Err(io::Error::other("OpenCV could not resize image").into());
    }
    Ok(out)
}

pub(crate) fn native_session(env: &Environment, path: &Path) -> PhotoResult<Session> {
    Ok(Session::builder(env)?
        .with_intra_threads(4)
        .map_err(|e| io::Error::other(e.to_string()))?
        .with_inter_threads(1)
        .map_err(|e| io::Error::other(e.to_string()))?
        .with_optimization_level(GraphOptimizationLevel::All)
        .map_err(|e| io::Error::other(e.to_string()))?
        .commit_from_file(path)?)
}

fn normalized(crops: &[RgbImage], ids: &[usize], width: usize) -> PhotoResult<Vec<f32>> {
    let mut output = vec![0.0; ids.len() * 3 * 48 * width];
    for (n, &idx) in ids.iter().enumerate() {
        let w = ((48.0 * aspect(&crops[idx])).ceil() as usize).min(width);
        let image = resize_rgb(&crops[idx], w, 48)?;
        for (x, y, p) in image.enumerate_pixels() {
            for c in 0..3 {
                output[((n * 3 + c) * 48 + y as usize) * width + x as usize] =
                    (f32::from(p[c]) / 255.0 - 0.5) / 0.5;
            }
        }
    }
    Ok(output)
}

fn scalar_order(keys: &[f64], indices: &mut [usize]) {
    if indices.len() <= 16 {
        for pos in 1..indices.len() {
            let v = indices[pos];
            let mut i = pos;
            while i > 0 && keys[v] < keys[indices[i - 1]] {
                indices[i] = indices[i - 1];
                i -= 1;
            }
            indices[i] = v;
        }
        return;
    }
    let end = indices.len() - 1;
    let mid = end / 2;
    if keys[indices[mid]] < keys[indices[0]] {
        indices.swap(0, mid);
    }
    if keys[indices[end]] < keys[indices[mid]] {
        indices.swap(end, mid);
    }
    if keys[indices[mid]] < keys[indices[0]] {
        indices.swap(0, mid);
    }
    let pivot = keys[indices[mid]];
    indices.swap(mid, end - 1);
    let (mut i, mut j) = (0, end - 1);
    loop {
        i += 1;
        while keys[indices[i]] < pivot {
            i += 1;
        }
        j -= 1;
        while pivot < keys[indices[j]] {
            j -= 1;
        }
        if i >= j {
            break;
        }
        indices.swap(i, j);
    }
    indices.swap(i, end - 1);
    scalar_order(keys, &mut indices[..i]);
    scalar_order(keys, &mut indices[i + 1..]);
}

pub struct Recognizer {
    rec: Session,
    cls: Session,
    vocabulary: Vec<String>,
}

impl Recognizer {
    pub fn open(runtime: &Path, models: &Path) -> PhotoResult<Self> {
        let env = environment(runtime)?;
        Self::with_environment(&env, models)
    }

    pub(crate) fn with_environment(env: &Environment, models: &Path) -> PhotoResult<Self> {
        let rec = native_session(env, &models.join("PP-OCRv6_rec_small.onnx"))?;
        let cls = native_session(env, &models.join("ch_ppocr_mobile_v2.0_cls_mobile.onnx"))?;
        let chars = rec
            .metadata()?
            .custom("character")
            .ok_or("recognition dictionary missing")?;
        let mut vocabulary = vec![String::from("blank")];
        vocabulary.extend(chars.lines().map(str::to_owned));
        vocabulary.push(String::from(" "));
        Ok(Self {
            rec,
            cls,
            vocabulary,
        })
    }

    pub fn recognize(
        &mut self,
        crops: &mut [RgbImage],
        use_cls: bool,
    ) -> PhotoResult<Vec<(String, f64)>> {
        recognize_lines(self, crops, use_cls)
    }
}

/// The two models behind line recognition, so the batching and the orientation check can be
/// exercised without them.
pub(crate) trait LineModels {
    /// Whether the classifier judges each of these lines to be upside down.
    fn turned(&mut self, crops: &[RgbImage], ids: &[usize]) -> PhotoResult<Vec<bool>>;
    /// Text and confidence of each of these lines as it stands, in a batch `ratio` times as
    /// wide as it is high.
    fn read(
        &mut self,
        crops: &[RgbImage],
        ids: &[usize],
        ratio: f64,
    ) -> PhotoResult<Vec<(String, f64)>>;
}

impl LineModels for Recognizer {
    fn turned(&mut self, crops: &[RgbImage], ids: &[usize]) -> PhotoResult<Vec<bool>> {
        let tensor = Tensor::from_array(([ids.len(), 3, 48, 192], normalized(crops, ids, 192)?))?;
        let out = self.cls.run(ort::inputs![tensor])?;
        let (_shape, scores) = out[0].try_extract_tensor::<f32>()?;
        Ok(scores
            .chunks_exact(2)
            .map(|score| score[1] > score[0] && score[1] > 0.9)
            .collect())
    }

    fn read(
        &mut self,
        crops: &[RgbImage],
        ids: &[usize],
        ratio: f64,
    ) -> PhotoResult<Vec<(String, f64)>> {
        let width = (48.0 * ratio) as usize;
        let tensor =
            Tensor::from_array(([ids.len(), 3, 48, width], normalized(crops, ids, width)?))?;
        let out = self.rec.run(ort::inputs![tensor])?;
        let (shape, scores) = out[0].try_extract_tensor::<f32>()?;
        if shape.len() != 3
            || shape[0] as usize != ids.len()
            || shape[2] as usize != self.vocabulary.len()
        {
            return Err(
                io::Error::other(format!("unexpected recognition tensor {shape:?}")).into(),
            );
        }
        let chars = shape[2] as usize;
        let mut readings = Vec::with_capacity(ids.len());
        for logits in scores.chunks_exact(chars * shape[1] as usize) {
            let mut text = String::new();
            let mut conf = Vec::new();
            let mut last = 0;
            for t in logits.chunks_exact(chars) {
                let mut best = 0;
                for (i, &value) in t.iter().enumerate().skip(1) {
                    if value > t[best] {
                        best = i;
                    }
                }
                if best != 0 && best != last {
                    text.push_str(&self.vocabulary[best]);
                    conf.push(format!("{:.5}", t[best]).parse::<f64>()?);
                }
                last = best;
            }
            let avg = if conf.is_empty() {
                0.0
            } else {
                conf.iter().sum::<f64>() / conf.len() as f64
            };
            readings.push((text, (avg * 100000.0).round_ties_even() / 100000.0));
        }
        Ok(readings)
    }
}

/// Reads every line crop, in batches of six lines of similar shape. With `use_cls`, a line the
/// classifier judges upside down is read both ways and the turned reading stands only when it
/// is the more confident one, or the only one with text. The classifier sees a long line
/// squeezed to 192 pixels and now and then judges an upright one turned; taking its word left
/// that line as noise. A crop stays turned only when its turned reading stands.
pub(crate) fn recognize_lines(
    models: &mut impl LineModels,
    crops: &mut [RgbImage],
    use_cls: bool,
) -> PhotoResult<Vec<(String, f64)>> {
    let mut indices: Vec<usize> = (0..crops.len()).collect();
    let mut ratios: Vec<_> = crops.iter().map(aspect).collect();
    if is_x86_feature_detected!("avx2") && !indices.is_empty() {
        // SAFETY: both arrays contain len elements, and AVX2 was checked at runtime.
        if !unsafe { aa_batch_order(ratios.as_mut_ptr(), indices.as_mut_ptr(), indices.len()) } {
            return Err("recognition batch sort failed".into());
        }
    } else {
        scalar_order(&ratios, &mut indices);
    }
    let mut results = vec![(String::new(), 0.0); crops.len()];
    for ids in indices.chunks(6) {
        // Turning a line does not change its shape, so both readings share one batch width.
        let ratio = ids
            .iter()
            .map(|i| aspect(&crops[*i]))
            .fold(320.0 / 48.0, f64::max);
        for (id, reading) in ids.iter().zip(models.read(crops, ids, ratio)?) {
            results[*id] = reading;
        }
        if !use_cls {
            continue;
        }
        let turned: Vec<usize> = ids
            .iter()
            .zip(models.turned(crops, ids)?)
            .filter(|(_, turned)| *turned)
            .map(|(id, _)| *id)
            .collect();
        if turned.is_empty() {
            continue;
        }
        for id in &turned {
            image::imageops::rotate180_in_place(&mut crops[*id]);
        }
        for (id, reading) in turned.iter().zip(models.read(crops, &turned, ratio)?) {
            // A reading with text beats a blank one, so a line never loses its text to a blank.
            let (standing, read) = (results[*id].0.trim(), reading.0.trim());
            let better = if standing.is_empty() || read.is_empty() {
                !read.is_empty()
            } else {
                reading.1 > results[*id].1
            };
            if better {
                results[*id] = reading;
            } else {
                image::imageops::rotate180_in_place(&mut crops[*id]);
            }
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    /// Scripted readings: for each line, how it reads as it stands and turned, and whether the
    /// classifier judges it upside down. A line carries its number in a corner pixel, which
    /// moves to the opposite corner when the crop is turned.
    struct Scripted {
        lines: Vec<((&'static str, f64), (&'static str, f64), bool)>,
        reads: Vec<(Vec<usize>, f64)>,
        classified: Vec<Vec<usize>>,
    }
    impl Scripted {
        fn state(crop: &RgbImage) -> (usize, bool) {
            let first = crop.get_pixel(0, 0)[0];
            let last = crop.get_pixel(crop.width() - 1, crop.height() - 1)[0];
            if first != 0 {
                (usize::from(first) - 1, true)
            } else {
                (usize::from(last) - 1, false)
            }
        }
    }
    impl LineModels for Scripted {
        fn turned(&mut self, crops: &[RgbImage], ids: &[usize]) -> PhotoResult<Vec<bool>> {
            self.classified.push(ids.to_vec());
            Ok(ids
                .iter()
                .map(|i| self.lines[Self::state(&crops[*i]).0].2)
                .collect())
        }
        fn read(
            &mut self,
            crops: &[RgbImage],
            ids: &[usize],
            ratio: f64,
        ) -> PhotoResult<Vec<(String, f64)>> {
            self.reads.push((ids.to_vec(), ratio));
            Ok(ids
                .iter()
                .map(|i| {
                    let (line, standing) = Self::state(&crops[*i]);
                    let (text, confidence) = if standing {
                        self.lines[line].0
                    } else {
                        self.lines[line].1
                    };
                    (text.to_owned(), confidence)
                })
                .collect())
        }
    }
    fn crops(widths: &[u32]) -> Vec<RgbImage> {
        widths
            .iter()
            .enumerate()
            .map(|(i, &w)| {
                let mut crop = RgbImage::new(w, 4);
                crop.put_pixel(0, 0, Rgb([i as u8 + 1, 0, 0]));
                crop
            })
            .collect()
    }

    #[test]
    fn fs_vision_030_a_line_judged_upside_down_keeps_its_more_confident_reading() {
        let script = || Scripted {
            lines: vec![
                // An upright line of English the classifier judges turned: noise when turned.
                (("the meeting moved to friday", 0.99), ("xz", 0.62), true),
                // A line that really is upside down reads only when turned.
                (("uojs", 0.55), ("第三题选B", 0.97), true),
                // Not judged turned: read once.
                (("收到", 0.98), ("", 0.0), false),
                // Unreadable as it stands: the turned reading is all there is.
                (("", 0.0), ("R84", 0.6), true),
                // Equally confident both ways: as it stands.
                (("0:42", 0.9), ("Zt:0", 0.9), true),
                // The widest line of the batch, not judged turned.
                (("好的，这题我再看一下原文", 0.97), ("", 0.0), false),
                // A confident blank as it stands does not hide the turned text.
                ((" ", 0.9), ("答案是C", 0.6), true),
                // Nor does a confident blank reading replace text.
                (("第二段", 0.6), (" ", 0.95), true),
            ],
            reads: vec![],
            classified: vec![],
        };
        let widths = [40, 80, 20, 60, 100, 120];
        let mut models = script();
        let mut lines = crops(&widths);
        let read = recognize_lines(&mut models, &mut lines, true).unwrap();
        let text = |i: usize| read[i].0.as_str();
        assert_eq!(text(0), "the meeting moved to friday");
        assert_eq!(read[0].1, 0.99);
        assert_eq!(text(1), "第三题选B");
        assert_eq!(text(2), "收到");
        assert_eq!(text(3), "R84");
        assert_eq!(text(4), "0:42");
        assert_eq!(text(5), "好的，这题我再看一下原文");
        // Lines are batched by shape; the lines judged turned are read once more, turned, in a
        // batch as wide as the first, which the widest line (not one of them) sets.
        assert_eq!(models.classified, [vec![2, 0, 3, 1, 4, 5]]);
        assert_eq!(
            models.reads,
            [(vec![2, 0, 3, 1, 4, 5], 30.0), (vec![0, 3, 1, 4], 30.0)]
        );
        // A crop stays turned only when its turned reading stands.
        let standing = lines
            .iter()
            .map(|c| Scripted::state(c).1)
            .collect::<Vec<_>>();
        assert_eq!(standing, [true, false, true, false, true, true]);

        // A blank reading never wins over text, whichever way it was read.
        let mut models = script();
        let mut lines = crops(&[40, 80, 20, 60, 100, 120, 50, 70]);
        let read = recognize_lines(&mut models, &mut lines, true).unwrap();
        assert_eq!(read[6].0, "答案是C");
        assert_eq!(read[7].0, "第二段");

        // Without the orientation check nothing is classified or turned.
        let mut models = script();
        let mut lines = crops(&widths);
        let read = recognize_lines(&mut models, &mut lines, false).unwrap();
        assert_eq!(
            read.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            [
                "the meeting moved to friday",
                "uojs",
                "收到",
                "",
                "0:42",
                "好的，这题我再看一下原文"
            ]
        );
        assert!(models.classified.is_empty());
        assert_eq!(models.reads.len(), 1);

        // More than six lines: each batch is checked on its own, a batch with no line judged
        // turned is read once, and every reading lands on its own line.
        let mut models = Scripted {
            lines: (0..8)
                .map(|i| {
                    let standing = ["a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7"][i];
                    let turned = ["b0", "b1", "b2", "b3", "b4", "b5", "b6", "b7"][i];
                    ((standing, 0.6), (turned, 0.9), i == 7)
                })
                .collect(),
            reads: vec![],
            classified: vec![],
        };
        let mut lines = crops(&[10, 20, 30, 40, 50, 60, 70, 80]);
        let read = recognize_lines(&mut models, &mut lines, true).unwrap();
        assert_eq!(
            read.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["a0", "a1", "a2", "a3", "a4", "a5", "a6", "b7"]
        );
        assert_eq!(models.classified, [vec![0, 1, 2, 3, 4, 5], vec![6, 7]]);
        assert_eq!(
            models.reads.iter().map(|r| r.0.clone()).collect::<Vec<_>>(),
            [vec![0, 1, 2, 3, 4, 5], vec![6, 7], vec![7]]
        );
    }
}
