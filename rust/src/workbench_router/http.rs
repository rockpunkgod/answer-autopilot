//! Transport-facing local HTTP contract, shared by the service and the shadow listener.
use super::{ApiError, Host, Reply, Result, Runtime, Workbench, bad, balance, local_headers_valid};
use serde_json::{Value, json};
use std::io::Read;

pub struct LocalRequest<'a> {
    pub method: &'a str,
    pub target: &'a str,
    pub port: u16,
    pub headers: Vec<(&'a str, &'a str)>,
}
impl LocalRequest<'_> {
    pub(super) fn values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter_map(|(k, v)| k.eq_ignore_ascii_case(name).then_some(*v))
            .collect()
    }
    fn allowed(&self, extension: bool) -> bool {
        local_headers_valid(
            self.port,
            &self.values("Host"),
            &self.values("Origin"),
            self.values("Sec-Fetch-Site").first().copied(),
            extension,
        )
    }
    fn sync(&self) -> bool {
        self.target == balance::U2_SYNC
    }
    pub fn response_headers(&self, mime: &'static str) -> Vec<(&'static str, &'static str)> {
        let mut headers = vec![
            ("Content-Type", mime),
            ("Cache-Control", "no-store"),
            ("X-Frame-Options", "DENY"),
            ("Cross-Origin-Resource-Policy", "same-origin"),
        ];
        if self.sync() && self.allowed(true) {
            headers.extend([
                ("Access-Control-Allow-Origin", balance::EXTENSION),
                ("Access-Control-Allow-Methods", "POST"),
                ("Access-Control-Allow-Headers", "Content-Type"),
            ]);
            if self
                .values("Access-Control-Request-Private-Network")
                .first()
                == Some(&"true")
            {
                headers.push(("Access-Control-Allow-Private-Network", "true"));
            }
        }
        headers
    }
}
fn forbidden(message: &str) -> ApiError {
    ApiError {
        status: 403,
        message: message.to_owned(),
    }
}
pub fn dispatch(
    app: &mut Workbench,
    request: &LocalRequest,
    bytes: &mut dyn Read,
    rt: &Runtime,
    host: &mut dyn Host,
) -> Result<Reply> {
    let special = request.sync();
    let device = json!({"id":"local","name":"这台电脑"});
    if request.method == "OPTIONS" {
        return if special && request.allowed(true) {
            Ok(Reply::empty())
        } else {
            Err(forbidden("local requests only"))
        };
    }
    if !(request.allowed(false) || (request.method == "POST" && special && request.allowed(true))) {
        return Err(forbidden(if special && request.method == "POST" {
            "Local requests or balance sync extension only"
        } else {
            "local requests only"
        }));
    }
    dispatch_as(app, request, bytes, rt, host, &device)
}
pub(super) fn dispatch_as(
    app: &mut Workbench,
    request: &LocalRequest,
    bytes: &mut dyn Read,
    rt: &Runtime,
    host: &mut dyn Host,
    device: &Value,
) -> Result<Reply> {
    let special = request.sync();
    if request.method == "GET" {
        return app.get(request.target, device, rt, host);
    }
    if request.method != "POST" {
        return Err(ApiError {
            status: 501,
            message: format!("Unsupported method ('{}')", request.method),
        });
    }
    let size = request
        .values("Content-Length")
        .first()
        .copied()
        .filter(|s| !s.is_empty())
        .unwrap_or("0")
        .parse::<u64>()
        .map_err(|_| bad("请求内容不对"))?;
    if special && !(1..=65536).contains(&size) {
        return Err(bad("无效的余额数据大小"));
    }
    let mut raw = Vec::new();
    bytes
        .take(size)
        .read_to_end(&mut raw)
        .map_err(|e| bad(&e.to_string()))?;
    let body: Value = if raw.is_empty() && !special {
        json!({})
    } else {
        serde_json::from_slice(&raw).map_err(|e| bad(&e.to_string()))?
    };
    if !body.is_object() {
        return Err(bad(if special {
            "无效的余额数据"
        } else {
            "请求内容不对"
        }));
    }
    app.post(request.target, &body, device, rt, host)
}
