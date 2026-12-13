//! Pre-send boundary capture, three-valued receipt search and page stitching.
use super::controls::Rect;
use super::delivery::{Error, Found, Result};
use super::fingerprint::{
    covered, hamming, name_similarity, norm_name, plain, quote_variant, receipt_match, similar,
    text_key,
};
use super::ledger;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

pub struct ChatPage {
    pub rows: Vec<Value>,
    pub chat: Rect,
}

pub trait Pages {
    /// Starts at the confirmed bottom. Each subsequent page must verify the same group title.
    fn page(&mut self, index: usize) -> Result<Option<ChatPage>>;
    fn content_shift(&mut self, newer: usize, older: usize) -> Result<Option<i32>>;
    fn finish(&mut self) -> Result<()> {
        Ok(())
    }
}

fn txt<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn p(r: &Value, i: usize) -> i64 {
    r["box"].get(i).and_then(Value::as_i64).unwrap_or(0)
}
fn cut(v: &Value) -> bool {
    v["cut"] == true
}
fn top_only(r: &Value, chat: Rect) -> bool {
    r["box"].as_array().is_some_and(|b| b.len() == 4)
        && p(r, 1) <= i64::from(chat.top) + 2
        && p(r, 3) < i64::from(chat.bottom) - 3
}
fn last_chars(s: &str, n: usize) -> &str {
    let pos = s
        .char_indices()
        .rev()
        .nth(n.saturating_sub(1))
        .map(|(i, _)| i)
        .unwrap_or(0);
    &s[pos..]
}

pub fn same(message: &Value, row: &Value) -> bool {
    if message["kind"] != row["kind"] || message["side"] != row["side"] {
        return false;
    }
    let a = txt(message, "sender");
    let b = txt(row, "sender");
    if message["side"] == "left" && !a.is_empty() && !b.is_empty() && message["sender_cut"] != true
    {
        let (x, y) = (norm_name(a), norm_name(b));
        if x != y && name_similarity(&x, &y) < 0.8 {
            return false;
        }
    }
    let (a, b) = (txt(message, "fingerprint"), txt(row, "fingerprint"));
    if message["kind"] == "image" {
        return hamming(a, b) <= 40;
    }
    let (one, two) = (plain(a), plain(b));
    let n = one.chars().count().min(two.chars().count());
    one == two
        || n >= 6 && similar(&one, &two) >= if n >= 30 { 0.8 } else { 0.88 }
        || quote_variant(a, b, 0.8, 0.88)
}
fn confirmed_edge(r: &Value, confirmed: &str) -> bool {
    let suffix = text_key(txt(r, "text"));
    r["side"] == "right"
        && r["kind"] == "text"
        && suffix.chars().count() >= 32
        && confirmed.ends_with(&suffix)
}
fn boundary_rows(rows: &[Value], chat: Rect, confirmed: &str) -> Vec<Value> {
    rows.iter()
        .filter_map(|r| {
            if r["side"] == "center" {
                None
            } else if !cut(r) {
                Some(r.clone())
            } else if !confirmed.is_empty() && top_only(r, chat) && confirmed_edge(r, confirmed) {
                let mut copy = r.clone();
                copy["fingerprint"] = confirmed.into();
                Some(copy)
            } else {
                None
            }
        })
        .collect()
}

