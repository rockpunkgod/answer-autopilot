//! Lossless raster output for cleaned paper evidence. SHA-256 covers the saved PNG.
use crate::{
    detector::PageOcr,
    paper,
    photos::{self, PhotoResult},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageDecoder, ImageFormat, ImageReader, RgbImage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Write},
    path::Path,
};

/// The lock serializes writers, but a deterministic sibling may already
/// exist. Stage beside the physical target without removing that sibling.
pub fn save_locked(output: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let (mut file, physical) = photos::stage_beside(output)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(physical).map_err(|e| e.error)?;
    Ok(())
}
unsafe extern "C" {
    fn aa_deflate_rows(
        src: *const u8,
        stride: u32,
        height: u32,
        dst: *mut u8,
        cap: u32,
        palette: i32,
        block: u32,
    ) -> u32;
}
fn chunk(bytes: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&kind);
    bytes.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(&kind);
    crc.update(data);
    bytes.extend_from_slice(&crc.finalize().to_be_bytes());
}
fn paeth(left: u8, up: u8, over: u8) -> u8 {
    let (a, b, c) = (i32::from(left), i32::from(up), i32::from(over));
    let (pa, pb, pc) = ((b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs());
    if pa <= pb && pa <= pc {
        left
    } else if pb <= pc {
        up
    } else {
        over
    }
}
fn score(s: &[u8]) -> u64 {
    s.iter().map(|&c| u64::from(c.min(c.wrapping_neg()))).sum()
}
fn encode(
    w: u32,
    h: u32,
    depth: u8,
    kind: u8,
    channels: usize,
    data: &[u8],
) -> PhotoResult<Vec<u8>> {
    let stride = (w as usize)
        .checked_mul(channels)
        .ok_or("invalid PNG row width")?;
    if w == 0
        || h == 0
        || data.len()
            != stride
                .checked_mul(h as usize)
                .ok_or("invalid PNG geometry")?
    {
        return Err("invalid PNG geometry".into());
    }
    let mut scan = Vec::with_capacity((stride + 1) * h as usize);
    let base = vec![0; stride];
    let mut above = base.as_slice();
    let mut work = vec![0u8; stride];
    for row in data.chunks_exact(stride) {
        let mut best = score(row);
        let mut filter = 0;
        let mut retained = row.to_vec();
        for f in [2, 1, 4] {
            if best == 0 {
                break;
            }
            for i in 0..stride {
                let left = i.checked_sub(channels).map_or(0, |p| row[p]);
                let diag = i.checked_sub(channels).map_or(0, |p| above[p]);
                let prediction = match f {
                    1 => left,
                    2 => above[i],
                    _ => paeth(left, above[i], diag),
                };
                work[i] = row[i].wrapping_sub(prediction);
            }
            let s = score(&work);
            if s < best {
                best = s;
                filter = f;
                retained.copy_from_slice(&work)
            }
        }
        scan.push(filter);
        scan.extend_from_slice(&retained);
        above = row;
    }
    let mut compressed = vec![0; scan.len() + scan.len() / 100 + 256];
    let cap = compressed.len().try_into()?;
    let size = unsafe {
        aa_deflate_rows(
            scan.as_ptr(),
            (stride + 1).try_into()?,
            h,
            compressed.as_mut_ptr(),
            cap,
            0,
            65_536.max(w * 4),
        )
    };
    if size == 0 {
        return Err("PNG compression failed".into());
    }
    compressed.truncate(size as usize);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut hdr = Vec::with_capacity(13);
    hdr.extend(w.to_be_bytes());
    hdr.extend(h.to_be_bytes());
    hdr.extend([depth, kind, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &hdr);
    for part in compressed.chunks(65536usize.max(w as usize * 4)) {
        chunk(&mut out, *b"IDAT", part)
    }
    chunk(&mut out, *b"IEND", &[]);
    Ok(out)
}
pub fn rgb_png(image: &RgbImage) -> PhotoResult<Vec<u8>> {
    encode(image.width(), image.height(), 8, 2, 3, image.as_raw())
}
pub fn cleaned_raster(bytes: &[u8]) -> PhotoResult<(Vec<u8>, RgbImage)> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let format = reader.format();
    let decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > 20_000_000 {
        return Err("有道返回图片尺寸超限".into());
    }
    let color = decoder.color_type();
    if format == Some(ImageFormat::Jpeg) {
        let rgb = photos::decode_orientation(bytes, false)?;
        if color == image::ColorType::L8 {
            let luma = rgb.pixels().map(|p| p[0]).collect::<Vec<_>>();
            return Ok((encode(w, h, 8, 0, 1, &luma)?, rgb));
        }
        return Ok((rgb_png(&rgb)?, rgb));
    }
    let raster = image::DynamicImage::from_decoder(decoder)?;
    let png = match &raster {
        image::DynamicImage::ImageLuma8(p) => encode(w, h, 8, 0, 1, p.as_raw())?,
        image::DynamicImage::ImageLumaA8(p) => encode(w, h, 8, 4, 2, p.as_raw())?,
        image::DynamicImage::ImageRgb8(p) => rgb_png(p)?,
        image::DynamicImage::ImageRgba8(p) => encode(w, h, 8, 6, 4, p.as_raw())?,
        image::DynamicImage::ImageLuma16(p) => encode(
            w,
            h,
            16,
            0,
            2,
            &p.as_raw()
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>(),
        )?,
        _ => rgb_png(&raster.to_rgb8())?,
    };
    Ok((png, raster.into_rgb8()))
}
pub fn finish(
    ocr: &mut PageOcr,
    response: &Value,
    state: &mut Value,
    output: &Path,
    when: impl FnOnce() -> f64,
) -> PhotoResult<()> {
    let code = match &response["errorCode"] {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        v => v.to_string(),
    };
    if code != "0" {
        state["status"] = "FAILED".into();
        state["error"] = format!("有道错误码 {code}").into()
    } else {
        let raw = STANDARD.decode(
            response["eraseEnhanceImg"]
                .as_str()
                .ok_or("missing eraseEnhanceImg")?,
        )?;
        let (png, rgb) = cleaned_raster(&raw)?;
        save_locked(output, &png)?;
        let text = paper::photo_text(ocr, &rgb, 2200)?;
        let fields = json!({"status":"CLEANED","processed_path":output,"processed_sha256":format!("{:x}",Sha256::digest(&png)),"text":text,"request_id":response["requestId"],"print_preservation_verified":false});
        crate::checked_papers::extend(state, &fields);
        crate::checked_papers::remove(state, "error");
    }
    state["finished_at"] = when().into();
    Ok(())
}
