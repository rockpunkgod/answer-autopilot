use super::{Value, contains_word, json, s, truthy};
use regex::Regex;
use std::sync::LazyLock;

static PARAGRAPH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\r?\n[ \t]*\r?\n").unwrap());
static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:please\b|(?:can|could|would|will) you\b|i(?:'d| would)? (?:want|like|need|wonder)\b|i(?:'m| am) confused\b|(?:how|why|what|which)\b.*\?)").unwrap()
});

pub(super) fn student_words(text: &str) -> String {
    text.lines()
        .filter(|line| {
            let t = line.trim();
            let chinese = t.chars().any(|c| ('\u{3400}'..='\u{9fff}').contains(&c));
            chinese || REQUEST.is_match(t) || !prose(t)
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn words(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|t| !t.is_empty())
}

fn prose(text: &str) -> bool {
    let t = text.trim();
    let count = words(t).take(5).count();
    !t.is_empty()
        && (count == 5 || count >= 3 && t.ends_with(['.', '!', '?']))
        && !["A.", "B.", "C.", "D."].iter().any(|v| t.starts_with(v))
        && !t.starts_with("Questions ")
        && !t.starts_with("Read the following")
}

struct Block<'a> {
    message: &'a Value,
    text: &'a str,
    selected: bool,
}

fn continues(a: &Block<'_>, b: &Block<'_>) -> bool {
    if !prose(a.text) || !prose(b.text) {
        return false;
    }
    if a.message["id"] == b.message["id"] {
        return true;
    }
    if a.message["kind"] != "image" || b.message["kind"] != "image" {
        return false;
    }
    // Consecutive uploads can show different papers. Repeated boundary text establishes overlap.
    let tail: Vec<_> = words(a.text).rev().take(32).collect();
    let head: Vec<_> = words(b.text).take(32).collect();
    (5..=tail.len().min(head.len())).any(|n| {
        tail[..n]
            .iter()
            .rev()
            .zip(&head)
            .all(|(x, y)| x.eq_ignore_ascii_case(y))
    })
}

/// Preserve complete contiguous paragraphs, with their original message/page identifiers.
/// Unmatched words have no verified passage; dictionary examples remain independent evidence.
pub(super) fn locate(
    rows: &[Value],
    catalog: &[Value],
    source: i64,
    terms: &[&str],
) -> (Vec<Value>, Vec<String>) {
    let mut blocks = Vec::new();
    for m in rows {
        if truthy(&m["quote"]) || crate::intake_text::quoted_text(s(&m["text"])).unwrap_or(true) {
            continue;
        }
        let body = s(&m["text"]);
        let photo = catalog
            .iter()
            .find(|p| p["id"] == m["id"] && p["question_id"] == source);
        let body = if body.is_empty() {
            photo.map(|p| s(&p["text"])).unwrap_or_default()
        } else {
            body
        };
        for text in PARAGRAPH.split(body).map(str::trim) {
            let text = if m["kind"] == "text" && REQUEST.is_match(text) {
                ""
            } else {
                text
            };
            let selected = prose(text) && terms.iter().any(|w| contains_word(text, w));
            blocks.push(Block {
                message: m,
                text,
                selected,
            });
        }
    }
    // Extend a matched region in both directions until an intervening heading, source or
    // unproved page transition breaks it. A wrapped sentence alone does not form a paragraph.
    for i in 1..blocks.len() {
        if blocks[i - 1].selected && continues(&blocks[i - 1], &blocks[i]) {
            blocks[i].selected = true;
        }
    }
    for i in (1..blocks.len()).rev() {
        if blocks[i].selected && continues(&blocks[i - 1], &blocks[i]) {
            blocks[i - 1].selected = true;
        }
    }
    let mut passages = Vec::new();
    for b in blocks.iter().filter(|b| b.selected) {
        let m = b.message;
        let page = catalog
            .iter()
            .find(|p| p["id"] == m["id"] && p["question_id"] == source)
            .and_then(|p| p["image_number"].as_i64());
        passages.push(json!({"id":m["id"],"kind":m["kind"],"image_number":page,"text":b.text}));
    }
    let missing = terms
        .iter()
        .filter(|w| !passages.iter().any(|p| contains_word(s(&p["text"]), w)))
        .map(|w| w.to_string())
        .collect();
    (passages, missing)
}
