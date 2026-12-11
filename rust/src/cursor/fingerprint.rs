use regex::Regex;
use serde_json::Value;
#[path = "../../shared/sequence.rs"]
mod sequence;
use sequence::Matcher;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

static ALNUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}]$").unwrap());
static LETTERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{L}+$").unwrap());
static SYMBOL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{So}\p{Extended_Pictographic}\x{20E3}]").unwrap());

fn legacy_name_char(c: char) -> bool {
    c.is_ascii() || ('一'..='鿿').contains(&c)
}

pub fn text_key(input: &str) -> String {
    let normalized: String = input.nfkc().collect();
    normalized
        .to_lowercase()
        .chars()
        .filter(|c| {
            if c.is_ascii() {
                c.is_ascii_alphanumeric()
            } else if ('一'..='鿿').contains(c) {
                true
            } else {
                ALNUM.is_match(c.encode_utf8(&mut [0; 4]))
            }
        })
        .collect()
}

fn read_key(input: &str) -> String {
    let legacy: String = text_key(input)
        .chars()
        .filter(|&c| legacy_name_char(c))
        .collect();
    if !legacy.is_empty() {
        return legacy;
    }

    // Keep letter-only nicknames distinct without folding case or removing decorations.
    let name: String = input.trim().nfc().collect();
    if LETTERS.is_match(&name) {
        return name;
    }
    legacy
}

/// Whether OCR text is a nickname at all. Symbols alone are not: OCR guesses
/// at emoji, and those lines go to the emoji and visual readers instead.
pub fn read_name(input: &str) -> bool {
    !read_key(input).is_empty()
}

pub fn norm_name(input: &str) -> String {
    if is_blank_sender(input) {
        return input.to_owned();
    }
    let key = read_key(input);
    if !key.is_empty() {
        return key;
    }
    // Emoji or symbol nicknames (🌨️, read from WeCom's own emoji images) have
    // nothing to fold; keep them exact so they never collapse to the empty key
    // of an unread name. Only spacing and presentation selectors are ignored.
    let name: String = input.trim().nfc().collect();
    if SYMBOL.is_match(&name) {
        return name
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, '\u{FE0E}' | '\u{FE0F}'))
            .collect();
    }
    key
}

// A normalized key is either the established ASCII/Han projection or a complete Unicode name.
pub(crate) fn exact_unicode_name_key(key: &str) -> bool {
    is_blank_sender(key) || key.chars().next().is_some_and(|c| !legacy_name_char(c))
}

pub(crate) fn name_similarity(first: &str, second: &str) -> f64 {
    if exact_unicode_name_key(first) || exact_unicode_name_key(second) {
        return if first == second { 1.0 } else { 0.0 };
    }
    similar(first, second)
}

pub(crate) fn name_key_contains(full: &str, part: &str) -> bool {
    if exact_unicode_name_key(full) || exact_unicode_name_key(part) {
        return full == part;
    }
    full.contains(part)
}

const VISUAL_SENDER_PREFIX: &str = "wx-visual-";
const BLANK_SENDER_PREFIX: &str = "wx-blank-";

pub(crate) fn visual_sender(bytes: &[u8]) -> String {
    use blake2::{Blake2b, Digest, digest::consts::U16};
    format!("{VISUAL_SENDER_PREFIX}{:x}", Blake2b::<U16>::digest(bytes))
}

pub(crate) fn is_visual_sender(name: &str) -> bool {
    has_digest(name, VISUAL_SENDER_PREFIX)
}

#[cfg(all(windows, feature = "native-ocr"))]
pub(crate) fn blank_sender(avatar: &[u8]) -> String {
    use blake2::{Blake2b, Digest, digest::consts::U16};
    format!("{BLANK_SENDER_PREFIX}{:x}", Blake2b::<U16>::digest(avatar))
}

pub(crate) fn is_blank_sender(name: &str) -> bool {
    has_digest(name, BLANK_SENDER_PREFIX)
}

