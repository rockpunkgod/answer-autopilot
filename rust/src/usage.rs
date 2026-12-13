//! Monthly usage receipts shared by the worker and the workbench.
use chrono::{Local, TimeZone};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;
#[cfg(not(windows))]
use std::time::SystemTime;

#[cfg(windows)]
mod writer;

static WRITE_LOCK: Mutex<()> = Mutex::new(());
const COUNTERS: [&str; 5] = ["prompt", "hit", "miss", "output", "reasoning"];

fn now() -> f64 {
    let t = Local::now();
    t.timestamp() as f64 + f64::from(t.timestamp_subsec_nanos()) / 1e9
}

fn month_file(timestamp: f64) -> Option<String> {
    let time = Local.timestamp_opt(timestamp.floor() as i64, 0).single()?;
    Some(format!("usage-{}.jsonl", time.format("%Y-%m")))
}

fn short_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))[..32].to_owned()
}

/// Fingerprint opaque UTF-8 bytes, including prefixes that end mid-character.
pub fn prompt_blocks(messages: &[Value]) -> Option<Value> {
    let mut blocks = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let content = message.get("content")?;
        let single;
        let parts = if let Some(text) = content.as_str() {
            single = [json!({"type":"text","text":text})];
            single.as_slice()
        } else {
            content.as_array()?.as_slice()
        };
        for part in parts {
            let kind = part["type"].as_str()?;
            let value = match kind {
                "text" => part["text"].as_str()?,
                "image_url" => part["image_url"]["url"].as_str()?,
                _ => return None,
            };
            let bytes = value.as_bytes();
            let mut marks = Map::new();
            if kind == "text" {
                for length in [512, 2048, 8192] {
                    if length < bytes.len() {
                        marks.insert(length.to_string(), short_sha256(&bytes[..length]).into());
                    }
                }
            }
            marks.insert(bytes.len().to_string(), short_sha256(bytes).into());
            blocks.push(json!([index, message["role"], kind, bytes.len(), marks]));
        }
    }
    Some(blocks.into())
}

fn integer(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(b) => Some(json!(i64::from(*b))),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(value.clone()),
        Value::Number(n) => Some(json!(n.as_f64()?.trunc() as i64)),
        _ => None,
    }
}

// Share only the open append handle across a burst of calls from one job.
// No receipt bytes are buffered. Reopen after a gap, rotation or truncation.
struct MonthlyWriter {
    path: PathBuf,
    file: File,
    #[cfg(not(windows))]
    created: Option<SystemTime>,
    #[cfg(windows)]
    target: Option<writer::Target>,
    len: u64,
    opened: Instant,
}

impl MonthlyWriter {
    fn current(&self, path: &std::path::Path) -> bool {
        if self.path != path || self.opened.elapsed().as_secs() != 0 {
            return false;
        }
        #[cfg(windows)]
        {
            self.target.as_ref().is_some_and(|t| t.current(&self.file, self.len))
        }
        #[cfg(not(windows))]
        {
            self.created.is_some() && path.metadata().is_ok_and(|m| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if !self.file.metadata().is_ok_and(|f| (m.dev(), m.ino()) == (f.dev(), f.ino())) {
                        return false;
                    }
                }
                m.len() == self.len && m.created().ok() == self.created
            })
        }
    }
}

/// Clone a ticket-specific handle into nested jobs. A service-level handle
/// records null ticket IDs, including after a ticket's workers have finished.
#[derive(Clone)]
pub struct Usage {
    data_dir: PathBuf,
    question_id: Option<i64>,
    writer: Arc<Mutex<Option<MonthlyWriter>>>,
}

