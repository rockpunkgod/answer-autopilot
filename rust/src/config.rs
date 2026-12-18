//! Workbench settings stored under ANSWER_AUTOPILOT_HOME.
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tempfile::NamedTempFile;

static DEFAULTS: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("settings_defaults.json")).expect("built-in settings")
});
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^@\s,，;；]+@[^@\s,，;；]+\.[^@\s,，;；]+$").unwrap());
static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\w+://").unwrap());
static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9.-]+$").unwrap());
static OLLAMA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^http://(?:(?::?@)?(?:127\.0\.0\.1|localhost|\[::1\]))(?::[^/?#@]*)?/?\??#?$")
        .unwrap()
});

pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
pub(crate) fn spelling(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(v) => {
            if *v {
                "True".into()
            } else {
                "False".into()
            }
        }
        Value::Null => "None".into(),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", py_repr(&json!(k)), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Number(n) => n.to_string(),
    }
}
fn py_repr(value: &Value) -> String {
    if let Some(s) = value.as_str() {
        let quote = if s.contains('\'') && !s.contains('"') {
            '"'
        } else {
            '\''
        };
        format!(
            "{quote}{}{quote}",
            s.replace('\\', "\\\\")
                .replace(quote, &format!("\\{quote}"))
                .replace('\n', "\\n")
                .replace('\r', "\\r")
                .replace('\t', "\\t")
        )
    } else {
        spelling(value)
    }
}
fn optional_text(value: &Value) -> String {
    if truthy(value) {
        spelling(value)
    } else {
        String::new()
    }
}
fn ty(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Object(_) => "dict",
        Value::Array(_) => "list",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "str",
    }
}
fn integer(value: &Value) -> Result<i64, String> {
    if let Some(n) = value.as_i64() {
        return Ok(n);
    }
    if let Some(n) = value.as_f64() {
        return Ok(n.trunc() as i64);
    }
    if let Some(b) = value.as_bool() {
        return Ok(i64::from(b));
    }
    if let Some(s) = value.as_str() {
        let token = s.trim();
        let digits = token.strip_prefix(['+', '-']).unwrap_or(token);
        if digits
            .split('_')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            && let Ok(n) = token.replace('_', "").parse()
        {
            return Ok(n);
        }
        return Err(format!(
            "invalid literal for int() with base 10: {}",
            py_repr(value)
        ));
    }
    Err(format!(
        "int() argument must be a string, a bytes-like object or a real number, not '{}'",
        ty(value)
    ))
}
fn float(value: &Value) -> Result<f64, String> {
    if let Some(n) = value.as_f64() {
        return Ok(n);
    }
    if let Some(b) = value.as_bool() {
        return Ok(if b { 1. } else { 0. });
    }
    if let Some(s) = value.as_str() {
        return s
            .trim()
            .parse()
            .map_err(|_| format!("could not convert string to float: {}", py_repr(value)));
    }
    Err(format!(
        "float() argument must be a string or a real number, not '{}'",
        ty(value)
    ))
}
fn enum_value(value: &Value, allowed: &[&str], message: &str) -> Result<Value, String> {
    if allowed.iter().any(|s| value == s) {
        Ok(value.clone())
    } else {
        Err(message.to_owned())
    }
}
fn port(value: &Value, min: i64, message: &str) -> Result<Value, String> {
    let n = if !truthy(value) && min == 0 {
        0
    } else {
        integer(value)?
    };
    if (min..=65535).contains(&n) {
        Ok(json!(n))
    } else {
        Err(message.to_owned())
    }
}