pub fn capture_boundary(db: &Connection, group: &str, page: &ChatPage) -> Result<Value> {
    let rows: Vec<_> = page.rows.iter().filter(|r| r["side"] != "center").collect();
    if let Some(last) = rows.last()
        && cut(last)
        && !top_only(last, page.chat)
    {
        return Err(Error::Navigation(
            "发送前末条气泡底部未显示，稍后再读边界".into(),
        ));
    }
    let confirmed = if rows.iter().any(|r| cut(r)) {
        ledger::recent(db, group, 1)?
            .last()
            .map(|e| text_key(txt(e, "text")))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let mut tail = boundary_rows(&page.rows, page.chat, &confirmed);
    let mut edge = json!({});
    if tail.is_empty()
        && let Some(last) = rows.last()
        && last["kind"] == "text"
    {
        let suffix = text_key(txt(last, "text"));
        if suffix.chars().count() >= 32 {
            edge = json!({"side":last["side"],"suffix":last_chars(&suffix,96)});
        }
    }
    let got = rows
        .iter()
        .any(|r| cut(r) && top_only(r, page.chat) && confirmed_edge(r, &confirmed));
    tail=tail.into_iter().rev().take(4).map(|r|json!({"kind":r["kind"],"side":r["side"],"sender":r["sender"],"fingerprint":r["fingerprint"]})).collect();
    tail.reverse();
    Ok(
        json!({"version":4,"tail":tail,"observed_edge":edge,"confirmed_edge":if got{&confirmed}else{""}}),
    )
}

fn boundary_ends(rows: &[Value], tail: &[Value], before: &Value) -> Vec<usize> {
    if rows.len() < tail.len() {
        return vec![];
    }
    let confirmed = txt(before, "confirmed_edge");
    (0..=rows.len() - tail.len())
        .filter_map(|start| {
            let mut stable = false;
            let mut changed = false;
            for (m, prior) in rows[start..start + tail.len()].iter().zip(tail) {
                if !confirmed.is_empty()
                    && prior["fingerprint"] == confirmed
                    && !(m["side"] == "right"
                        && m["kind"] == "text"
                        && m["fingerprint"] == confirmed)
                {
                    return None;
                }
                if same(m, prior) {
                    stable |= m["kind"] == "text"
                        && txt(m, "fingerprint").chars().count() >= 8
                        && m["fingerprint"] == prior["fingerprint"];
                } else if before["version"] == 4
                    && m["kind"] == "image"
                    && prior["kind"] == "image"
                    && m["side"] == prior["side"]
                    && m["sender"] == prior["sender"]
                {
                    changed = true;
                } else {
                    return None;
                }
            }
            (!changed || stable).then_some(start + tail.len())
        })
        .collect()
}
fn distinctive(tail: &[Value]) -> bool {
    tail.len() >= 2
        && tail
            .iter()
            .any(|r| r["kind"] == "image" || txt(r, "fingerprint").chars().count() >= 8)
}

// A short ACK must not use the unanchored fuzzy paragraph search. OCR may
// lose the @ and the name/body separator, but not letters of the recipient.
pub(super) fn exact_addressed_ack(body: &str, student: &str, observed: &str) -> bool {
    if student.is_empty() || crate::cursor::fingerprint::is_visual_sender(student) {
        return false;
    }
    // Blank recipients have a visible @ but no name. The callers still require
    // a unique submitted intent and its captured pre-send boundary.
    let student = if crate::cursor::fingerprint::is_blank_sender(student) {
        ""
    } else {
        student
    };
    let Some(rest) = body
        .strip_prefix(['@', '\u{ff20}'])
        .and_then(|s| s.strip_prefix(student))
    else {
        return false;
    };
    if !rest.starts_with(char::is_whitespace) || rest.trim().is_empty() {
        return false;
    }
    let actual = observed.trim();
    actual
        .strip_prefix(['@', '\u{ff20}'])
        .unwrap_or(actual)
        .strip_prefix(student)
        .is_some_and(|s| s.trim() == rest.trim())
}

// Only a submitted, addressed ACK may use this comparison. A screenshot and
// the intake cache can fingerprint the same student photo from different files.
pub(super) fn ack_tail_end<'a>(
    db: &Connection,
    group: &str,
    rows: impl Iterator<Item = &'a Value>,
    tail: &[Value],
) -> Result<Option<usize>> {
    if tail.len() < 2
        || !tail.iter().any(|r| {
            (r["kind"] == "text" && txt(r, "fingerprint").chars().count() >= 8)
                || (r["side"] == "right" && r["kind"] == "image")
        })
        || !tail.iter().any(|r| r["side"] == "right")
        || tail.iter().any(|r| txt(r, "fingerprint").is_empty())
    {
        return Ok(None);
    }
    let labels = ledger::kv(db, &format!("sender_labels:{group}"))?.unwrap_or_default();
    let canonical: HashSet<_> = labels
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pair| pair[1].as_str())
        .collect();
    let same = |row: &Value, prior: &Value| {
        if cut(row)
            || row["sender_cut"] == true
            || row["side"] != prior["side"]
            || row["kind"] != prior["kind"]
        {
            return false;
        }
        if row["side"] == "left" && row["kind"] == "image" {
            return true;
        }
        if row["fingerprint"] != prior["fingerprint"] {
            return false;
        }
        if row["side"] == "right" || row["sender"] == prior["sender"] {
            return true;
        }
        let (a, b) = (txt(row, "sender"), txt(prior, "sender"));
        row["side"] == "left"
            && row["kind"] == "text"
            && [a, b].iter().all(|n| (1..=2).contains(&n.chars().count()))
            && !(canonical.contains(a) && canonical.contains(b))
    };
    let bubbles: Vec<_> = rows
        .enumerate()
        .filter(|(_, r)| r["side"] != "center")
        .collect();
    let mut hits = bubbles
        .windows(tail.len())
        .filter(|w| w.iter().zip(tail).all(|((_, r), a)| same(r, a)));
    let end = hits.next().map(|w| w[tail.len() - 1].0 + 1);
    Ok(end.filter(|_| hits.next().is_none()))
}

