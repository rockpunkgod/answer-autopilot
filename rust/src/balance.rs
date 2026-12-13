//! UI-safe balance snapshots and browser-synchronized quota receipts.
use crate::{
    config::Settings,
    cursor::ledger::{kv, put},
    history_api::ApiError,
    settings_view::key,
};
use bigdecimal::{BigDecimal, Signed, Zero};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use reqwest::{blocking::Client, redirect::Policy};
use rusqlite::{Connection, Transaction};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    str::FromStr,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

pub const U2_SYNC: &str = "/api/balances/u2-sync";
pub const EXTENSION: &str = "chrome-extension://pdledbgpfgicbmalcllociodicocedpd";
fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn stamp(now: DateTime<Utc>) -> String {
    now.with_timezone(&Local)
        .to_rfc3339_opts(SecondsFormat::Secs, false)
}
fn amount(v: &Value) -> Option<(BigDecimal, bool)> {
    let token = match v {
        Value::String(s) => s.trim().replace('_', ""),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let n = BigDecimal::from_str(&token).ok()?;
    Some((n, token.starts_with('-')))
}
fn fixed(n: &BigDecimal, negative: bool) -> String {
    let mut formatted = n.to_plain_string();
    if n.is_zero() && negative && !formatted.starts_with('-') {
        formatted.insert(0, '-')
    }
    formatted
}
fn money(v: &Value) -> Option<String> {
    let (n, negative) = amount(v)?;
    Some(fixed(&n, negative))
}
pub struct HttpBalance {
    pub status: u16,
    pub data: Vec<u8>,
}
/// Call only for the actual user's balance request. The shadow runner supplies a recorded response instead.
pub fn fetch_deepseek(key: &str) -> Result<HttpBalance, String> {
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get("https://api.deepseek.com/user/balance")
        .bearer_auth(key)
        .header("Accept", "application/json")
        .send()
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let mut data = Vec::new();
    response
        .take(100_001)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    Ok(HttpBalance { status, data })
}
pub type FetchBalance<'a> = dyn FnMut(&str) -> Result<HttpBalance, String> + 'a;

fn official(base: &str, host: &str) -> Option<String> {
    let (scheme, rest) = base.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let cut = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..cut];
    if authority != host && authority != format!("{host}:443") {
        return None;
    }
    Some(rest[cut..].to_owned())
}
fn deepseek(s: &Settings, key: &str, now: DateTime<Utc>, fetch: &mut FetchBalance<'_>) -> Value {
    let mut base = json!({"status":"UNAVAILABLE","message":"余额暂时无法查询","items":[],"updated_at":stamp(now),"console_url":"https://platform.deepseek.com/"});
    let mut error = |status: &str, message: String| {
        base["status"] = json!(status);
        base["message"] = json!(message);
        base.clone()
    };
    if key.is_empty() {
        return error("MISSING_CREDENTIALS", "请先配置 DeepSeek API 密钥".into());
    }
    if !official(
        s.values["deepseek_base_url"].as_str().unwrap_or(""),
        "api.deepseek.com",
    )
    .is_some_and(|path| matches!(path.trim_end_matches('/'), "" | "/v1"))
    {
        return error(
            "UNSUPPORTED",
            "当前使用自定义模型服务地址，请到对应服务商查看余额".into(),
        );
    }
    let Ok(response) = fetch(key) else {
        return error(
            "UNAVAILABLE",
            "DeepSeek 余额查询连接失败，请稍后刷新".into(),
        );
    };
    match response.status {
        401 | 403 => return error("AUTH_ERROR", "DeepSeek 密钥无效或无查询权限".into()),
        200 => {}
        status => {
            return error(
                "UNAVAILABLE",
                format!("DeepSeek 余额查询失败（HTTP {status}）"),
            );
        }
    };
    let parse = || {
        if response.data.len() > 100_000 {
            return None;
        }
        let value: Value = serde_json::from_slice(&response.data).ok()?;
        let available = value["is_available"].as_bool()?;
        let mut items = Vec::new();
        for row in value["balance_infos"].as_array()? {
            let currency = row.get("currency")?.as_str()?;
            items.push(json!({"currency":currency,"total":money(&row["total_balance"])?,
                "granted":money(&row["granted_balance"])?,"topped_up":money(&row["topped_up_balance"])?}));
        }
        Some((available, items))
    };
    let Some((available, items)) = parse() else {
        return error("UNAVAILABLE", "DeepSeek 余额返回格式无法识别".into());
    };
    base["status"] = json!("OK");
    base["is_available"] = json!(available);
    base["items"] = json!(items);
    base["message"] = json!(if available {
        "余额已更新"
    } else {
        "账户当前余额不足以调用 API"
    });
    base
}
fn live(
    db: &Connection,
    provider: &str,
    key: &str,
    label: &str,
    now: DateTime<Utc>,
    mut result: Value,
) -> Result<Value, ApiError> {
    if !key.is_empty()
        && let Some(live) = kv(db, &format!("balance:{provider}"))?
        && live["account"] == digest(key)
    {
        let at = DateTime::parse_from_rfc3339(live["updated_at"].as_str().unwrap_or(""))
            .map_err(|e| ApiError::bad(e.to_string()))?;
        let stale = now.signed_duration_since(at).num_milliseconds() > 180_000;
        result["status"] = json!(if stale { "STALE" } else { "OK" });
        result["items"] = json!([live["item"]]);
        result["updated_at"] = live["updated_at"].clone();
        result["message"] = json!(if stale {
            format!("{label}已超过三分钟未同步。请在启用余额同步扩展的浏览器中确认控制台登录状态。")
        } else {
            label.into()
        });
    }
    Ok(result)
}
fn u2(db: &Connection, s: &Settings, key: &str, now: DateTime<Utc>) -> Result<Value, ApiError> {
    let mut result = json!({"status":"CONSOLE_REQUIRED","items":[],"updated_at":null,"configured":!key.is_empty()});
    if key.is_empty() {
        result["status"] = json!("MISSING_CREDENTIALS");
        result["message"] = json!("请先配置 U2 Flash API 密钥");
        return Ok(result);
    }
    if official(
        s.values["u2_base_url"].as_str().unwrap_or(""),
        "maas-api.unisound.com",
    )
    .is_none()
    {
        result["status"] = json!("UNSUPPORTED");
        result["message"] = json!("请到当前模型服务商查看余额或剩余额度");
        return Ok(result);
    }
    if key.starts_with("tp-") {
        result["message"] = json!("等待已登录的云知声浏览器同步 U Plan 积分");
        result["console_url"] = json!("https://maas.unisound.com/admin/subscript");
        return live(db, "u2", key, "U Plan 每周剩余积分", now, result);
    }
    result["message"] = json!("账户余额和资源包用量请在云知声控制台查看");
    result["console_url"] = json!("https://maas.unisound.com/admin/plan/balance?model=u2-flash");
    Ok(result)
}
#[derive(Default)]
pub struct Cache {
    prior: Option<(String, Instant, Value)>,
}
impl Cache {
    pub fn snapshot(
        &mut self,
        db: &Connection,
        s: &Settings,
        now: DateTime<Utc>,
        refresh: bool,
        fetch: &mut FetchBalance<'_>,
    ) -> Result<Value, ApiError> {
        let key = key(&s.home, "deepseek.key", "DEEPSEEK_API_KEY");
        let identity = digest(&format!(
            "{}\0{}\0{key}",
            s.home.display(),
            s.values["deepseek_base_url"].as_str().unwrap_or("")
        ));
        let value = if !refresh
            && let Some((id, at, value)) = &self.prior
            && *id == identity
            && at.elapsed() < Duration::from_secs(300)
        {
            value.clone()
        } else {
            let value = deepseek(s, &key, now, fetch);
            self.prior = Some((identity, Instant::now(), value.clone()));
            value
        };
        let u2key = crate::settings_view::key(&s.home, "u2.key", "UNISOUND_API_KEY");
        Ok(json!({"deepseek":value,"u2":u2(db,s,&u2key,now)?}))
    }
}
fn adjusted(n: &BigDecimal) -> i64 {
    let (int, scale) = n.as_bigint_and_exponent();
    (int.to_string().trim_start_matches('-').len() as i64 - 1).saturating_sub(scale)
}
pub fn receive(
    tx: &Transaction,
    s: &Settings,
    path: &str,
    body: &Value,
    now: DateTime<Utc>,
) -> Result<(), ApiError> {
    let cap = BigDecimal::from(1_000_000_000_000i64);
    let (provider, hash, item) = match path {
        U2_SYNC => {
            let key = key(&s.home, "u2.key", "UNISOUND_API_KEY");
            let hash = digest(&key);
            let suffix = key
                .chars()
                .rev()
                .take(3)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>();
            let masked = digest(&format!(
                "tp-{}{suffix}",
                "*".repeat(key.chars().count().saturating_sub(6))
            ));
            let supplied = body["account"].as_str().unwrap_or("").as_bytes();
            if !key.starts_with("tp-")
                || !bool::from(hash.as_bytes().ct_eq(supplied) | masked.as_bytes().ct_eq(supplied))
            {
                return Err(ApiError::bad(
                    "云知声登录账号与工作台配置的 U Plan 密钥不一致",
                ));
            }
            let amounts = amount(&body["weekly_remaining"]).zip(amount(&body["weekly_total"]));
            let Some(((left, left_negative), (right, right_negative))) =
                amounts.filter(|((left, _), (right, _))| {
                    !left.is_negative()
                        && left <= right
                        && right <= &cap
                        && adjusted(left) >= -12
                        && adjusted(right) >= -12
                })
            else {
                return Err(ApiError::bad("无效的 U Plan 积分"));
            };
            let remaining = fixed(&left, left_negative);
            let total = fixed(&right, right_negative);
            (
                "u2",
                hash,
                json!({"currency":"积分","total":remaining,"limit":total}),
            )
        }
        _ => return Err(ApiError::bad("unknown provider")),
    };
    put(
        tx,
        &format!("balance:{provider}"),
        &json!({"account":hash,"updated_at":stamp(now),"item":item}),
    )?;
    Ok(())
}