pub(crate) fn coerce(name: &str, value: &Value) -> Result<Value, String> {
    Ok(match name {
        "self_display_name" => json!(value.as_str().unwrap_or_default().trim()),
        "model_proxy_port" => return port(value, 0, "模型代理端口应在 0 到 65535 之间"),
        "remote_port" => return port(value, 1024, "手机访问端口应在 1024 到 65535 之间"),
        "mail_smtp_port" => return port(value, 0, "SMTP 端口应在 0 到 65535 之间（0 为自动）"),
        "weekend_duty_start" => {
            let s = optional_text(value);
            let s = s.trim();
            if s.is_empty() {
                return Ok(json!(""));
            }
            let pair = s
                .split_once(':')
                .and_then(|(h, m)| {
                    if h.len() > 2
                        || m.len() > 2
                        || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit())
                    {
                        return None;
                    }
                    Some((h.parse::<u8>().ok()?, m.parse::<u8>().ok()?))
                })
                .filter(|(h, m)| *h < 24 && *m < 60)
                .ok_or("周末作答开始时间请填 00:00 至 23:59 之间的时刻")?;
            json!(format!("{:02}:{:02}", pair.0, pair.1))
        }
        "writing_image_side" => json!(integer(value)?.clamp(512, 2048)),
        "writing_inventory_max_tokens" => json!(integer(value)?.clamp(24000, 32000)),
        "zyb_timeout_seconds" => json!(float(value)?.min(120.).max(1.)),
        "u2_timeout_seconds" => json!(float(value)?.min(600.).max(10.)),
        "history_recovery_pages" => json!(integer(value)?.max(30)),
        "local_model_timeout" => json!(float(value)?.min(180.).max(5.)),
        // Older clients may still submit a cloud reader. It can never select a
        // remote erase provider or silently opt a new installation into image retries.
        "print_reader" if matches!(value.as_str(), Some("youdao" | "assisted")) => json!("local"),
        "print_reader" => {
            return enum_value(value, &["local", "joint"], "印刷文字来源无效");
        }
        "paper_bank_mode" if value == "on" => json!("supplement"),
        "paper_bank_mode" => {
            return enum_value(value, &["off", "shadow", "supplement"], "原卷库模式无效");
        }
        "u2_reasoning_effort" => {
            return enum_value(
                &json!(spelling(value).trim().to_lowercase()),
                &["none", "minimal", "low", "medium", "high", "xhigh", "max"],
                "思考强度只能是 none / minimal / low / medium / high / xhigh / max",
            );
        }
        "mark_reader" => {
            return enum_value(
                &json!(spelling(value).trim().to_lowercase()),
                // "u2" is what 1.1.77 wrote as its default; it now means the default.
                &["deepseek", "u2-flash", "u2"],
                "看图模型只能是 deepseek / u2-flash",
            );
        }
        "answer_draft_effort" => {
            return enum_value(
                &json!(spelling(value).trim().to_lowercase()),
                &["low", "high"],
                "初稿思考档位只能是 low / high",
            );
        }
        "u2_base_url" => {
            let s = spelling(value);
            let s = s.trim().trim_end_matches('/');
            if !s.starts_with("https://") {
                return Err("U2 API 地址必须以 https:// 开头".into());
            }
            json!(s)
        }
        "mail_min_level" => {
            return enum_value(
                value,
                &["WARN", "ERROR"],
                "提醒级别只能是“警告和报错”或“只发报错”",
            );
        }
        "mail_smtp_host" => {
            let s = optional_text(value);
            let host = SCHEME.replace(s.trim(), "");
            let host = host.trim_matches('/');
            if !host.is_empty() && !HOST.is_match(host) {
                return Err("SMTP 服务器只填主机名，例如 smtp.qq.com".into());
            }
            json!(host)
        }
        "mail_address" | "mail_notice_to" => {
            let s = optional_text(value);
            let list: Vec<_> = s
                .split(|ch: char| ch.is_whitespace() || ",，;；".contains(ch))
                .filter(|s| !s.is_empty())
                .collect();
            if name == "mail_address" && list.len() > 1 {
                return Err("发信邮箱只填一个地址".into());
            }
            let bad: Vec<_> = list
                .iter()
                .copied()
                .filter(|s| !EMAIL.is_match(s))
                .collect();
            if !bad.is_empty() {
                return Err(format!("邮箱地址格式不对：{}", bad.join("、")));
            }
            json!(list.join(", "))
        }
        "local_model_url" => {
            let s = spelling(value);
            if !OLLAMA.is_match(&s) {
                return Err("请输入本机 Ollama 地址，例如 http://127.0.0.1:11434".into());
            }
            json!(s.trim_end_matches('/'))
        }
        "groups" | "staff_names" => {
            let items: Vec<String> = match value {
                Value::String(s) => s.split([',', '，', '\n']).map(str::to_owned).collect(),
                Value::Array(a) => a.iter().map(spelling).collect(),
                Value::Object(o) => o.keys().cloned().collect(),
                _ => return Err(format!("'{}' object is not iterable", ty(value))),
            };
            json!(
                items
                    .iter()
                    .map(|s: &String| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            )
        }
        "poll_seconds"
        | "settle_seconds"
        | "image_lookback_hours"
        | "segment_interval_seconds"
        | "answer_delay_seconds"
        | "resync_after_hours" => json!(float(value)?.max(0.)),
        "ack_deadline_minutes" | "answer_deadline_minutes" => {
            json!(float(value)?.min(240.).max(5.))
        }
        "max_message_chars" => {
            let n = integer(value)?;
            if n < 1 {
                return Err("单条消息字数上限必须大于零".into());
            }
            json!(n)
        }
        "min_chat_width" | "min_chat_height" => {
            let n = integer(value)?;
            if !(1..=i64::from(u32::MAX)).contains(&n) {
                return Err("聊天区尺寸下限必须为正整数".into());
            }
            json!(n)
        }
        "max_attempts" | "web_port" => json!(integer(value)?),
        _ if DEFAULTS.get(name).is_some_and(Value::is_boolean) => {
            if !value.is_boolean() {
                return Err("开关必须为开启或关闭".into());
            }
            value.clone()
        }
        _ => json!(spelling(value)),
    })
}