fn has_digest(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn plain(fingerprint: &str) -> String {
    fingerprint
        .chars()
        .map(|c| match c {
            'l' | '1' | '|' | '!' => 'i',
            '0' => 'o',
            _ => c,
        })
        .collect()
}

pub fn hamming(first: &str, second: &str) -> usize {
    first
        .chars()
        .zip(second.chars())
        .filter(|(a, b)| a != b)
        .count()
        + first.chars().count().abs_diff(second.chars().count())
}

// The ratio in the Python reference is order-sensitive. A longest-common-
// subsequence ratio would change which similar OCR bubbles qualify for a receipt.
pub fn similar(first: &str, second: &str) -> f64 {
    if first.is_empty() || second.is_empty() {
        return 0.0;
    }
    sequence_ratio(first, second, true)
}

/// Python SequenceMatcher.ratio, including its identity result for two empty sequences.
pub fn sequence_ratio(first: &str, second: &str, autojunk: bool) -> f64 {
    if first == second {
        return 1.0;
    }
    let matcher = Matcher::new(first, second, autojunk);
    let matched: usize = matcher.blocks().iter().map(|b| b.2).sum();
    (2 * matched) as f64 / (matcher.a.len() + matcher.b.len()) as f64
}

pub fn shared_run(first: &str, second: &str) -> usize {
    let matcher = Matcher::new(first, second, false);
    matcher.longest(0, matcher.a.len(), 0, matcher.b.len()).2
}

pub fn matching_block_sizes(first: &str, second: &str, autojunk: bool) -> Vec<usize> {
    Matcher::new(first, second, autojunk)
        .blocks()
        .into_iter()
        .map(|(_, _, size)| size)
        .collect()
}

pub fn covered(part: &str, whole: &str) -> f64 {
    if part.is_empty() {
        return 0.0;
    }
    let m = Matcher::new(part, whole, false);
    let matched: usize = m
        .blocks()
        .into_iter()
        .map(|b| b.2)
        .filter(|n| *n >= 3)
        .sum();
    matched as f64 / m.a.len() as f64
}

pub fn quote_variant(first: &str, second: &str, long_need: f64, short_need: f64) -> bool {
    if first.is_empty()
        || second.is_empty()
        || (first.matches('|').count() == 1) == (second.matches('|').count() == 1)
    {
        return false;
    }
    let (quote, whole) = if first.contains('|') {
        (first, second)
    } else {
        (second, first)
    };
    let (reply, head) = quote.split_once('|').unwrap_or((quote, ""));
    let (reply, head, whole) = (plain(reply), plain(head), plain(whole));
    let n = reply.chars().count();
    if n < 2 || head.chars().count() < 6 {
        return false;
    }
    let Some(start) = whole.find(&head) else {
        return false;
    };
    if whole[start + head.len()..].chars().count() < n {
        return false;
    }
    let offset = whole
        .char_indices()
        .rev()
        .nth(n - 1)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let tail = &whole[offset..];
    tail == reply || n >= 6 && similar(tail, &reply) >= if n >= 30 { long_need } else { short_need }
}

pub(crate) fn string<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

pub fn same(a: &Value, b: &Value, long_need: f64, short_need: f64) -> bool {
    if a["kind"] != b["kind"] || a["side"] != b["side"] {
        return false;
    }
    let (left, right) = (string(a, "sender"), string(b, "sender"));
    if a["side"] == "left" && !left.is_empty() && !right.is_empty() && left != right {
        let (left_key, right_key) = (norm_name(left), norm_name(right));
        let affinity = if exact_unicode_name_key(&left_key) || exact_unicode_name_key(&right_key) {
            name_similarity(&left_key, &right_key)
        } else {
            similar(left, right)
        };
        if affinity < 0.8 {
            return false;
        }
    }
    let (first, second) = (string(a, "fingerprint"), string(b, "fingerprint"));
    if a["kind"] == "image" {
        return !first.is_empty() && !second.is_empty() && hamming(first, second) <= 40;
    }
    let (x, y) = (plain(first), plain(second));
    if x.is_empty() || y.is_empty() {
        return false;
    }
    let shorter = x.chars().count().min(y.chars().count());
    x == y
        || (shorter >= 6 && similar(&x, &y) >= if shorter >= 30 { long_need } else { short_need })
        || quote_variant(first, second, long_need, short_need)
}

fn covers_at(bubble: &str, sent: &str, threshold: f64) -> bool {
    let (actual, expected) = (text_key(bubble), text_key(sent));
    if actual.is_empty() || expected.is_empty() {
        return false;
    }
    if actual == expected {
        return true;
    }
    let (a, b) = (actual.chars().count(), expected.chars().count());
    b >= 20
        && (a.min(b) as f64 / a.max(b) as f64) >= 0.92
        && similar(&actual, &expected) >= threshold
}

pub fn covers(bubble: &str, sent: &str) -> bool {
    covers_at(bubble, sent, 0.9)
}

pub fn receipt_match(bubble: &Value, sent: &str) -> bool {
    bubble["cut"] != true
        && bubble["side"] == "right"
        && bubble["kind"] != "image"
        && covers_at(string(bubble, "text"), sent, 0.95)
}

pub fn ledger_covers(bubble: &Value, entry: &Value) -> bool {
    let body = string(entry, "text");
    let mut text = string(bubble, "text");
    if text.is_empty() {
        text = string(bubble, "fingerprint");
    }
    if entry["kind"] == "ack" {
        body.trim_start_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
            .strip_prefix(['@', '＠'])
            .is_some_and(|rest| !rest.starts_with(char::is_whitespace))
            && text_key(text) == text_key(body)
    } else {
        covers(text, body)
    }
}

pub fn ack_name_variant(first: &str, second: &str, sender: &str, ack: &str) -> bool {
    let ack = text_key(ack);
    if ack.is_empty() {
        return false;
    }
    let (Some(x), Some(y)) = (
        first.strip_suffix(ack.as_str()),
        second.strip_suffix(ack.as_str()),
    ) else {
        return false;
    };
    let (mut short, mut full) = (x, y);
    if short.chars().count() > full.chars().count() {
        (short, full) = (full, short);
    }
    let n = short.chars().count();
    if n < 2 || full.chars().count() != n + 1 || full != text_key(sender) {
        return false;
    }
    full.char_indices()
        .any(|(i, c)| short.strip_prefix(&full[..i]) == Some(&full[i + c.len_utf8()..]))
}

fn leading_one_pair<'a>(a: &'a str, b: &'a str) -> Option<(&'a str, &'a str)> {
    if !b.is_empty() && a.strip_prefix('一') == Some(b) {
        Some((a, b))
    } else if !a.is_empty() && b.strip_prefix('一') == Some(a) {
        Some((b, a))
    } else {
        None
    }
}