pub fn overlap(older: &[Value], newer: &[Value], stationary: bool, media_change: bool) -> usize {
    'sizes: for n in (1..=older.len().min(newer.len())).rev() {
        if stationary && (n != older.len() || n != newer.len()) {
            continue;
        }
        let left = &older[older.len() - n..];
        let right = &newer[..n];
        let mut shift = p(&right[0], 1) - p(&left[0], 1);
        if stationary
            && shift
                .abs()
                .min((p(&right[n - 1], 3) - p(&left[n - 1], 3)).abs())
                > 4
        {
            continue;
        }
        let mut landmarks = HashSet::new();
        let mut strong = false;
        for (a, b) in left.iter().zip(right) {
            let matched = same(a, b);
            if media_change {
                if (p(b, 1) - p(a, 1) - shift).abs() > 4 || (p(b, 0) - p(a, 0)).abs() > 4 {
                    continue 'sizes;
                }
                if a["kind"] == "image"
                    && b["kind"] == "image"
                    && a["side"] == b["side"]
                    && a["sender"] == b["sender"]
                {
                    shift += p(b, 3) - p(b, 1) - p(a, 3) + p(a, 1);
                    if !matched {
                        continue;
                    }
                } else if (p(b, 3) - p(a, 3) - shift).abs() > 4 {
                    continue 'sizes;
                }
            }
            if !matched {
                continue 'sizes;
            }
            let fp = txt(a, "fingerprint");
            if a["side"] != "center"
                && !strong
                && !fp.is_empty()
                && older.iter().filter(|r| same(r, a)).count() == 1
                && newer.iter().filter(|r| same(r, b)).count() == 1
            {
                landmarks.insert((txt(a, "side"), txt(a, "sender"), txt(a, "kind"), fp));
                strong = landmarks.len() >= 2
                    || a["kind"] == "text" && fp.chars().count() >= 8
                    || a["kind"] == "image" && fp.chars().any(|c| Some(c) != fp.chars().next());
            }
        }
        if strong {
            return n;
        }
    }
    0
}

