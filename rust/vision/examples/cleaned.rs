use answer_vision::{clean_png, photos::PhotoResult};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, io, path::PathBuf};
fn main() -> PhotoResult<()> {
    let paths: Vec<PathBuf> = serde_json::from_reader(io::stdin().lock())?;
    let mut result = Vec::new();
    for path in paths {
        let photo = fs::read(path)?;
        let (png, rgb) = clean_png::cleaned_raster(&photo)?;
        result.push(json!([
            format!("{:x}", Sha256::digest(png)),
            format!("{:x}", Sha256::digest(rgb.as_raw()))
        ]));
    }
    serde_json::to_writer(io::stdout().lock(), &result)?;
    Ok(())
}