fn read_name_pair<'a>(a: &'a str, b: &'a str) -> Option<(&'a str, &'a str)> {
    // Preserve the exact-identity rule for other Unicode names.
    leading_one_pair(a, b).filter(|(_, short)| short.chars().all(legacy_name_char))
}

// Read-position evidence only: an exact body (or photo fingerprint) with the
// single missing leading stroke in a visible nickname. Not a sender alias.
pub(crate) fn read_sender_variant(a: &Value, b: &Value) -> bool {
    a["side"] == "left"
        && b["side"] == "left"
        && a["kind"] == b["kind"]
        && a["cut"] != true
        && b["cut"] != true
        && a["sender_cut"] != true
        && b["sender_cut"] != true
        && !string(a, "fingerprint").is_empty()
        && a["fingerprint"] == b["fingerprint"]
        && read_name_pair(
            &text_key(string(a, "sender")),
            &text_key(string(b, "sender")),
        )
        .is_some()
}

/// Lines of two text bubbles of ours that agree, in order: (lines, characters, characters of
/// the shorter copy, characters of the longer copy). Lines under four characters are noise.
fn own_lines(a: &Value, b: &Value) -> Option<(usize, usize, usize, usize)> {
    if [a, b]
        .iter()
        .any(|r| r["side"] != "right" || r["kind"] != "text")
    {
        return None;
    }
    let lines = |r: &Value| {
        string(r, "text")
            .lines()
            .map(|l| plain(&text_key(l)))
            .filter(|l| l.chars().count() >= 4)
            .collect::<Vec<_>>()
    };
    let size = |v: &[String]| v.iter().map(|l| l.chars().count()).sum::<usize>();
    let (x, y) = (lines(a), lines(b));
    let (short, long) = if size(&x) <= size(&y) { (x, y) } else { (y, x) };
    if long.len() < 2 {
        return None;
    }
    let (mut agreed, mut matched, mut from) = (0, 0, 0);
    for line in &short {
        if let Some(k) = long[from..].iter().position(|l| l == line) {
            agreed += 1;
            matched += line.chars().count();
            from += k + 1;
        }
    }
    Some((agreed, matched, size(&short), size(&long)))
}