fn legacy_join(mut older: Vec<Value>, newer: Vec<Value>) -> Vec<Value> {
    for n in (1..=older.len().min(newer.len())).rev() {
        let offset = older.len() - n;
        if older[offset..]
            .iter()
            .zip(&newer[..n])
            .all(|(a, b)| same(a, b))
        {
            let rows = &newer[..n];
            let landmarks: HashSet<_> = older[offset..]
                .iter()
                .zip(rows)
                .filter(|(a, b)| {
                    !txt(a, "fingerprint").is_empty() && a["fingerprint"] == b["fingerprint"]
                })
                .map(|(r, _)| (txt(r, "side"), txt(r, "kind"), txt(r, "fingerprint")))
                .collect();
            let known = older[offset..].iter().zip(rows).any(|(a, b)| {
                a["side"] == "left"
                    && b["side"] == "left"
                    && !txt(a, "sender").is_empty()
                    && !txt(b, "sender").is_empty()
                    && a["sender_cut"] != true
                    && b["sender_cut"] != true
                    && norm_name(txt(a, "sender")) == norm_name(txt(b, "sender"))
                    && a["fingerprint"] == b["fingerprint"]
            });
            if landmarks.len() >= 2 && known {
                for (a, b) in older[offset..].iter_mut().zip(rows) {
                    if a["side"] == "left"
                        && b["side"] == "left"
                        && a["kind"] == b["kind"]
                        && !txt(a, "fingerprint").is_empty()
                        && a["fingerprint"] == b["fingerprint"]
                        && (txt(a, "sender").is_empty() || a["sender_cut"] == true)
                        && !txt(b, "sender").is_empty()
                        && b["sender_cut"] != true
                    {
                        a["sender"] = b["sender"].clone();
                        a["sender_cut"] = false.into();
                    }
                }
            }
            older.extend(newer.into_iter().skip(n));
            return older;
        }
    }
    older.extend(newer);
    older
}

fn stitch(rows: &[Value], head: &[Value], shift: i32) -> Option<Vec<Value>> {
    if head.is_empty() || shift <= 0 {
        return None;
    }
    let shift = i64::from(shift);
    for r in rows {
        if let Some(twin) = head
            .iter()
            .find(|v| (p(v, 1) - (p(r, 1) - shift)).abs() <= 4 && (p(v, 0) - p(r, 0)).abs() <= 4)
            && (twin["kind"] != r["kind"] || (r["kind"] != "image" && !same(twin, r)))
        {
            return None;
        }
    }
    Some(
        rows.iter()
            .filter(|r| p(r, 3) - shift <= p(&head[0], 1) + 4)
            .cloned()
            .collect(),
    )
}