pub struct Settings {
    pub home: PathBuf,
    pub values: Map<String, Value>,
}

impl Settings {
    pub fn load(home: &Path) -> Self {
        let mut values = DEFAULTS.clone();
        if let Some(Value::Object(saved)) = fs::read(home.join("config.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
        {
            // An explicit opt-out on an older installation still means no
            // derivative image may be submitted for a second search.
            let legacy_erase = saved.get("youdao_erase_enabled").map(|v| v == true);
            for (name, v) in saved {
                if !values.contains_key(&name) {
                    continue;
                }
                let normalized = match name.as_str() {
                    "print_reader" if legacy_erase == Some(false) => json!("local"),
                    "print_reader" if legacy_erase == Some(true)
                        && matches!(v.as_str(), Some("youdao" | "assisted")) => json!("joint"),
                    "self_display_name" | "resync_after_hours" | "max_message_chars"
                    | "paper_bank_mode" | "print_reader" | "min_chat_width" | "min_chat_height" => {
                        match coerce(&name, &v) {
                            Ok(v) => v,
                            Err(_) => continue,
                        }
                    }
                    _ => v,
                };
                values.insert(name, normalized);
            }
        }
        if !truthy(&values["wecom_cache_root"]) {
            let profile = env::var_os("USERPROFILE")
                .or_else(|| env::var_os("HOME"))
                .map(PathBuf::from);
            let cache = profile.and_then(|p| {
                [
                    "OneDrive/文档/WXWork",
                    "Documents/WXWork",
                    "OneDrive/Documents/WXWork",
                ]
                .iter()
                .map(|s| s.split('/').fold(p.clone(), |path, component| path.join(component)))
                .find(|path| path.is_dir())
            });
            values.insert(
                "wecom_cache_root".into(),
                json!(cache.map(|p| p.display().to_string()).unwrap_or_default()),
            );
        }
        Self {
            home: home.to_path_buf(),
            values,
        }
    }

    pub fn initially_enabled(&self, group: &str) -> bool { truthy(&self.values["initially_enabled"][group]) }

    pub fn public(&self) -> Value {
        let mut public = self.values.clone();
        public.insert("data_dir".into(), json!(self.home));
        Value::Object(public)
    }

    pub fn min_chat_size(&self) -> (u32, u32) {
        (
            self.values["min_chat_width"].as_u64().unwrap_or(1000) as u32,
            self.values["min_chat_height"].as_u64().unwrap_or(700) as u32,
        )
    }

    pub fn save(&mut self, changes: &Map<String, Value>) -> Result<(), String> {
        let mut values = self.values.clone();
        for (key, value) in changes {
            if values.contains_key(key) && key != "initially_enabled" {
                values.insert(key.clone(), coerce(key, value)?);
            }
        }
        if changes.get("youdao_erase_enabled").is_some_and(|v| v != true) {
            values.insert("print_reader".into(), json!("local"));
        }
        // Keep each write wholly in this directory. Persist replaces the destination atomically.
        let mut staged = NamedTempFile::new_in(&self.home).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec_pretty(&values).map_err(|e| e.to_string())?;
        staged.write_all(&bytes).map_err(|e| e.to_string())?;
        staged
            .persist(self.home.join("config.json"))
            .map_err(|e| e.error.to_string())?;
        self.values = values;
        Ok(())
    }
}
