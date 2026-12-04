//! Original-colour, separated-ink and half-page views used in independent U2 readings.
use crate::{
    bottom, desk,
    detector::{PageOcr, Row},
    ink::{self, BoxRect, Ink},
    photos::{self, PhotoResult},
    reading_ink::{self, Frame},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{Rgb, RgbImage, imageops};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::LazyLock};

pub static PROMPTS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../native/grade-prompts.json")).unwrap());
const BLUE: Rgb<u8> = Rgb([0, 70, 220]);

pub fn url(image: &RgbImage, quality: i32, scale: f64) -> PhotoResult<String> {
    let resized;
    let input = if scale == 1.0 {
        image
    } else {
        let (w, h) = image.dimensions();
        let (dw, dh) = (
            (f64::from(w) * scale).max(1.) as u32,
            (f64::from(h) * scale).max(1.) as u32,
        );
        resized = RgbImage::from_raw(
            dw,
            dh,
            photos::resize_pixels(
                image.as_raw(),
                w as usize,
                h as usize,
                3,
                dw as usize,
                dh as usize,
            ),
        )
        .ok_or("invalid resized image")?;
        &resized
    };
    Ok(format!(
        "data:image/jpeg;base64,{}",
        STANDARD.encode(photos::jpeg_bytes(input, quality, false)?)
    ))
}
pub fn messages(prompt: &str, url: &str) -> Value {
    json!([{"role":"system","content":prompt},{"role":"user","content":[{"type":"image_url","image_url":{"url":url}},{"type":"text","text":"按要求只输出 JSON。"}]}])
}
pub(crate) fn crop(image: &RgbImage, [x, y, r, b]: BoxRect) -> RgbImage {
    imageops::crop_imm(image, x as u32, y as u32, (r - x) as u32, (b - y) as u32).to_image()
}
pub(crate) fn rectangle(image: &mut RgbImage, [x, y, r, b]: BoxRect, width: i32) {
    for py in y.max(0)..=b.min(image.height() as i32 - 1) {
        for px in x.max(0)..=r.min(image.width() as i32 - 1) {
            if px < x + width || px > r - width || py < y + width || py > b - width {
                image.put_pixel(px as u32, py as u32, BLUE);
            }
        }
    }
}

