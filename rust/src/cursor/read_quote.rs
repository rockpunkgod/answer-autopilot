//! Extra identity for incoming replies. The visible fingerprint includes only the
//! first twenty characters of the quote. Keep the wire fingerprint (also used by
//! delivery) unchanged and carry only a digest into newly saved read boundaries.
use super::fingerprint::norm_name;
use blake2::{Blake2b, Digest, digest::consts::U16};
use serde_json::Value;
use std::borrow::Cow;
use unicode_normalization::UnicodeNormalization;

// OCR reflows spaces and curly quotes. Inside an English word an apostrophe
// matters, e.g. "it's" and "its" are different grammar questions.
fn quote_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text
        .nfkc()
        .flat_map(char::to_lowercase)
        .filter(|c| !c.is_whitespace())
        .peekable();
    let mut letter = false;
    while let Some(c) = chars.next() {
        if matches!(c, '\'' | '‘' | '’' | 'ʼ') {
            if letter && chars.peek().is_some_and(char::is_ascii_alphabetic) {
                out.push('\'');
            }
        } else if c.is_alphanumeric() {
            out.push(c);
        }
        letter = c.is_ascii_alphabetic();
    }
    out
}

fn digest(quote: &Value) -> Option<String> {
    let sender = norm_name(quote.get("sender")?.as_str()?);
    let text = quote_text(quote.get("text")?.as_str()?);
    if sender.is_empty() || text.is_empty() {
        return None;
    }
    let mut hash = Blake2b::<U16>::new();
    hash.update(sender.as_bytes());
    hash.update([0]);
    hash.update(text.as_bytes());
    Some(format!("{:x}", hash.finalize()))
}

fn key(row: &Value) -> Option<Cow<'_, str>> {
    if let Some(id) = row.get("quote_key").and_then(Value::as_str) {
        return Some(Cow::Borrowed(id));
    }
    if row["kind"] != "text" || row["side"] != "left" || row["cut"] == true {
        return None;
    }
    if let Some(q) = row.get("extra").and_then(|v| v.get("quote")) {
        return digest(q).map(Cow::Owned);
    }
    let raw = row.get("quote")?.as_str()?;
    digest(&serde_json::from_str(raw).ok()?).map(Cow::Owned)
}

fn quoted(row: &Value) -> bool {
    row.get("fingerprint")
        .and_then(Value::as_str)
        .is_some_and(|s| s.contains('|'))
}

pub(super) fn remember(row: &Value, target: &mut Value) {
    if quoted(row)
        && let Some(key) = key(row)
    {
        target["quote_key"] = key.as_ref().into();
    }
}

// Older snapshots omitted quotes. Only use a contiguous, exactly aligned
// suffix from the same read, without writing back to the stored snapshot.
pub(super) fn restore<'a>(saved: &'a Value, durable: &[Value]) -> Cow<'a, Value> {
    let mut out = Cow::Borrowed(saved);
    let Some(tail) = saved["tail"].as_array() else {
        return out;
    };
    if saved["resynced"] == true
        || !durable
            .first()
            .is_some_and(|m| m["id"].is_i64() && m["id"] == saved["last_id"])
        || !tail
            .iter()
            .any(|m| quoted(m) && !m["quote_key"].is_string())
    {
        return out;
    }
    let aligned = |a: &Value, b: &Value| {
        ["side", "kind", "sender", "fingerprint"]
            .iter()
            .all(|&k| a[k] == b[k])
            && a["cut"] != true
            && a["sender_cut"] != true
    };
    let observations = saved["cursor_state"]["observations"].as_array();
    for (i, (m, row)) in tail.iter().zip(durable).enumerate() {
        if !aligned(m, row) || !m["seen_at"].is_string() || m["seen_at"] != row["seen_at"] {
            break;
        }
        if quoted(m)
            && !m["quote_key"].is_string()
            && let Some(id) = key(row)
        {
            let updated = out.to_mut();
            updated["tail"][i]["quote_key"] = id.as_ref().into();
            if let Some(obs) = observations
                && let Some(j) = obs.len().checked_sub(i + 1)
                && aligned(&obs[j], row)
                && !obs[j]["quote_key"].is_string()
            {
                updated["cursor_state"]["observations"][j]["quote_key"] = id.as_ref().into();
            }
        }
    }
    out
}

pub(super) fn conflict(a: &Value, b: &Value) -> bool {
    // Unquoted traffic uses the existing comparator. Old boundaries with no
    // complete quote remain readable.
    if !quoted(a) || !quoted(b) {
        return false;
    }
    key(a).zip(key(b)).is_some_and(|(x, y)| x != y)
}