pub fn recover(source: &mut impl Pages, body: &str, before: &Value) -> Result<Option<bool>> {
    let ver = before["version"].as_i64().unwrap_or_default();
    if !matches!(ver, 2..=4) {
        return Ok(None);
    }
    let tail = before["tail"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let edge = &before["observed_edge"];
    let has_edge = edge.as_object().is_some_and(|o| !o.is_empty());
    if (tail.is_empty() && !has_edge)
        || (ver == 2
            && tail.len() == 1
            && (tail[0]["kind"] == "image" || txt(&tail[0], "fingerprint").chars().count() < 80))
    {
        return Ok(None);
    }
    let mut visible = Vec::new();
    let mut incomplete = false;
    let mut head: Option<(usize, Vec<Value>)> = None;
    for i in 0..=10 {
        let Some(page) = source.page(i)? else {
            break;
        };
        incomplete |= page
            .rows
            .iter()
            .any(|r| cut(r) && r["side"] == "right" && !top_only(r, page.chat));
        let older = boundary_rows(&page.rows, page.chat, txt(before, "confirmed_edge"));
        if has_edge {
            let hits: Vec<_> = page
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    r["kind"] == "text"
                        && r["side"] == edge["side"]
                        && (!cut(r) || top_only(r, page.chat))
                        && text_key(txt(r, "text")).ends_with(txt(edge, "suffix"))
                })
                .map(|(i, _)| i)
                .collect();
            return Ok((hits.len() == 1
                && page.rows[hits[0] + 1..]
                    .iter()
                    .filter(|r| receipt_match(r, body))
                    .count()
                    == 1)
                .then_some(true));
        }
        for n in (2..=tail.len()).rev() {
            let part = &tail[tail.len() - n..];
            let local = boundary_ends(&older, part, before);
            if ver == 4
                && i == 0
                && !incomplete
                && n == 2
                && before["_submitted_dash_ack"] == true
                && let [end] = local.as_slice()
                && super::ack_claim::text_pair(part)
                && older[end - n..*end]
                    .iter()
                    .zip(part)
                    .all(|(r, p)| r["fingerprint"] == p["fingerprint"])
                && super::ack_claim::visual_ack(body, &older, *end)
            {
                return Ok(Some(true));
            }
            if local.len() == 1
                && distinctive(part)
                && older[local[0]..]
                    .iter()
                    .filter(|m| receipt_match(m, body))
                    .count()
                    == 1
            {
                return Ok(Some(true));
            }
        }
        if !visible.is_empty() && ver == 4 {
            let overlap = overlap(&older, &visible, false, true);
            if overlap > 0 {
                let mut joined = older.clone();
                joined.extend(visible.into_iter().skip(overlap));
                visible = joined;
                head = Some((i, older));
            } else {
                let Some((previous, head_rows)) = &head else {
                    return Ok(None);
                };
                let prefix = if older.is_empty() {
                    Some(vec![])
                } else if let Some(px) = source.content_shift(*previous, i)? {
                    stitch(&older, head_rows, px)
                } else {
                    None
                };
                let Some(mut prefix) = prefix else {
                    return Ok(None);
                };
                if !prefix.is_empty() {
                    head = Some((i, older));
                    prefix.extend(visible);
                    visible = prefix;
                }
            }
        } else {
            if !older.is_empty() {
                head = Some((i, older.clone()));
            }
            visible = if visible.is_empty() {
                older
            } else {
                legacy_join(older, visible)
            };
        }
        let ends = boundary_ends(&visible, tail, before);
        if ends.len() == 1 {
            let end = ends[0];
            let count = visible[end..]
                .iter()
                .filter(|r| receipt_match(r, body))
                .count();
            if count > 0 {
                return Ok((count == 1).then_some(true));
            }
            if !visible[end - tail.len()..end]
                .iter()
                .zip(tail)
                .all(|(m, r)| same(m, r))
            {
                return Ok(None);
            }
            return Ok(
                (!incomplete && !visible[end..].iter().any(|m| m["side"] == "right"))
                    .then_some(false),
            );
        }
    }
    Ok(None)
}

pub(super) fn prior_ack(
    db: &Connection,
    group: &str,
    student: &str,
    body: &str,
    prepared: f64,
    before_id: i64,
) -> Result<bool> {
    let first_minute = (prepared / 60.).floor() * 60.;
    let recent = |row: &Value, date: &str| {
        exact_addressed_ack(body, student, txt(row, "text"))
            && ledger::event_timestamp(txt(row, date)).is_some_and(|t| t >= first_minute)
    };
    if ledger::recent(db, group, 300)?
        .iter()
        .any(|r| recent(r, "at"))
    {
        return Ok(true);
    }
    let prior = crate::store::rows(
        db,
        "SELECT text,seen_at FROM messages
        WHERE group_name=? AND side='right' AND kind='text' AND id<? ORDER BY id DESC LIMIT 60",
        rusqlite::params![group, before_id],
    )?;
    Ok(prior.iter().any(|r| recent(r, "seen_at")))
}

