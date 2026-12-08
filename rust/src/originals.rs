use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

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
