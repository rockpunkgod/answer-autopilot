use answer_vision::photos::PhotoResult;
use answer_vision::upload::fit_for_upload;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, fs, io, path::PathBuf};

fn receipt(result: PhotoResult<Cow<'_, [u8]>>) -> Value {
    match result {
        Ok(bytes) => json!([
            matches!(bytes, Cow::Borrowed(_)),
            format!("{:x}", Sha256::digest(bytes.as_ref()))
        ]),
        Err(_) => Value::Null,
    }
}

fn main() -> PhotoResult<()> {
    let jobs: Vec<(PathBuf, usize)> = serde_json::from_reader(io::stdin().lock())?;
    let mut result = Vec::new();
    for (path, limit) in jobs {
        let original = fs::read(path)?;
        result.push(receipt(fit_for_upload(&original, 1600, limit)));
    }
    serde_json::to_writer(io::stdout().lock(), &result)?;
    Ok(())
}
