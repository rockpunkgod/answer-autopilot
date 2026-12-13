use super::*;
use crate::{settings_view::youdao_keys, usage::Usage, worker::search_native::wall_now};
use answer_vision::{clean_png, upload};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{blocking::Client, redirect::Policy};
use std::{io::Read, time::Duration};

fn save_receipt(path: &Path, value: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    let label = if path.file_stem().is_some_and(|s| s.to_string_lossy().ends_with(".response")) {
        "擦除响应"
    } else {
        "擦除状态"
    };
    clean_png::save_locked(path, &bytes).map_err(|e| format!("{label}写入失败：{e}"))
}

pub(super) fn page(
    ocr: &mut PageOcr,
    st: &Settings,
    path: &Path,
    hash: &str,
    id: Option<i64>,
) -> Result<Value, String> {
    let (key, secret) = youdao_keys(&st.home);
    if key.is_empty() || secret.is_empty() {
        return Ok(json!({"status":"MISSING_CREDENTIALS"}));
    }
    let acct = journal::sha(format!("{key}:{secret}"));
    let digest = journal::sha(format!("erase-v3:angle1:{hash}:{acct}"));
    let root = st.home.join("youdao-erase");
    fs::create_dir_all(&root).map_err(|e| format!("擦除缓存目录不可用：{e}"))?;
    let _lock = journal::hold(&root.join(format!("{digest}.lock")), Duration::from_secs(2))
        .map_err(|e| format!("擦除缓存锁不可用：{e}"))?;
    let marker = root.join(format!("{digest}.json"));
    let receipt = root.join(format!("{digest}.response.json"));
    let output = root.join(format!("{digest}.png"));
    let mut state =
        json!({"original_sha256":hash,"status":"UNKNOWN","started_at":wall_now(),"reused":false});
    if marker.exists() {
        state = serde_json::from_slice(&fs::read(&marker).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        if state["status"] == "CLEANED"
            && fs::read(&output).is_ok_and(|b| state["processed_sha256"] == journal::sha(b))
        {
            state["reused"] = true.into();
            return Ok(state);
        }
        if receipt.is_file() {
            let response = serde_json::from_slice(&fs::read(receipt).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            clean_png::finish(ocr, &response, &mut state, &output, wall_now)
                .map_err(|e| e.to_string())?;
            save_receipt(&marker, &state)?;
        }
        state["reused"] = true.into();
        return Ok(state);
    }
    let original = fs::read(path).map_err(|e| e.to_string())?;
    if journal::sha(&original) != hash {
        return Err("原图已变化，按新图重新处理".into());
    }
    let encoded = STANDARD.encode(upload::youdao_upload(&original).map_err(|e| e.to_string())?);
    if encoded.len() >= 5_000_000 {
        return Ok(json!({"status":"IMAGE_TOO_LARGE"}));
    }
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let salt = nonce.iter().map(|v| format!("{v:02x}")).collect::<String>();
    let time = (wall_now() as u64).to_string();
    let signed = if encoded.len() <= 20 {
        encoded.clone()
    } else {
        format!(
            "{}{}{}",
            &encoded[..10],
            encoded.len(),
            &encoded[encoded.len() - 10..]
        )
    };
    let sig = journal::sha(format!("{key}{signed}{salt}{time}{secret}"));
    let payload = form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("q", encoded.as_str()),
            ("appKey", &key),
            ("salt", &salt),
            ("curtime", &time),
            ("sign", &sig),
            ("signType", "v3"),
            ("angle", "1"),
        ])
        .finish();
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(
            st.values["youdao_timeout_seconds"]
                .as_u64()
                .unwrap_or(30)
                .max(1),
        ))
        .build()
        .map_err(|e| e.to_string())?;
    save_receipt(&marker, &state)?;
    let finish = (|| -> Result<(), String> {
        let response = client
            .post("https://openapi.youdao.com/ocr_writing_erase")
            .header(
                "Content-Type",
                "application/x-www-form-urlencoded; charset=utf-8",
            )
            .body(payload)
            .send()
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        response
            .take(16_000_001)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 16_000_000 {
            return Err("有道响应超出大小限制".into());
        }
        let value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let mut usage = Usage::new(&st.home);
        if let Some(id) = id {
            usage = usage.for_question(id);
        }
        usage.record("youdao", "erase", "", &Default::default());
        save_receipt(&receipt, &value)?;
        clean_png::finish(ocr, &value, &mut state, &output, wall_now).map_err(|e| e.to_string())
    })();
    if let Err(e) = finish {
        state["error"] = e.into();
    }
    save_receipt(&marker, &state)?;
    Ok(state)
}