struct Glyph {
    bitmap: Vec<u8>,
    width: usize,
    height: usize,
    dx: i32,
    dy: i32,
    advance: i32,
}
fn system_font() -> Option<Vec<Glyph>> {
    let path = [
        Some(PathBuf::from("arial.ttf")),
        std::env::var_os("WINDIR").map(|w| PathBuf::from(w).join("Fonts/arial.ttf")),
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_file())?;
    unsafe extern "C" {
        fn aa_label_glyph(
            font: *const u8,
            size: u32,
            code: i32,
            metrics: *mut i32,
            pixels: *mut u8,
            capacity: u32,
        ) -> i32;
    }
    let font = std::fs::read(path).ok()?;
    b"0123456789R"
        .iter()
        .map(|&ch| {
            let mut bitmap = vec![0u8; 1024];
            let mut m = [0; 5];
            let ok = unsafe {
                aa_label_glyph(
                    font.as_ptr(),
                    font.len().try_into().ok()?,
                    i32::from(ch),
                    m.as_mut_ptr(),
                    bitmap.as_mut_ptr(),
                    1024,
                )
            };
            if ok == 0 {
                return None;
            }
            bitmap.truncate((m[0] * m[1]) as usize);
            Some(Glyph {
                bitmap,
                width: m[0] as usize,
                height: m[1] as usize,
                dx: m[2],
                dy: m[3],
                advance: m[4],
            })
        })
        .collect()
}
fn default_font() -> Vec<Glyph> {
    let digits = include_bytes!("../native/aileron-digits.gray");
    let mut glyphs = (0..10)
        .map(|idx| Glyph {
            bitmap: (0..10)
                .flat_map(|y| (0..6).map(move |x| 255 - digits[y * 60 + idx * 6 + x]))
                .collect(),
            width: 6,
            height: 10,
            dx: 0,
            dy: 0,
            advance: 6,
        })
        .collect::<Vec<_>>();
    glyphs.push(Glyph {
        bitmap: include_bytes!("../native/aileron-r.gray").to_vec(),
        width: 7,
        height: 10,
        dx: 0,
        dy: 0,
        advance: 6,
    });
    glyphs
}
static GLYPHS: LazyLock<Vec<Glyph>> = LazyLock::new(|| system_font().unwrap_or_else(default_font));
fn label(image: &mut RgbImage, x: i32, y: i32, id: usize) {
    let glyphs: Vec<_> = std::iter::once(10)
        .chain(id.to_string().bytes().map(|b| (b - b'0') as usize))
        .map(|i| &GLYPHS[i])
        .collect();
    let w = glyphs.iter().map(|g| g.advance).sum::<i32>() + 2;
    let h = glyphs
        .iter()
        .map(|g| g.dy + g.height as i32)
        .max()
        .unwrap_or(0);
    let mut alpha = vec![0u8; (w * h) as usize];
    let mut cursor = 0;
    for g in glyphs {
        for j in 0..g.height {
            for i in 0..g.width {
                let sx = cursor + g.dx + i as i32;
                let sy = g.dy + j as i32;
                if (0..w).contains(&sx) && (0..h).contains(&sy) {
                    let a = &mut alpha[(sy * w + sx) as usize];
                    let ink = u32::from(g.bitmap[j * g.width + i]);
                    let retained = u32::from(*a) * (255 - ink) + 128;
                    *a = (ink + ((retained + (retained >> 8)) >> 8)) as u8;
                }
            }
        }
        cursor += g.advance;
    }
    for j in 0..h {
        for i in 0..w {
            let a = u32::from(alpha[(j * w + i) as usize]);
            let (px, py) = (x + i, y + j);
            if a == 0
                || px < 0
                || py < 0
                || px >= image.width() as i32
                || py >= image.height() as i32
            {
                continue;
            }
            let pixel = image.get_pixel_mut(px as u32, py as u32);
            for k in 0..3 {
                let value = u32::from(pixel[k]) * (255 - a) + u32::from(BLUE[k]) * a + 128;
                pixel[k] = ((value + (value >> 8)) >> 8) as u8;
            }
        }
    }
}
pub fn labelled(red: &RgbImage, boxes: &[BoxRect]) -> RgbImage {
    let mut image = red.clone();
    for (i, &[x, y, r, b]) in boxes.iter().enumerate() {
        rectangle(&mut image, [x - 4, y - 4, r + 4, b + 4], 2);
        label(&mut image, r + 6, (y - 18).max(0), i + 1);
    }
    image
}
pub fn halves(image: &RgbImage) -> PhotoResult<[String; 2]> {
    let h = image.height() as i32;
    let w = image.width() as i32;
    let overlap = (f64::from(h) * 0.08) as i32;
    Ok([
        url(&crop(image, [0, 0, w, h / 2 + overlap]), 90, 1.)?,
        url(&crop(image, [0, h / 2 - overlap, w, h]), 90, 1.)?,
    ])
}
pub struct Prepared {
    pub marks: Ink,
    pub desk: Option<desk::Evidence>,
    pub boxes: Vec<BoxRect>,
    pub frame: BTreeMap<i32, Frame>,
    pub bottom: Option<bottom::Correction>,
    pub first_bottom_id: usize,
    pub student: RgbImage,
    pub red: RgbImage,
    pub context: BTreeMap<usize, String>,
    /// Printed lines of the original-colour page; empty without marking boxes or OCR.
    pub lines: Vec<Row>,
}
pub fn prepare(ocr: &mut PageOcr, image: &RgbImage) -> PhotoResult<Prepared> {
    let mut marks = ink::detect(image)?;
    let desk = desk::recover(ocr, image, &mut marks)?;
    let mut boxes = ink::red_marks(&marks.mask)?;
    let frame = reading_ink::framed_rows(ocr, image, &marks, &boxes)?;
    let bottom = bottom::find(ocr, image, &marks)?;
    let first_bottom_id = boxes.len() + 1;
    if let Some(b) = &bottom
        && frame.is_empty()
    {
        boxes.extend_from_slice(&b.boxes)
    }
    let (student, red) = ink::separate(image, &marks.mask)?;
    let lines = if boxes.is_empty() {
        Vec::new()
    } else {
        ocr.rows(image, true, false).unwrap_or_else(|e| {
            eprintln!("原色题干定位暂不可用，继续按原图看批改笔迹：{e}");
            Vec::new()
        })
    };
    let context = reading_ink::printed_mark_context(&lines, &boxes);
    Ok(Prepared {
        marks,
        desk,
        boxes,
        frame,
        bottom,
        first_bottom_id,
        student,
        red,
        context,
        lines,
    })
}
impl Prepared {
    pub fn mark_view(
        &self,
        image: &RgbImage,
        id: usize,
        paired: bool,
    ) -> PhotoResult<(String, String)> {
        let &[x, y, r, b] = id
            .checked_sub(1)
            .and_then(|k| self.boxes.get(k))
            .ok_or("invalid mark id")?;
        let area = [
            (x - 10).max(0),
            (y - 10).max(0),
            (r + 10).min(image.width() as i32),
            (b + 10).min(image.height() as i32),
        ];
        let mut view = crop(image, area);
        let colour = self.marks.colour;
        let pen = if colour.is_empty() {
            "彩色".into()
        } else {
            format!("{colour}色")
        };
        let mut prompt = PROMPTS["MARK"].as_str().unwrap().replace("{pen}", &pen);
        if paired && self.context.contains_key(&id) {
            let mut pair = RgbImage::from_pixel(view.width() * 2 + 8, view.height(), Rgb([255; 3]));
            imageops::replace(&mut pair, &view, 0, 0);
            imageops::replace(
                &mut pair,
                &crop(&self.red, area),
                i64::from(view.width() + 8),
                0,
            );
            view = pair;
            prompt += "\n左右是同一处笔迹：左边原色，右边只突出彩笔。若一笔划过黑色原选，旁边另写了彩色字母，记录另写的字母。只有划线或勾就记录相应符号，不把相交的笔画猜成字母。";
        }
        let zoom = (160. / f64::from(view.width().min(view.height()).max(1))).max(1.);
        Ok((prompt, url(&view, 92, zoom)?))
    }
    pub fn hand_view(&self, id: usize) -> PhotoResult<String> {
        let &[x, y, r, b] = id
            .checked_sub(1)
            .and_then(|k| self.boxes.get(k))
            .ok_or("invalid mark id")?;
        let area = [
            (x - 260).max(0),
            (y - 70).max(0),
            (r + 160).min(self.student.width() as i32),
            (b + 70).min(self.student.height() as i32),
        ];
        let mut view = crop(&self.student, area);
        rectangle(
            &mut view,
            [
                x - area[0] - 4,
                y - area[1] - 4,
                r - area[0] + 4,
                b - area[1] + 4,
            ],
            3,
        );
        url(&view, 92, 2.)
    }
}
