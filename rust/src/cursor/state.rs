//! Cursor state as stored both before and after parser-v4. Timelines are oldest first in memory.
use super::{fingerprint::ledger_covers, locator::annotate_clocks};
use serde_json::{Value, json};

pub const PARSER_VERSION: i64 = 10;
fn obs_default() -> Value {
    json!({"side":"","kind":"","sender":"","fingerprint":"","text":"","clock":null,"y":0,"cut":false,"sender_cut":false,"page":0,"ledger_id":null,"parser_version":PARSER_VERSION})
}
fn state_default() -> Value {
    json!({"observations":[],"boundary_time":null,"last_ledger_id":null,"saved_at":null,"version":1,"parser_version":PARSER_VERSION})
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}
fn from_message(v: &Value, page: usize) -> Value {
    let mut o = obs_default();
    for k in ["side", "kind", "sender", "fingerprint", "text"] {
        if truthy(&v[k]) {
            o[k] = v[k].clone();
        }
    }
    o["y"] = json!(v["box"][1].as_i64().unwrap_or_default());
    o["page"] = json!(page);
    o["cut"] = json!(truthy(&v["cut"]));
    o["sender_cut"] = json!(truthy(&v["sender_cut"]));
    super::read_quote::remember(v, &mut o);
    o
}
pub fn observations(messages: &[Value], observed: &str, page: usize) -> Vec<Value> {
    let mut out = messages
        .iter()
        .map(|m| from_message(m, page))
        .collect::<Vec<_>>();
    annotate_clocks(&mut out, observed);
    out
}
pub fn captured(messages: &[Value], observed: &str, ledger: &[Value]) -> Value {
    let mut state = state_default();
    let mut rows = observations(messages, observed, 0);
    if let Some(last) = rows.iter_mut().rev().find(|o| o["side"] != "center") {
        if last["side"] == "right" && last["kind"] == "text" {
            let mut entries = ledger.iter().filter(|e| ledger_covers(last, e));
            if let Some(entry) = entries.next() {
                if entries.next().is_none() {
                    state["last_ledger_id"] = entry["id"].clone();
                    last["ledger_id"] = entry["id"].clone();
                }
            }
        }
    }
    state["boundary_time"] = rows
        .iter()
        .rev()
        .find_map(|o| truthy(&o["clock"]).then(|| o["clock"].clone()))
        .unwrap_or(Value::Null);
    state["saved_at"] = json!(observed);
    state["observations"] = json!(rows.split_off(rows.len().saturating_sub(32)));
    state
}
pub fn from_dict(input: &Value) -> Value {
    let mut state = state_default();
    for (k, v) in state.as_object_mut().unwrap() {
        if let Some(s) = input.get(k) {
            *v = s.clone();
        }
    }
    state["observations"] = json!(
        list(&input["observations"])
            .iter()
            .map(|v| {
                let mut obs = obs_default();
                for (k, field) in obs.as_object_mut().unwrap() {
                    if let Some(x) = v.get(k) {
                        *field = x.clone();
                    }
                }
                super::read_quote::remember(v, &mut obs);
                obs
            })
            .collect::<Vec<_>>()
    );
    state
}
pub fn from_legacy(saved: &Value, tail: &[Value]) -> Value {
    if truthy(&saved["cursor_state"]) {
        return from_dict(&saved["cursor_state"]);
    }
    let rows = if list(&saved["tail"]).is_empty() {
        tail.iter().take(32).rev().collect::<Vec<_>>()
    } else {
        list(&saved["tail"]).iter().rev().collect()
    };
    let seen = rows
        .last()
        .and_then(|r| r.get("seen_at"))
        .filter(|s| truthy(s))
        .or_else(|| tail.first().and_then(|r| r.get("seen_at")))
        .cloned()
        .unwrap_or(Value::Null);
    let mut obs = rows
        .into_iter()
        .map(|r| {
            let mut o = obs_default();
            for k in ["side", "kind", "sender", "fingerprint", "text"] {
                if truthy(&r[k]) {
                    o[k] = r[k].clone();
                }
            }
            super::read_quote::remember(r, &mut o);
            o["clock"] = r["clock"].clone();
            o["cut"] = json!(truthy(&r["cut"]));
            o["sender_cut"] = json!(truthy(&r["sender_cut"]));
            o["parser_version"] = json!(
                r["parser_version"]
                    .as_i64()
                    .or_else(|| r["parser_version"].as_str()?.parse().ok())
                    .filter(|n| *n != 0)
                    .unwrap_or(1)
            );
            o
        })
        .collect::<Vec<_>>();
    annotate_clocks(&mut obs, seen.as_str().unwrap_or(""));
    let mut state = state_default();
    state["saved_at"] = seen;
    state["boundary_time"] = obs
        .iter()
        .rev()
        .find_map(|o| truthy(&o["clock"]).then(|| o["clock"].clone()))
        .unwrap_or(Value::Null);
    state["observations"] = json!(obs);
    state
}
