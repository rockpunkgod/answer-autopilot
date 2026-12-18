//! Explicit workbench provider tests and the streaming U2 client shared with grading.
use crate::{
    completion,
    config::{Settings, truthy},
    history_api::ApiError,
    settings_view::key,
    usage::Usage,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder};
use reqwest::Url;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fmt,
    io::{BufRead, BufReader},
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};
fn string<'a>(s: &'a Settings, k: &str) -> &'a str {
    s.values[k].as_str().unwrap_or("")
}
fn proxy(s: &Settings) -> Option<u16> {
    s.values["model_proxy_port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
}
fn secs(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 10.).round_ties_even() / 10.
}
#[derive(Debug)]
pub enum U2Error {
    Fatal(String),
    Retry(String),
}
impl fmt::Display for U2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fatal(s) | Self::Retry(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for U2Error {}
fn parse_stream(input: impl BufRead, deadline: Instant) -> Result<String, U2Error> {
    let mut done = false;
    let mut cut = false;
    let mut text = String::new();
    for bytes in input.split(b'\n') {
        if Instant::now() > deadline {
            return Err(U2Error::Retry("TimeoutError".into()));
        }
        let buffer = bytes.map_err(|_| U2Error::Retry("URLError".into()))?;
        let line = String::from_utf8_lossy(&buffer);
        let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data == "[DONE]" {
            done = true;
            break;
        }
        let v: Value =
            serde_json::from_str(data).map_err(|_| U2Error::Retry("JSONDecodeError".into()))?;
        for choice in v["choices"].as_array().into_iter().flatten() {
            if let Some(s) = choice["delta"]["content"].as_str() {
                text.push_str(s)
            }
            match choice["finish_reason"].as_str() {
                Some("stop") => done = true,
                Some(s) if !s.is_empty() => cut = true,
                _ => {}
            }
        }
    }
    if done && !cut && !text.trim().is_empty() {
        return Ok(text);
    }
    Err(U2Error::Retry(
        if done && !cut {
            "EMPTY_COMPLETION"
        } else {
            "U2_INCOMPLETE_STREAM"
        }
        .into(),
    ))
}
pub fn u2_chat(
    s: &Settings,
    messages: &[Value],
    timeout: Option<Duration>,
    effort: Option<&str>,
    attempts: u32,
) -> Result<String, U2Error> {
    let key = key(&s.home, "u2.key", "UNISOUND_API_KEY");
    if key.is_empty() {
        return Err(U2Error::Fatal("U2_API_KEY_MISSING".into()));
    }
    let model = string(s, "u2_model");
    let base = string(s, "u2_base_url");
    let timeout = timeout.unwrap_or_else(|| {
        Duration::from_secs_f64(
            s.values["u2_timeout_seconds"]
                .as_f64()
                .unwrap_or(300.)
                .max(1.),
        )
    });
    let effort = effort
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| string(s, "u2_reasoning_effort"));
    let mut body = json!({"model":model,"messages":messages,"stream":true});
    if !effort.is_empty() {
        body["reasoning_effort"] = json!(effort)
    }
    let req = completion::Prepared {
        url: Url::parse(&format!("{}/chat/completions", base.trim_end_matches('/')))
            .map_err(|_| U2Error::Fatal("U2 API 地址无效".into()))?,
        body: completion::wire_json(&body).into_bytes(),
        uses_images: false,
    };
    let opts = completion::Options {
        base,
        model,
        json_mode: false,
        max_tokens: None,
        proxy_port: proxy(s),
        timeout,
        attempts,
        purpose: "",
        effort: None,
        temperature: None,
    };
    let log = super::log::Log::new(&s.home);
    let mut last = U2Error::Retry("U2_FAILED".into());
    for attempt in 1..=attempts {
        let deadline = Instant::now() + timeout;
        let fetch = (|| {
            let transport = |e: reqwest::Error| {
                U2Error::Retry(
                    if e.is_timeout() {
                        "TimeoutError"
                    } else {
                        "URLError"
                    }
                    .into(),
                )
            };
            let res = completion::client(&req, &opts)
                .map_err(transport)?
                .post(req.url.clone())
                .bearer_auth(&key)
                .header("Content-Type", "application/json")
                .body(req.body.clone())
                .send()
                .map_err(transport)?;
            if !res.status().is_success() {
                let code = res.status().as_u16();
                let name = format!("HTTP_{code}");
                return Err(if code < 500 && !matches!(code, 408 | 425 | 429) {
                    U2Error::Fatal(name)
                } else {
                    U2Error::Retry(name)
                });
            }
            parse_stream(BufReader::new(res), deadline)
        })();
        match fetch {
            Ok(v) => return Ok(v),
            Err(e @ U2Error::Fatal(_)) => return Err(e),
            Err(e) => last = e,
        }
        log.write(
            "WARNING",
            "model",
            &format!("U2 {model} attempt {attempt} failed: {last}"),
        );
        if attempt < attempts {
            thread::sleep(Duration::from_secs(3 * attempt as u64))
        }
    }
    Err(last)
}
fn deepseek(
    s: &Settings,
    model: &str,
    messages: &[Value],
    timeout: u64,
    purpose: &str,
) -> Result<String, String> {
    let base = string(s, "deepseek_base_url");
    let key = key(&s.home, "deepseek.key", "DEEPSEEK_API_KEY");
    let opts = completion::Options {
        base,
        model,
        json_mode: false,
        max_tokens: None,
        proxy_port: proxy(s),
        timeout: Duration::from_secs(timeout),
        attempts: 1,
        purpose,
        effort: None,
        temperature: None,
    };
    let log = super::log::Log::new(&s.home);
    completion::chat(
        &opts,
        messages,
        &key,
        &Usage::new(&s.home),
        |model, n, reason| {
            log.write(
                "WARNING",
                "model",
                &format!("DeepSeek {model} attempt {n} failed: {reason}"),
            )
        },
    )
}
static GLYPHS: LazyLock<image::GrayImage> = LazyLock::new(|| {
    image::load_from_memory(include_bytes!("../../resources/probe-glyphs.png"))
        .unwrap()
        .to_luma8()
});
pub fn vision_challenge() -> Result<([String; 2], Value), String> {
    let mut lines = [String::new(), String::new()];
    let mut image = RgbImage::from_pixel(440, 140, Rgb([255; 3]));
    // Baseline Pillow's 28 px default font, atlas cells on a white background.
    let advances = [
        16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 18, 18, 19, 20, 17, 16,
    ];
    for (line, y) in lines.iter_mut().zip([20, 64]) {
        let mut bytes = [0; 4];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let mut x = 20;
        for code in bytes.into_iter().flat_map(|b| [b >> 4, b & 15]) {
            line.push(b"0123456789ABCDEF"[code as usize] as char);
            for dy in 0..40 {
                for dx in 0..32 {
                    let px = GLYPHS.get_pixel(code as u32 * 32 + dx, dy).0[0];
                    if px != 255 {
                        image.put_pixel(x + dx, y + dy, Rgb([px; 3]))
                    }
                }
            }
            x += advances[code as usize];
        }
    }
    let mut jpeg = vec![];
    JpegEncoder::new_with_quality(&mut jpeg, 88)
        .encode_image(&image)
        .map_err(|e| e.to_string())?;
    let content = json!([{"type":"text","text":"逐行抄写图中的两行字符。"},{"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{}",STANDARD.encode(jpeg))}}]);
    Ok((lines, json!({"role":"user","content":content})))
}
pub fn vision_model(s: &Settings) -> &str {
    let v = string(s, "writing_vision_model").trim();
    if v.is_empty() {
        string(s, "answer_model")
    } else {
        v
    }
}
/// Whether the photo reads once sent to U2-Flash go to the answer model's vision (AA-195).
/// That is the default; only "u2-flash" keeps U2. A stored "u2" is the default one release
/// wrote into saved settings, never a choice, so it counts as unset. Pictures may only go to
/// the official DeepSeek address: with any other address configured, U2 stays in use.
pub fn reads_with_deepseek(s: &Settings) -> bool {
    string(s, "mark_reader") != "u2-flash"
        && matches!(
            string(s, "deepseek_base_url").trim_end_matches('/'),
            "https://api.deepseek.com" | "https://api.deepseek.com/v1"
        )
}
pub fn reader_model(s: &Settings) -> &str {
    if reads_with_deepseek(s) { vision_model(s) } else { string(s, "u2_model") }
}
pub fn reader_name(s: &Settings) -> &'static str {
    if reads_with_deepseek(s) { "DeepSeek" } else { "U2-Flash" }
}
/// One photo read with the prompts written for U2-Flash. Copying what is on a page
/// needs little deliberation, so only a request for high effort gets it. Two such readings
/// of one photo are independent samples, which a read-twice-and-compare check relies on.
pub fn deepseek_look(
    s: &Settings,
    usage: &Usage,
    messages: &[Value],
    timeout: Option<Duration>,
    effort: Option<&str>,
    attempts: u32,
    purpose: &str,
) -> Result<String, String> {
    let wanted = effort.filter(|e| !e.is_empty()).unwrap_or_else(|| string(s, "u2_reasoning_effort"));
    let effort = match wanted {
        "high" | "xhigh" | "max" => "high",
        _ => "low",
    };
    let timeout = timeout.unwrap_or_else(|| {
        Duration::from_secs_f64(s.values["u2_timeout_seconds"].as_f64().unwrap_or(300.).max(1.))
    });
    look(s, usage, messages, (timeout, attempts, purpose), effort, None)
}
/// One reading of a photo that should come out the same every time: thinking off and the
/// sampling temperature at 0. At the service default of 1, two readings of the same graded
/// page listed different wrong questions on 6 pages in 8 (AA-195).
pub fn steady_look(
    s: &Settings,
    usage: &Usage,
    messages: &[Value],
    timeout: Duration,
    attempts: u32,
    purpose: &str,
) -> Result<String, String> {
    look(s, usage, messages, (timeout, attempts, purpose), STEADY.0, STEADY.1)
}
/// What makes a reading steady: no thinking, and the most likely token each time.
pub const STEADY: (&str, Option<f64>) = ("none", Some(0.));
pub fn look_options<'a>(
    s: &'a Settings,
    (timeout, attempts, purpose): (Duration, u32, &'a str),
    effort: &'a str,
    temperature: Option<f64>,
) -> completion::Options<'a> {
    completion::Options {
        base: string(s, "deepseek_base_url"),
        model: vision_model(s),
        json_mode: false,
        max_tokens: None,
        proxy_port: proxy(s),
        timeout,
        attempts: attempts.max(1),
        purpose,
        effort: Some(effort),
        temperature,
    }
}
fn look(
    s: &Settings,
    usage: &Usage,
    messages: &[Value],
    limits: (Duration, u32, &str),
    effort: &str,
    temperature: Option<f64>,
) -> Result<String, String> {
    let opts = look_options(s, limits, effort, temperature);
    let log = super::log::Log::new(&s.home);
    completion::chat(&opts, messages, &key(&s.home, "deepseek.key", "DEEPSEEK_API_KEY"), usage, |model, n, why| {
        log.write("WARNING", "model", &format!("DeepSeek {model} look attempt {n} failed: {why}"))
    })
}
pub fn probe_vision(s: &Settings) -> Result<bool, String> {
    if !matches!(
        string(s, "deepseek_base_url").trim_end_matches('/'),
        "https://api.deepseek.com" | "https://api.deepseek.com/v1"
    ) {
        return Ok(false);
    }
    let (codes, msg) = vision_challenge()?;
    let reply = deepseek(s, vision_model(s), &[msg], 90, "probe_vision")?.to_uppercase();
    Ok(codes.iter().all(|s| reply.contains(s)))
}
pub fn test_deepseek(s: &Settings, db: &Connection) -> Result<Value, ApiError> {
    let t = Instant::now();
    let ping = deepseek(
        s,
        string(s, "classify_model"),
        &[json!({"role":"user","content":"回复：ok"})],
        30,
        "ping",
    );
    let mut reply = match ping {
        Ok(r) => r,
        Err(e) => return Ok(json!({"ok":false,"seconds":secs(t),"error":e})),
    };
    let mut writing = Value::Null;
    if truthy(&s.values["writing_vision"]) {
        let capable = probe_vision(s).unwrap_or(false);
        let status = json!({"model":vision_model(s),"base_url":string(s,"deepseek_base_url"),"available":capable,"checked_at":chrono::Utc::now().timestamp_micros() as f64/1e6});
        db.execute("INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params!["writing_vision_status",status.to_string()])?;
        reply += if capable {
            " · 作文原图可读"
        } else {
            " · 作文使用文字识别"
        };
        writing = json!(capable);
    }
    Ok(
        json!({"ok":true,"seconds":secs(t),"reply":reply.chars().take(60).collect::<String>(),"writing":writing}),
    )
}
pub fn test_u2(s: &Settings) -> Value {
    let t = Instant::now();
    match u2_chat(
        s,
        &[json!({"role":"user","content":"回复：ok"})],
        Some(Duration::from_secs(60)),
        Some("none"),
        1,
    ) {
        Ok(v) => {
            Usage::new(&s.home).record("u2","ping",string(s,"u2_model"),&Default::default());
            json!({"ok":true,"seconds":secs(t),"reply":v.chars().take(60).collect::<String>()})
        }
        Err(e) => json!({"ok":false,"seconds":secs(t),"error":e.to_string()}),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_split_stream_and_rejects_truncated_answers() {
        let run = |s: &str| {
            parse_stream(s.as_bytes(), Instant::now() + Duration::from_secs(1))
                .map_err(|e| e.to_string())
        };
        assert_eq!(
            run(
                "data: {\"choices\":[{\"delta\":{\"content\":\"完\"}}]}\ndata: {\"choices\":[{\"delta\":{\"content\":\"整\"},\"finish_reason\":\"stop\"}]}\n"
            ),
            Ok("完整".into())
        );
        assert_eq!(
            run(
                "data: {\"choices\":[{\"delta\":{\"content\":\"一半\"},\"finish_reason\":\"length\"}]}\ndata: [DONE]\n"
            ),
            Err("U2_INCOMPLETE_STREAM".into())
        );
    }
}