impl Usage {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            question_id: None,
            writer: Arc::default(),
        }
    }

    pub fn for_question(&self, question_id: i64) -> Self {
        Self {
            data_dir: self.data_dir.clone(),
            question_id: Some(question_id),
            writer: self.writer.clone(),
        }
    }

    pub fn record(&self, provider: &str, purpose: &str, model: &str, numbers: &Map<String, Value>) {
        self.record_at(now(), provider, purpose, model, numbers, None);
    }

    pub fn record_at(
        &self,
        at: f64,
        provider: &str,
        purpose: &str,
        model: &str,
        numbers: &Map<String, Value>,
        blocks: Option<Value>,
    ) {
        let Some(month) = month_file(at) else { return };
        let at = format!("{at:.1}").parse::<f64>().unwrap_or(at);
        let mut row = json!({
            "at":at, "question_id":self.question_id, "provider":provider, "purpose":purpose, "model":model
        });
        for (key, value) in numbers {
            if let Some(value) = integer(value) {
                row[key] = value;
            }
        }
        if let Some(blocks) = blocks {
            row["prompt_blocks"] = blocks;
        }
        let Ok(mut bytes) = serde_json::to_vec(&row) else {
            return;
        };
        bytes.extend_from_slice(if cfg!(windows) { b"\r\n" } else { b"\n" });
        let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.data_dir.join(month);
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if !writer.as_ref().is_some_and(|w| w.current(&path)) {
            *writer = None;
            let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
                return;
            };
            let Ok(info) = file.metadata() else {
                let _ = file.write_all(&bytes);
                return;
            };
            *writer = Some(MonthlyWriter {
                #[cfg(windows)]
                target: writer::Target::capture(&path, &file, &info),
                #[cfg(not(windows))]
                created: info.created().ok(),
                path,
                file,
                len: info.len(),
                opened: Instant::now(),
            });
        }
        if let Some(w) = writer.as_mut() {
            if w.file.write_all(&bytes).is_ok() {
                w.len += bytes.len() as u64;
            } else {
                *writer = None;
            }
        }
    }

    pub fn deepseek(&self, model: &str, value: &Value, purpose: &str, messages: &[Value]) {
        self.deepseek_at(now(), model, value, purpose, messages);
    }

    pub fn deepseek_at(
        &self,
        at: f64,
        model: &str,
        value: &Value,
        purpose: &str,
        messages: &[Value],
    ) {
        let billing = &value["usage"];
        let fields = [
            ("prompt", &billing["prompt_tokens"]),
            ("hit", &billing["prompt_cache_hit_tokens"]),
            ("miss", &billing["prompt_cache_miss_tokens"]),
            ("output", &billing["completion_tokens"]),
            (
                "reasoning",
                &billing["completion_tokens_details"]["reasoning_tokens"],
            ),
        ];
        let mut numbers = Map::new();
        for (key, v) in fields {
            let value = match v {
                Value::Null => json!(0),
                Value::String(s) if s.is_empty() => json!(0),
                Value::Array(a) if a.is_empty() => json!(0),
                Value::Object(m) if m.is_empty() => json!(0),
                other => other.clone(),
            };
            numbers.insert(key.into(), value);
        }
        let blocks = if !messages.is_empty() && matches!(purpose, "classify" | "answer") {
            prompt_blocks(messages)
        } else {
            None
        };
        self.record_at(at, "deepseek", purpose, model, &numbers, blocks);
    }

    pub fn lines(&self, since: f64) -> Vec<Value> {
        self.lines_at(since, now())
    }

    pub fn lines_at(&self, since: f64, now: f64) -> Vec<Value> {
        let mut rows = Vec::new();
        self.for_each_recent(since, now, |row| rows.push(row));
        rows
    }

    fn for_each_recent(&self, since: f64, now: f64, mut visit: impl FnMut(Value)) {
        let mut months: Vec<_> = [since, now].into_iter().filter_map(month_file).collect();
        months.sort();
        months.dedup();
        let mut line = String::new();
        for month in months {
            let Ok(file) = File::open(self.data_dir.join(month)) else {
                continue;
            };
            let mut reader = BufReader::new(file);
            loop {
                line.clear();
                if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                    break;
                }
                if let Ok(row) = serde_json::from_str::<Value>(&line)
                    && row.is_object()
                    && row["at"].as_f64().unwrap_or(0.0) >= since
                {
                    visit(row);
                }
            }
        }
    }

    pub fn summary(&self, hours: f64) -> Value {
        self.summary_at(hours, now())
    }

    pub fn summary_at(&self, hours: f64, now: f64) -> Value {
        let mut result = json!({});
        self.for_each_recent(now - hours * 3600.0, now, |row| {
            let provider = row["provider"].as_str().unwrap_or("");
            let purpose = row["purpose"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("其他");
            let slot = &mut result[provider][purpose];
            slot["calls"] = (slot["calls"].as_i64().unwrap_or(0) + 1).into();
            for key in COUNTERS {
                if let Some(n) = row.get(key).and_then(Value::as_i64) {
                    slot[key] = (slot[key].as_i64().unwrap_or(0) + n).into();
                }
            }
        });
        result
    }
}

/// Render the existing workbench label across its selected purposes.
pub fn describe(
    summary: &Value,
    provider: &str,
    only: Option<&[&str]>,
    besides: &[&str],
    label: &str,
) -> String {
    let Some(slots) = summary[provider].as_object() else {
        return String::new();
    };
    let mut calls = 0i128;
    let mut prompt = 0i128;
    let mut hit = 0i128;
    let mut output = 0i128;
    for (purpose, counters) in slots {
        if only.is_some_and(|v| !v.contains(&purpose.as_str()))
            || besides.contains(&purpose.as_str())
        {
            continue;
        }
        let count = |k: &str| i128::from(counters[k].as_i64().unwrap_or(0));
        calls += count("calls");
        prompt += count("prompt");
        hit += count("hit");
        output += count("output");
    }
    if calls == 0 {
        return String::new();
    }
    let base = format!("{label}近 24 小时 {calls} 次");
    if provider != "deepseek" {
        return base;
    }
    let share = if prompt == 0 {
        String::new()
    } else {
        format!("，其中缓存命中 {}%", (hit * 100).div_euclid(prompt))
    };
    format!(
        "{base}，输入 {}k token{share}，输出 {}k",
        prompt.div_euclid(1000),
        output.div_euclid(1000)
    )
}
