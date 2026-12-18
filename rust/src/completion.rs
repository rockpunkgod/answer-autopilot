//! Hosted completion request construction and receipt handling.
use crate::usage::Usage;
use reqwest::blocking::{Client, ClientBuilder};
use reqwest::redirect::Policy;
use reqwest::{Proxy, StatusCode, Url};
use serde::Serialize;
use serde_json::ser::Formatter;
use serde_json::{Value, json};
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::thread;
use std::time::Duration;

struct WireJson;
impl Formatter for WireJson {
    fn begin_array_value<W: Write + ?Sized>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_key<W: Write + ?Sized>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_value<W: Write + ?Sized>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

pub struct Options<'a> {
    pub base: &'a str,
    pub model: &'a str,
    pub json_mode: bool,
    pub max_tokens: Option<u64>,
    pub proxy_port: Option<u16>,
    pub timeout: Duration,
    pub attempts: u32,
    pub purpose: &'a str,
    /// DeepSeek thinking: "none" switches it off, "low" or "high" set its depth.
    /// None keeps the service default, which is high.
    pub effort: Option<&'a str>,
    /// Sampling temperature. The service default is 1, which makes two readings of one picture
    /// differ; 0 is for copying what a picture shows. It has no effect while thinking is on.
    pub temperature: Option<f64>,
}

pub struct Prepared {
    pub url: Url,
    pub body: Vec<u8>,
    pub uses_images: bool,
}

pub(crate) fn wire_json(value: &Value) -> String {
    let mut bytes = Vec::new();
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut bytes, WireJson,
        ))
        .expect("JSON values serialize into memory");
    String::from_utf8(bytes).expect("JSON serializer emits UTF-8")
}

pub fn prepare(opts: &Options<'_>, messages: &[Value]) -> Result<Prepared, String> {
    let uses_images = messages.iter().any(|m| m["content"].is_array());
    let base = opts.base.trim_end_matches('/');
    if uses_images
        && !matches!(
            base,
            "https://api.deepseek.com" | "https://api.deepseek.com/v1"
        )
    {
        return Err("作文原图服务地址不符".into());
    }
    let mut body = json!({"model":opts.model,"messages":messages,"stream":false});
    if let Some(max) = opts.max_tokens {
        body["max_tokens"] = max.into();
    }
    match opts.effort {
        // Copying what a page shows needs no deliberation.
        Some("none") => body["thinking"] = json!({"type":"disabled"}),
        Some(effort) => body["reasoning_effort"] = effort.into(),
        None => {}
    }
    if let Some(temperature) = opts.temperature {
        body["temperature"] = temperature.into();
    }
    if opts.json_mode {
        body["response_format"] = json!({"type":"json_object"});
    }
    let bytes = wire_json(&body).into_bytes();
    let url = Url::parse(&format!("{base}/chat/completions")).map_err(|e| e.to_string())?;
    Ok(Prepared {
        url,
        body: bytes,
        uses_images,
    })
}

pub(crate) fn client(prepared: &Prepared, opts: &Options<'_>) -> Result<Client, reqwest::Error> {
    let mut builder = ClientBuilder::new().timeout(opts.timeout);
    let allow_explicit_proxy = prepared.url.scheme() == "https"
        && prepared.url.port().is_none()
        && matches!(
            prepared.url.host_str(),
            Some("api.deepseek.com" | "maas-api.unisound.com")
        );
    if let Some(port) = opts.proxy_port.filter(|p| *p != 0 && allow_explicit_proxy) {
        builder = builder.no_proxy().redirect(Policy::none());
        if TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            Duration::from_secs(1),
        )
        .is_ok()
        {
            builder = builder.proxy(Proxy::https(format!("http://127.0.0.1:{port}"))?);
        }
    } else if prepared.uses_images {
        builder = builder.redirect(Policy::none());
    }
    builder.build()
}

enum Trouble {
    Fatal(String),
    Retry(String),
}

fn http_problem(code: StatusCode, vision: bool) -> Trouble {
    let reason = format!("HTTP_{}", code.as_u16());
    if matches!(code.as_u16(), 400 | 401 | 402 | 403 | 422) || (vision && code.as_u16() == 413) {
        Trouble::Fatal(reason)
    } else {
        Trouble::Retry(reason)
    }
}

fn content(receipt: &Value, capped: bool) -> Result<String, Trouble> {
    let choice = receipt["choices"]
        .get(0)
        .ok_or_else(|| Trouble::Retry("KeyError".into()))?;
    if capped && choice["finish_reason"] == "length" {
        return Err(Trouble::Fatal("LENGTH".into()));
    }
    let message = choice
        .get("message")
        .ok_or_else(|| Trouble::Retry("KeyError".into()))?;
    match message["content"].as_str() {
        Some(text) if !text.trim().is_empty() => Ok(text.into()),
        _ => Err(Trouble::Retry("EMPTY_COMPLETION".into())),
    }
}

pub fn chat(
    opts: &Options<'_>,
    messages: &[Value],
    key: &str,
    usage: &Usage,
    mut warning: impl FnMut(&str, u32, &str),
) -> Result<String, String> {
    let req = prepare(opts, messages)?;
    if key.trim().is_empty() {
        return Err("DEEPSEEK_API_KEY_MISSING".into());
    }
    let transport_error = |err: reqwest::Error| {
        Trouble::Retry(
            if err.is_timeout() {
                "TimeoutError"
            } else {
                "URLError"
            }
            .into(),
        )
    };
    let mut last = "DEEPSEEK_FAILED".to_owned();
    let mut delay = Duration::from_secs(5);
    for attempt in 1..=opts.attempts {
        let result = (|| {
            let response = client(&req, opts)
                .map_err(transport_error)?
                .post(req.url.clone())
                .header("Content-Type", "application/json")
                .bearer_auth(key)
                .body(req.body.clone())
                .send()
                .map_err(transport_error)?;
            if !response.status().is_success() {
                return Err(http_problem(response.status(), req.uses_images));
            }
            let bytes = response.bytes().map_err(transport_error)?;
            let receipt: Value = serde_json::from_slice(&bytes)
                .map_err(|_| Trouble::Retry("JSONDecodeError".into()))?;
            usage.deepseek(opts.model, &receipt, opts.purpose, messages);
            content(&receipt, opts.max_tokens.is_some())
        })();
        match result {
            Ok(text) => return Ok(text),
            Err(Trouble::Fatal(reason)) => return Err(reason),
            Err(Trouble::Retry(reason)) => last = reason,
        }
        warning(opts.model, attempt, &last);
        if attempt < opts.attempts {
            thread::sleep(delay);
            delay = delay.saturating_mul(3);
        }
    }
    Err(last)
}