// The ordinary page search is shared with answer paragraphs and receives no
// intent kind. Only its DB-backed fallback can identify a submitted short ACK.
fn find_short_ack(
    db: &Connection,
    group: &str,
    source: &mut impl Pages,
    body: &str,
) -> Result<Option<bool>> {
    let pending = crate::store::rows(
        db,
        "SELECT q.student,k.value FROM questions q JOIN kv k ON k.key='delivery_pending:'||q.id
         WHERE q.group_name=?1 AND q.ack_state='DUE' AND json_extract(k.value,'$.text')=?2
         AND NOT EXISTS (SELECT 1 FROM questions a LEFT JOIN kv p ON p.key='delivery_pending:'||a.id
             LEFT JOIN kv c ON c.key='delivery_confirmed:'||a.id
             WHERE a.group_name=?1 AND a.status='SENDING'
             AND (p.key IS NOT NULL OR a.student=q.student OR coalesce(a.sent_segments,0)<=0
                  OR c.value IS NOT CAST(a.sent_segments AS TEXT)))",
        [group, body],
    )?;
    let [ticket] = pending.as_slice() else {
        return Ok(None);
    };
    let intent = ledger::decode(txt(ticket, "value"))?;
    let student = txt(ticket, "student");
    let Some(prepared) = intent["at"].as_f64().filter(|t| *t > 0.) else {
        return Ok(None);
    };
    let Some(tail) = intent["before"]["tail"].as_array() else {
        return Ok(None);
    };
    if intent["kind"] != "ack"
        || intent["phase"] != "submitting"
        || intent["before"]["version"] != 4
        || !exact_addressed_ack(body, student, body)
        || tail
            .iter()
            .any(|r| r["side"] == "right" && r["fingerprint"] == text_key(body))
        || intent["reader_after_id"].as_i64().is_none()
        || prior_ack(db, group, student, body, prepared, i64::MAX)?
    {
        return Ok(None);
    }
    let Some(page) = source.page(0)? else {
        return Ok(None);
    };
    let Some(end) = ack_tail_end(db, group, page.rows.iter(), tail)? else {
        return Ok(None);
    };
    let mut receipts = page.rows.iter().enumerate().filter(|(_, r)| {
        r["side"] == "right"
            && r["kind"] == "text"
            && exact_addressed_ack(body, student, txt(r, "text"))
    });
    let Some((i, ack)) = receipts.next() else {
        return Ok(None);
    };
    // On screen there are no durable student/staff roles. Leave a nonempty
    // gap to the reader, which checks the roles and insertion times.
    Ok(
        (receipts.next().is_none() && i == end && !cut(ack) && !ack["extra"]["quote"].is_object())
            .then_some(true),
    )
}

pub fn find_sent(
    db: &Connection,
    group: &str,
    source: &mut impl Pages,
    body: &str,
    max_older: usize,
) -> Result<Found> {
    let key = text_key(body);
    let unknown = || Found {
        receipt: None,
        after_anchor: false,
    };
    if key.chars().count() < 20 {
        return Ok(Found {
            receipt: find_short_ack(db, group, source, body)?,
            after_anchor: false,
        });
    }
    let entries = ledger::recent(db, group, 300)?;
    if entries.iter().any(|e| text_key(txt(e, "text")) == key) {
        return Ok(unknown());
    }
    let anchor = entries
        .iter()
        .rev()
        .map(|e| txt(e, "text"))
        .find(|s| text_key(s).chars().count() >= 20);
    let ours = |r: &Value, b: &str| {
        if r["side"] != "right" || r["kind"] != "text" {
            return false;
        }
        let visible = text_key(txt(r, "text"));
        let wanted = text_key(b);
        if cut(r) {
            visible.chars().count() >= 60 && covered(&visible, &wanted) >= 0.85
        } else {
            receipt_match(r, b) || wanted.chars().count() >= 40 && covered(&wanted, &visible) >= 0.9
        }
    };
    let mut newer = BTreeSet::new();
    for i in 0..=max_older {
        let Some(page) = source.page(i)? else {
            break;
        };
        for r in page.rows.iter().rev() {
            if ours(r, body) {
                return Ok(Found {
                    receipt: Some(true),
                    after_anchor: false,
                });
            }
            if !cut(r) && anchor.is_some_and(|a| ours(r, a)) {
                return Ok(Found {
                    receipt: newer.is_empty().then_some(false),
                    after_anchor: !newer.is_empty(),
                });
            }
            if r["side"] == "right" && r["kind"] == "text" {
                newer.insert(text_key(txt(r, "text")));
            }
        }
    }
    Ok(unknown())
}
