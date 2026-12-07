//! JPEG content blocks used by writing inventory and original-paper fallback.
use crate::{
    detector::PageOcr,
    photos::{self, PhotoResult},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::RgbImage;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::SystemTime,
};

pub fn image_part(image: &RgbImage, side: u32) -> PhotoResult<Value> {
    if side == 0 {
        return Err("图片最长边为零".into());
    }
    let preview = photos::lanczos_thumbnail(image, side);
    let data = STANDARD.encode(photos::jpeg_bytes(&preview, 88, false)?);
    Ok(json!({"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{data}")}}))
}

pub fn encode_image(ocr: &mut PageOcr, path: &Path, side: u32) -> PhotoResult<Value> {
    type Key = (PathBuf, SystemTime, u64, u32);
    static CACHE: LazyLock<Mutex<VecDeque<(Key, Value)>>> = LazyLock::new(Mutex::default);
    let meta = path.metadata()?;
    let key = (path.to_owned(), meta.modified()?, meta.len(), side);
    if let Ok(mut cache) = CACHE.lock()
        && let Some(i) = cache.iter().position(|(k, _)| *k == key)
    {
        let hit = cache.remove(i).unwrap();
        let part = hit.1.clone();
        cache.push_back(hit);
        return Ok(part);
    }
    let photo = photos::load(path)?;
    let page = match ocr.upright(&photo) {
        Ok((_, up)) => up,
        Err(e) => {
            eprintln!("作文照片本地转向失败，使用原图：{e}");
            photo
        }
    };
    let part = image_part(&page, side)?;
    if let Ok(mut cache) = CACHE.lock() {
        cache.push_back((key, part.clone()));
        if cache.len() > 8 {
            cache.pop_front();
        }
    }
    Ok(part)
}

pub fn fallback_photos(
    ocr: &mut PageOcr,
    question: &Value,
    task: &Value,
    original: &str,
    side: u32,
) -> Value {
    writing_photos(question, task, original, |path| {
        encode_image(ocr, path, side)
    })
}

pub fn writing_photos(
    question: &Value,
    task: &Value,
    original: &str,
    mut encode: impl FnMut(&Path) -> PhotoResult<Value>,
) -> Value {
    use crate::checked_papers::{rows, text};
    let allowed = rows(&question["context_plan"]["writing_inventory_fallback_ids"]);
    let bound = rows(&task["writing_sources"]);
    let assigned = |page: &Value, role: &str| {
        bound
            .iter()
            .any(|src| src["role"] == role && src["id"] == page["id"])
    };
    let images = rows(&task["images"]);
    let pages = rows(&question["image_catalog"])
        .iter()
        .filter(|p| images.is_empty() || images.contains(&p["image_number"]));
    let handwritten = pages.clone().any(|p| assigned(p, "draft"));
    if !handwritten && allowed.is_empty() {
        return original.into();
    }
    let mut parts = vec![json!({"type":"text","text":original})];
    let mut has_draft_photo = false;
    for page in pages {
        let fallback = allowed.contains(&page["id"])
            && images.contains(&page["image_number"])
            && bound.iter().any(|s| s["id"] == page["id"]);
        if !(fallback || handwritten && (assigned(page, "draft") || assigned(page, "prompt"))) {
            continue;
        }
        match encode(Path::new(text(&page["image_path"]))) {
            Ok(image) => {
                let label = if assigned(page, "draft") {
                    has_draft_photo = true;
                    "（含本篇习作）"
                } else if handwritten && assigned(page, "prompt") {
                    "（本篇题面）"
                } else {
                    ""
                };
                parts.push(
                    json!({"type":"text","text":format!("图{}{label}",page["image_number"])}),
                );
                parts.push(image);
            }
            Err(e) => eprintln!("作文图 {} 未能随原文附上：{e}", page["image_number"]),
        }
    }
    if parts.len() == 1 {
        return format!("{original}\n这篇只有识别文字可用。只讲能核实的内容，无法确认是印刷还是手写的句子不要据此判重、扣分或纠错。").into();
    }
    let note = if handwritten && !has_draft_photo {
        "本篇习作照片未能附上。所附其他页不能核实手写正文，不根据识别文字判漏词、拼写错误或扣分。"
    } else {
        "仅批改本任务对应的区域。按字形核对题纸与答题纸。同行的印刷引句和学生手写接句要分开，认准手写起笔处再批改。题纸上的笔记和答题纸的定稿分别看；无法确认的归属不用于判重或扣分。"
    };
    parts.push(json!({"type":"text","text":note}));
    parts.into()
}
