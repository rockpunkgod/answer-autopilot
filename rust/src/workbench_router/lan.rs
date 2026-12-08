//! Paired-phone HTTP boundary. Pairing and device updates are atomic across concurrent requests.
use super::{
    http::{LocalRequest, dispatch_as},
    *,
};
use crate::cursor::ledger::kv;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::io::Read;
use subtle::ConstantTimeEq;
pub struct Response {
    pub reply: Reply,
    pub headers: Vec<(&'static str, String)>,
}
impl From<Reply> for Response {
    fn from(reply: Reply) -> Self {
        Self {
            reply,
            headers: vec![],
        }
    }
}
fn hash(t: &str) -> String {
    format!("{:x}", Sha256::digest(t.as_bytes()))
}
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(failure)?;
    Ok(b)
}
fn pair(app: &mut Workbench, body: &Value, rt: &Runtime) -> Result<String> {
    let tx = app
        .store
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = time(rt);
    let mut pending = kv(&tx, "remote:pairing")?.unwrap_or_default();
    if pending["expires"].as_f64().is_none_or(|v| v < now) {
        return Err(bad("配对码已过期，请在电脑上重新生成"));
    }
    let tries = pending["tries"].as_u64().unwrap_or_default();
    if tries >= 5 {
        tx.execute("DELETE FROM kv WHERE key='remote:pairing'", [])?;
        tx.commit()?;
        return Err(bad("试错次数太多，配对码已作废，请在电脑上重新生成"));
    }
    let code = body["code"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| body["code"].to_string());
    if !bool::from(
        string(&pending, "hash")
            .as_bytes()
            .ct_eq(hash(code.trim()).as_bytes()),
    ) {
        pending["tries"] = json!(tries + 1);
        put(&tx, "remote:pairing", &pending)?;
        tx.commit()?;
        return Err(bad("配对码不对"));
    }
    let token = URL_SAFE_NO_PAD.encode(random::<32>()?);
    let name = string(body, "name")
        .trim()
        .chars()
        .take(30)
        .collect::<String>();
    let name = if name.is_empty() { "手机" } else { &name };
    let id = random::<4>()?
        .into_iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let mut devices = kv(&tx, "remote:devices")?
        .filter(|d| d.is_object())
        .unwrap_or_else(|| json!({}));
    devices[hash(&token)] = json!({"id":id,"name":name,"paired_at":now,"last_seen":now});
    tx.execute("DELETE FROM kv WHERE key='remote:pairing'", [])?;
    put(&tx, "remote:devices", &devices)?;
    event(&tx, rt, &format!("手机“{name}”已配对"), None, None)?;
    tx.commit()?;
    Ok(token)
}
fn who(app: &mut Workbench, req: &LocalRequest, rt: &Runtime) -> Result<Option<Value>> {
    let cookie = req.values("Cookie").first().copied().unwrap_or("");
    let Some(token) = cookie
        .split(';')
        .rev()
        .filter_map(|v| v.trim().split_once('='))
        .find_map(|(k, v)| (k == "ap_device").then_some(v.trim_matches('"')))
        .filter(|t| !t.is_empty())
    else {
        return Ok(None);
    };
    let key = hash(token);
    let mut devices = kv(app.store.connection(), "remote:devices")?.unwrap_or_default();
    if !devices[&key].is_object() {
        return Ok(None);
    }
    let now = time(rt);
    if now - devices[&key]["last_seen"].as_f64().unwrap_or_default() > 60. {
        let tx = app
            .store
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        devices = kv(&tx, "remote:devices")?.unwrap_or_default();
        if !devices[&key].is_object() {
            return Ok(None);
        }
        devices[&key]["last_seen"] = json!(now);
        put(&tx, "remote:devices", &devices)?;
        tx.commit()?;
    }
    Ok(Some(devices[&key].clone()))
}
fn error(status: u16, message: &str) -> ApiError {
    ApiError {
        status,
        message: message.into(),
    }
}
pub fn dispatch(
    app: &mut Workbench,
    req: &LocalRequest,
    reader: &mut dyn Read,
    rt: &Runtime,
    host: &mut dyn Host,
) -> Result<Response> {
    let path = req.target.split('?').next().unwrap_or("");
    let public = matches!(
        path,
        "/pair"
            | "/manifest.webmanifest"
            | "/icon-192.png"
            | "/icon-512.png"
            | "/apple-touch-icon.png"
    );
    if req.method == "OPTIONS" {
        return Err(error(403, "not allowed"));
    }
    if req.method == "GET" && matches!(path, cache_photos::LIST | cache_photos::THUMB) {
        return Err(error(403, "补收照片只能在电脑上操作"));
    }
    if req.method == "GET" && public {
        let (mime, bytes) = workbench_assets::get(
            &app.bundle.join("ui"),
            if path == "/pair" { "/pair.html" } else { path },
        )
        .map_err(failure)?
        .ok_or_else(not_found)?;
        return Ok(Reply {
            status: 200,
            mime,
            bytes,
        }
        .into());
    }
    if req.method == "POST" {
        if path == "/pair" {
            let n = req
                .values("Content-Length")
                .first()
                .copied()
                .unwrap_or("0")
                .parse::<u64>()
                .map_err(|_| bad("请求内容不对"))?;
            let mut b = vec![];
            reader
                .take(n.min(4096))
                .read_to_end(&mut b)
                .map_err(failure)?;
            let body: Value = if b.is_empty() {
                json!({})
            } else {
                serde_json::from_slice(&b)?
            };
            let token = pair(app, &body, rt)?;
            return Ok(Response {
                reply: Reply::json(json!({"ok":true})),
                headers: vec![(
                    "Set-Cookie",
                    format!(
                        "ap_device={token}; Max-Age=31536000; Path=/; HttpOnly; SameSite=Strict"
                    ),
                )],
            });
        }
        if matches!(
            path,
            "/api/key"
                | "/api/u2-key"
                | "/api/youdao-key"
                | "/api/mail-key"
                | "/api/system/open"
                | "/api/system/shortcut"
                | "/api/system/autostart"
                | "/api/service/stop"
                | "/api/remote/pair-code"
                | "/api/remote/forget"
        ) {
            return Err(error(403, "这个操作只能在电脑上做"));
        }
    }
    let who = who(app, req, rt)?;
    if req.method == "GET" && who.is_none() {
        if path.starts_with("/api/") {
            return Err(error(401, "这台设备还没配对"));
        }
        return Ok(Response {
            reply: Reply {
                status: 302,
                mime: "text/plain",
                bytes: vec![],
            },
            headers: vec![("Location", "/pair".into())],
        });
    }
    let auth = req
        .values("Host")
        .first()
        .copied()
        .unwrap_or("")
        .to_lowercase();
    let origins = req.values("Origin");
    let origin_ok = origins.is_empty() || origins == [format!("http://{auth}").as_str()];
    let denied = if matches!(req.target, balance::U2_SYNC | balance::YOUDAO_SYNC) {
        "Local requests or balance sync extension only"
    } else {
        "local requests only"
    };
    let Some(who) = who.filter(|_| {
        origin_ok && req.values("Sec-Fetch-Site").first().copied() != Some("cross-site")
    }) else {
        return Err(error(403, denied));
    };
    Ok(dispatch_as(app, req, reader, rt, host, &who)?.into())
}
