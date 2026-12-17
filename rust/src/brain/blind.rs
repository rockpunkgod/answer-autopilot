//! Solve the printed questions again from the original pages alone. The reader
//! never sees the earlier answer, the course notes or an outside key, so an
//! equal result is real support and a different one is worth a second look.
//! Used where the local text review cannot place a question in its passage
//! (AA-183).
use super::*;

const SYSTEM: &str = include_str!("../../resources/blind_review.txt");

fn listed(numbers: &BTreeSet<u32>) -> String {
    numbers
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join("、")
}

/// The request text; the caller attaches the pages.
pub fn request(t: &Value, numbers: &BTreeSet<u32>) -> String {
    let material = s(&t["material"]).trim();
    let mut text = format!("题型：{}。", s(&t["type"]));
    if !material.is_empty() {
        text.push_str(&format!("所在篇目：{}。", front(material, 120)));
    }
    text.push_str(&format!("独立做第 {} 题。", listed(numbers)));
    let mut template = json!({});
    for n in numbers {
        template[n.to_string()] =
            json!({"quote":"照片里的原文依据","reason":"一句话理由","answer":"选项字母"});
    }
    text.push_str(&format!("\n只输出 JSON：{template}"));
    text
}

pub fn messages(content: Value) -> Vec<Value> {
    vec![
        json!({"role":"system","content":SYSTEM}),
        json!({"role":"user","content":content}),
    ]
}

/// Keep only a plain option letter with the passage words it rests on.
pub fn parse(reply: &str, kind: &str, numbers: &BTreeSet<u32>) -> Value {
    let mut out = json!({});
    let Some(parsed) = reply.find('{').and_then(|start| {
        let end = reply.rfind('}')?;
        serde_json::from_str::<serde_json::Map<String, Value>>(reply.get(start..=end)?).ok()
    }) else {
        return out;
    };
    let choices = if kind == "七选五" { "ABCDEFG" } else { "ABCD" };
    for (number, row) in parsed {
        let Some(n) = number.trim().parse::<u32>().ok().filter(|n| numbers.contains(n)) else {
            continue;
        };
        let letter = s(&row["answer"]).trim();
        let quote = s(&row["quote"]).trim();
        if letter.len() == 1
            && choices.contains(letter)
            && quote.bytes().filter(u8::is_ascii_alphabetic).count() >= 8
        {
            out[n.to_string()] =
                json!({"letter":letter,"quote":quote,"reason":s(&row["reason"]).trim()});
        }
    }
    out
}
