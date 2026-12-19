use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn letters(photo: &serde_json::Value) -> usize {
    let words = photo["text"].as_str().unwrap_or_default();
    words.chars().filter(|c| c.is_alphanumeric()).count()
}

/// A photo the program does not have: no file of it was found, or no more than the small copy
/// the chat shows, with hardly a word to read. What is missing on it may be perfectly clear on
/// the student's photo. A clipping that small on purpose is one of these only if it has no more
/// than a phrase on it, which is then kept. A picture inside a forwarded chat record is always
/// drawn that small and never looked for again, so the student is asked for it as before.
#[cfg(feature = "native-ocr")]
pub fn no_original(photo: &serde_json::Value) -> bool {
    photo["role"] != "record"
        && letters(photo) < 20
        && photo["image_path"]
            .as_str()
            .map(Path::new)
            .filter(|p| p.is_file())
            .is_none_or(answer_vision::photos::tile_sized)
}

/// The same with no words to go by.
#[cfg(feature = "native-ocr")]
pub fn only_tile(photo: &serde_json::Value) -> bool {
    letters(photo) < 4 && no_original(photo)
}

/// Stickers are as wide as they are high, and most have no file at all.
#[cfg(feature = "native-ocr")]
fn maybe_sticker(photo: &serde_json::Value) -> bool {
    crate::intake_text::sticker_image(photo)
        || photo["image_path"]
            .as_str()
            .and_then(|p| answer_vision::photos::dimensions(Path::new(p)))
            .is_some_and(|(w, h)| w.max(h) * 100 <= w.min(h) * 115)
}

/// The ticket's own pages nobody could read for want of their original. What may be no more
/// than a sticker counts only if a task was given it; an essay is given every picture.
#[cfg(feature = "native-ocr")]
pub fn lost_pages<'a>(
    q: &'a serde_json::Value,
    tasks: &[serde_json::Value],
) -> Vec<&'a serde_json::Value> {
    let given = |p: &serde_json::Value| {
        tasks.iter().any(|t| {
            let kind = t["type"].as_str().unwrap_or_default();
            !crate::planning::is_writing(kind) && t["images"]
                .as_array()
                .is_some_and(|images| images.contains(&p["image_number"]))
        })
    };
    q["image_catalog"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["question_id"] == q["id"] && only_tile(p))
        .filter(|p| !maybe_sticker(p) || given(p))
        .collect()
}

/// Preserve the exact cache bytes before OCR starts. Cache and retained files
/// may live on different volumes. Only the final publication uses a rename.
pub fn retain_original(source: &Path, data_dir: &Path) -> io::Result<PathBuf> {
    let directory = data_dir.join("originals");
    if let Some(parent) = source.parent() {
        for known in [
            &directory,
            &data_dir.join("photo-previews"),
            &data_dir.join("record-images"),
        ] {
            if same_windows_path(parent, known) {
                return Ok(source.to_owned());
            }
        }
    }
    let data = fs::read(source)?;
    retain_bytes(&data, source.extension().and_then(|s| s.to_str()), data_dir)
}

pub(crate) fn retain_bytes(data: &[u8], extension: Option<&str>, data_dir: &Path) -> io::Result<PathBuf> {
    let directory = data_dir.join("originals");
    if data.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "图片文件为空"));
    }
    match fs::create_dir(&directory) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists && directory.is_dir() => {}
        other => other?,
    }
    let mut name = format!("{:x}", Sha256::digest(data));
    if let Some(suffix) = extension.filter(|s| !s.is_empty()) {
        name.push('.');
        name.push_str(&suffix.to_lowercase());
    }
    let target = directory.join(name);
    if !target.is_file() {
        let mut tmp = tempfile::Builder::new()
            .suffix(".partial")
            .tempfile_in(&directory)?;
        tmp.write_all(data)?;
        match tmp.persist(&target) {
            Ok(_) => {}
            Err(_) if target.is_file() => {}
            Err(err) => return Err(err.error),
        }
    }
    Ok(target)
}

fn same_windows_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        left.components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .eq(right
                .components()
                .map(|part| part.as_os_str().to_string_lossy().to_lowercase()))
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}