// Read-position evidence only: one long bubble of ours read twice, where one pass lost
// whole lines (dropped, garbled, or cut off at the top or bottom of the screen). The lines
// both passes did read must agree, in order. Never use it to confirm a delivery.
pub(crate) fn read_own_lines_variant(a: &Value, b: &Value) -> bool {
    own_lines(a, b).is_some_and(|(_, matched, short, _)| matched >= 20 && matched * 5 >= short * 4)
}

// Strong enough to mark the read position on its own: two or more lines agree and make up at
// least half of the longer copy, so a later reply repeating a line of an older one does not.
// A short later reply repeating two whole lines of an older one would still pass; the stored
// copy must then also be unique among stored bubbles (read_anchor).
pub(crate) fn read_own_lines_alone(a: &Value, b: &Value) -> bool {
    own_lines(a, b).is_some_and(|(agreed, matched, short, long)| {
        agreed >= 2 && matched >= 20 && matched * 5 >= short * 4 && matched * 2 >= long
    })
}

// Call only at the same known minute with the immediately preceding paired
// student bubbles. Never use the variant to confirm a delivery or rewrite text.
pub(crate) fn read_address_variant(
    a: &Value,
    b: &Value,
    prev_a: &Value,
    prev_b: &Value,
    ack: &str,
) -> bool {
    if [a, b]
        .iter()
        .any(|r| r["side"] != "right" || r["kind"] != "text" || r["cut"] == true)
        || [prev_a, prev_b].iter().any(|r| {
            r["side"] != "left"
                || r["kind"] != "text"
                || r["cut"] == true
                || r["sender_cut"] == true
        })
        || string(prev_a, "fingerprint").is_empty()
        || prev_a["fingerprint"] != prev_b["fingerprint"]
    {
        return false;
    }
    let Some((full, short)) = leading_one_pair(string(a, "fingerprint"), string(b, "fingerprint"))
    else {
        return false;
    };
    let names = [
        text_key(string(prev_a, "sender")),
        text_key(string(prev_b, "sender")),
    ];
    let ack = text_key(ack);
    if !ack.is_empty()
        && let (Some(full_name), Some(short_name)) =
            (full.strip_suffix(&ack), short.strip_suffix(&ack))
        && short_name.chars().count() >= 2
        && read_name_pair(full_name, short_name).is_some()
        && names.iter().all(|n| n == full_name || n == short_name)
    {
        return true;
    }
    // Other addressed bubbles require an actual @ mention and the two name
    // observations themselves to corroborate the variant; all remaining text
    // must still be exactly equal. Ordinary sentences may not lose a numeral.
    let Some((full_name, short_name)) = read_name_pair(&names[0], &names[1]) else {
        return false;
    };
    let addressed = |row: &Value| {
        string(row, "text")
            .trim_start()
            .strip_prefix(['@', '＠'])
            .and_then(|s| {
                s.trim_start_matches(|c: char| c.is_whitespace() || c == '-')
                    .split_whitespace()
                    .next()
            })
            .is_some_and(|name| {
                let key = text_key(name);
                (key == full_name || key == short_name)
                    && string(row, "fingerprint").starts_with(&key)
            })
    };
    short_name.chars().count() >= 2
        && full
            .strip_prefix(full_name)
            .is_some_and(|body| !body.is_empty() && short.strip_prefix(short_name) == Some(body))
        && (addressed(a) || addressed(b))
}
