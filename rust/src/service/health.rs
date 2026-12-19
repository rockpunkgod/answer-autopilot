use crate::config::{Settings, coerce, truthy};
use chrono::{DateTime, Local, Utc};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

fn local_get(url: &str) -> Result<Value, (&'static str, String)> {
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| ("URLError", e.to_string()))?;
    let response = client
        .get(url)
        .send()
        .map_err(|e| ("URLError", e.to_string()))?;
    if !response.status().is_success() {
        return Err((
            "HTTPError",
            format!(
                "HTTP Error {}: {}",
                response.status().as_u16(),
                response.status().canonical_reason().unwrap_or("")
            ),
        ));
    }
    let bytes = response.bytes().map_err(|e| ("URLError", e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| ("JSONDecodeError", e.to_string()))
}
pub(crate) fn ollama(settings: &Settings) -> Value {
    let result=coerce("local_model_url",&settings.values["local_model_url"]).and_then(|v| {
        let data=local_get(&format!("{}/api/tags",v.as_str().unwrap_or(""))).map_err(|(_,e)|e)?;
        let names=data["models"].as_array().into_iter().flatten().map(|m|m["name"].clone()).collect::<Vec<_>>();
        let ok=names.contains(&settings.values["local_model"]);
        Ok(json!({"ok":ok,"models":names,"message":if ok {"本地模型已就绪"}else{"Ollama 已连接，但所选模型尚未安装"}}))
    });
    result.unwrap_or_else(|e| json!({"ok":false,"models":[],"message":"本地模型未连接","error":e}))
}
fn hm(t: &Value) -> String {
    t.as_f64()
        .and_then(|v| DateTime::<Utc>::from_timestamp(v.floor() as i64, 0))
        .map(|v| v.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_default()
}
pub(crate) fn search(home: &Path) -> Value {
    let service = match local_get("http://127.0.0.1:8080/healthz") {
        Ok(v) => v,
        Err((kind, _)) => {
            return json!({"ok":false,"online":false,"message":"搜题服务未连接，请启动本机作业帮搜题服务","error":kind});
        }
    };
    let state: Value = fs::read(home.join("zyb-search-check.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    search_status(&service, &state)
}
// Connection availability and result reliability are separate: a degraded result
// must not disable the very live searches that can demonstrate recovery.
pub(crate) fn search_status(service: &Value, state: &Value) -> Value {
    if *service != json!({"status":"ok","protocolVersion":"14.53.0"}) {
        return json!({"ok":false,"online":false,"message":"8080 端口的服务版本不匹配"});
    }
    let last = hm(&state["checked_at"]);
    if state["verdict"] == "degraded" {
        let since = if truthy(&state["since"]) {
            hm(&state["since"])
        } else {
            last.clone()
        };
        return json!({"ok":false,"online":true,"degraded":true,"message":format!("服务连着，但结果不可信：{since} 起，之前搜到过的原题也搜不到（最近一次复查 {last}，下次搜题时再查）")});
    }
    if state["verdict"] == "unknown"
        && let Some(reason) = state["reason"].as_str().filter(|v| !v.is_empty())
    {
        let prefix = if truthy(&state["since"]) {
            format!("此前已从 {} 起判为不可信；", hm(&state["since"]))
        } else {
            String::new()
        };
        if reason == "ZYB_LOGIN_REQUIRED" {
            return json!({"ok":false,"online":true,"message":format!("本机服务在线，但上游从 {} 起要求登录才给搜题结果，本机服务没有登录入口（最近一次 {last}）。答疑照常按原图进行。", hm(&state["since"]))});
        }
        return json!({"ok":false,"online":true,"message":format!("本机服务在线，{prefix}{last} 原题复查失败（{reason}）。搜题时按间隔复查。")});
    }
    json!({"ok":true,"online":true,"message":"搜题服务连接正常"})
}
#[derive(Default)]
pub(crate) struct Cache {
    value: Value,
    updated: Option<Instant>,
    busy: bool,
}
impl Cache {
    pub(crate) fn snapshot(shared: &Arc<Mutex<Self>>, s: &Settings) -> Value {
        let mut cache = shared.lock().unwrap();
        let previous = if cache.value.is_null() {
            json!({})
        } else {
            cache.value.clone()
        };
        if !cache.busy
            && cache
                .updated
                .is_none_or(|t| t.elapsed() > Duration::from_secs(60))
        {
            cache.busy = true;
            let shared = Arc::clone(shared);
            let s = Settings {
                home: s.home.clone(),
                values: s.values.clone(),
            };
            thread::spawn(move || {
                let at = Utc::now().timestamp_micros() as f64 / 1e6;
                let local = (truthy(&s.values["local_intent_enabled"])
                    || truthy(&s.values["semantic_review_enabled"]))
                .then(|| ollama(&s));
                let zyb = truthy(&s.values["zyb_enabled"]).then(|| search(&s.home));
                let mut c = shared.lock().unwrap();
                c.value = json!({"at":at,"local":local,"zyb":zyb});
                c.updated = Some(Instant::now());
                c.busy = false;
            });
        }
        previous
    }
}
