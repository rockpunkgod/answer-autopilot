//! Render a second search image entirely from the already-authorized snapshot.
//! Never read a path, provider response or app credential to obtain the pixels.
use super::{journal, local_print, provider};
use answer_vision::photos;
use image::{Rgb, RgbImage};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn eligible(reader: &str, candidates: &[Value], longest: usize) -> bool {
    reader == "joint" && !candidates.is_empty() && longest < 40
}

// Lift uneven lighting without whitening faint type or rewriting a mark
// whose geometry we cannot prove. Use the same page coordinates throughout.
fn contrast(page: &mut RgbImage) -> bool {
    let mut histogram = [0u32; 256];
    let luma = |rgb: [u8; 3]| -> u8 {
        let [r, g, b] = rgb.map(u32::from);
        ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8
    };
    for p in page.pixels() {
        histogram[luma(p.0) as usize] += 1;
    }
    let mut n = page.width() * page.height() / 8;
    let mut white = 255;
    for (i, &amount) in histogram.iter().enumerate().rev() {
        if n <= amount {
            white = i;
            break;
        }
        n -= amount;
    }
    if white < 145 {
        return false;
    }
    let mut changed = 0;
    for p in page.pixels_mut() {
        let gray = usize::from(luma(p.0));
        let value = ((gray * 248 / white).min(248) + gray) / 2;
        changed += usize::from(gray.abs_diff(value) >= 4);
        *p = Rgb([value as u8; 3]);
    }
    changed > page.as_raw().len() / 90
}

fn render(page: &local_print::Page<'_>) -> Option<(&'static str, Vec<u8>)> {
    let (source, mode) = page.search_view()?;
    let mut page = photos::thumbnail(source, 1600);
    if !contrast(&mut page) && mode == "本机明暗调整" {
        return None;
    }
    Some((mode, photos::jpeg_bytes(&page, 88, true).ok()?))
}

pub(super) fn retry(
    page: &local_print::Page<'_>,
    cfg: &provider::ZybConfig,
    dir: &Path,
    cache_only: bool,
    send: Option<&provider::Sender<'_>>,
) -> Result<Option<Value>, String> {
    if !cfg.enabled || !cfg.allow_image_upload {
        return Ok(None);
    }
    let Some(hash) = page.hash() else {
        return Ok(None);
    };
    let Some((mode, jpeg)) = render(page) else {
        return Ok(None);
    };
    let digest = journal::sha(&jpeg);
    if digest == hash {
        return Ok(None);
    }
    let mut result = provider::search_rendered(jpeg, cfg, dir, send, cache_only)?;
    result["render"] = json!({"reader":mode,"original_sha256":hash,"processed_sha256":digest});
    Ok(Some(result))
}
