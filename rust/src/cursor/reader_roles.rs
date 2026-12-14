//! Sender identity and teacher replies observed in a verified group.
use super::{
    delivery::{self, Result},
    fingerprint::{exact_unicode_name_key, name_similarity, norm_name, read_name, text_key},
    ledger,
};
use crate::{config::Settings, store::rows};
use chrono::{Local, SecondsFormat, TimeDelta, TimeZone};
use regex::Regex;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
};
use unicode_normalization::UnicodeNormalization;

// Match a whole displayed emoji, including flags, keycaps, modifiers and joined glyphs.
static NAME_EMOJI: LazyLock<Regex> = LazyLock::new(|| {
    let glyph = r"\p{Extended_Pictographic}[\u{fe0e}\u{fe0f}]?\p{Emoji_Modifier}?(?:[\u{e0020}-\u{e007e}]+\u{e007f})?";
    Regex::new(&format!(r"{glyph}(?:\u{{200d}}{glyph})*|\p{{Regional_Indicator}}{{2}}|[0-9#*]\u{{fe0f}}?\u{{20e3}}")).unwrap()
});

pub(crate) fn mention_name(name: &str) -> std::borrow::Cow<'_, str> {
    let plain = NAME_EMOJI.replace_all(name, "");
    if matches!(plain, std::borrow::Cow::Borrowed(_)) || plain.chars().any(char::is_alphanumeric) {
        plain
    } else {
        name.into()
    }
}

pub(crate) fn has_emoji(name: &str) -> bool {
    NAME_EMOJI.is_match(name)
}

// Literal stretches must match in order. One pictured emoji can disappear in OCR,
// be read verbatim, or account for a single guessed character at that position.
pub(crate) fn matches_emoji_read(ocr: &str, name: &str) -> bool {
    let Some(symbol) = NAME_EMOJI.find(name) else { return ocr == name };
    let Some(rest) = ocr.strip_prefix(&name[..symbol.start()]) else { return false };
    let tail = &name[symbol.end()..];
    matches_emoji_read(rest, tail)
        || rest.strip_prefix(symbol.as_str()).is_some_and(|s| matches_emoji_read(s, tail))
        || rest.chars().next().is_some_and(|c| matches_emoji_read(&rest[c.len_utf8()..], tail))
}

pub(crate) fn is_emoji_alias(ocr: &str, name: &str) -> bool {
    ocr != name && read_name(ocr) && mention_name(name) != name && matches_emoji_read(ocr, name)
}

pub(crate) fn remember_aliases(db: &Connection, group: &str, view: &[Value]) -> rusqlite::Result<()> {
    let mut observed = BTreeSet::new();
    for m in view {
        if m["side"] == "left" && m["sender_cut"] != true && m["extra"]["sender_verified_overlap"] != true
            && let Some(ocr) = m["extra"]["sender_alias"].as_str()
            && is_emoji_alias(ocr, s(m, "sender"))
        {
            observed.insert((ocr, s(m, "sender")));
        }
    }
    for (ocr, name) in observed {
        // A conflicting spelling becomes a tombstone. At capacity evict the oldest
        // unambiguous spelling first so a replay cannot silently reuse a known conflict.
        db.execute("INSERT INTO kv(key,value) VALUES(?1,json_object(?2,?3))
            ON CONFLICT(key) DO UPDATE SET value=(
              SELECT json_group_object(key,value ORDER BY id) FROM (
                SELECT key,value,id FROM json_each(json_patch(kv.value, CASE
                  WHEN EXISTS(SELECT 1 FROM json_each(kv.value) WHERE key=?2) THEN json_object(?2,'')
                  ELSE excluded.value END))
                ORDER BY (value='') DESC,id DESC LIMIT 300))
            WHERE NOT EXISTS(SELECT 1 FROM json_each(kv.value) WHERE key=?2 AND value IN ('',?3))",
            params![format!("sender_aliases:{group}"), ocr, name])?;
    }
    Ok(())
}

pub(crate) fn history_names(db: &Connection, group: &str, student: &str) -> rusqlite::Result<Vec<String>> {
    let Some(Value::Object(aliases)) = ledger::kv(db, &format!("sender_aliases:{group}"))? else {
        return Ok(vec![student.to_owned()]);
    };
    let mut edges = HashMap::<&str, Vec<&str>>::new();
    for (alias, owner) in &aliases {
        let Some(owner) = owner.as_str().filter(|s| !s.is_empty()) else { continue };
        if aliases.get(owner).is_some_and(|v| v == "") {
            continue;
        }
        edges.entry(alias).or_default().push(owner);
        edges.entry(owner).or_default().push(alias);
    }
    let mut found = BTreeSet::new();
    let mut pending = vec![student];
    while let Some(name) = pending.pop() {
        if found.insert(name) && let Some(neighbors) = edges.get(name) {
            pending.extend(neighbors.iter().copied());
        }
    }
    // Prefer the fully resolved spelling when formatting a salutation.
    let mut names: Vec<_> = found.into_iter().collect();
    names.sort_by_key(|name| aliases.contains_key(*name));
    Ok(names.into_iter().map(str::to_owned).collect())
}
pub(super) fn s<'a>(r: &'a Value, k: &str) -> &'a str {
    r[k].as_str().unwrap_or_default()
}

#[cfg(test)]
#[test]
fn fs_ticket_054_alias_class() {
    let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
    let db = store.connection();
    let seen = |ocr, name| json!({"side":"left","sender":name,"extra":{"sender_alias":ocr}});
    remember_aliases(db, "合成群", &[seen("甲CQ", "甲💭Q"), seen("甲💭Q", "甲💭🌞"),
        seen("甲", "甲💭🌞"), seen("甲QQ", "甲💭🌞")]).unwrap();
    let expected = ["甲💭🌞", "甲", "甲CQ", "甲QQ", "甲💭Q"];
    for member in expected {
        assert_eq!(history_names(db, "合成群", member).unwrap(), expected);
        assert_eq!(history_names(db, "隔壁群", member).unwrap(), [member]);
    }
    remember_aliases(db, "合成群", &[seen("甲💭Q", "甲💭⭐")]).unwrap();
    assert_eq!(history_names(db, "合成群", "甲CQ").unwrap(), ["甲CQ"]);
    assert_eq!(history_names(db, "合成群", "甲💭Q").unwrap(), ["甲💭Q"]);
}
pub(super) fn notice(
    db: &Connection,
    g: &str,
    id: Option<i64>,
    at: &str,
    level: &str,
    body: &str,
) -> Result<()> {
    delivery::event(db, at, level, body, &json!({"group_name":g,"id":id}))
}
pub fn is_staff(settings: &Settings, name: &str) -> bool {
    if super::fingerprint::is_blank_sender(name) {
        return false;
    }
    settings.values["staff_names"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|w| !w.is_empty() && name.contains(w))
}
pub(super) fn staff_student_reply(
    db: &Connection,
    settings: &Settings,
    group: &str,
    sender: &str,
    text: &str,
    quote: &Value,
    at: &str,
) -> Result<Option<(String, String, Value)>> {
    use crate::quotes::{inline, matched_answer_question, strip_mention};
    let name = if let Some((short, tail)) = sender.split_once(['(', '（']) {
        if tail.strip_suffix([')', '）']) != Some(short) {
            return Ok(None);
        }
        short
    } else {
        sender
    };
    let own_name = settings.values["self_display_name"]
        .as_str()
        .unwrap_or_default();
    let Some(alias) = name
        .rsplit_once("答疑助教")
        .and_then(|(_, a)| a.strip_suffix("老师"))
    else {
        return Ok(None);
    };
    if alias.is_empty() || alias.chars().count() > 30 || name == own_name {
        return Ok(None);
    }
    let (quote, text) = if quote.is_object() {
        (quote.clone(), text.to_owned())
    } else if let Ok(Some(reply)) = inline(text) {
        reply
    } else {
        return Ok(None);
    };
    let who = s(&quote, "sender");
    let excerpt = text_key(s(&quote, "text"));
    if who.is_empty() || text_key(who) != text_key(own_name) || excerpt.chars().count() < 24 {
        return Ok(None);
    }
    let Some(qid) = matched_answer_question(db, group, at, &excerpt)? else {
        return Ok(None);
    };
    let same_student: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM questions WHERE group_name=? AND id=? AND student=?)",
        params![group, qid, alias],
        |r| r.get(0),
    )?;
    let reply = strip_mention(&text, who).to_owned();
    Ok(same_student.then(|| (alias.to_owned(), reply, quote)))
}
pub fn canonical(db: &Connection, g: &str, sender: &str, uncertain: bool) -> Result<String> {
    resolve_sender(db, g, sender, uncertain, true)
}

pub(super) fn remember_rejected<'a>(
    db: &mut Connection,
    group: &str,
    names: impl ExactSizeIterator<Item = &'a str>,
) -> Result<()> {
    if names.len() == 0 {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let key = format!("rejected_senders:{group}");
    let mut recent = ledger::kv(&tx, &key)?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    for name in names {
        recent.retain(|v| v != name);
        recent.push(json!(name));
        recent.drain(..recent.len().saturating_sub(50));
    }
    ledger::put(&tx, &key, &Value::Array(recent))?;
    tx.commit()?;
    Ok(())
}

pub(super) fn sentence_label(sender: &str) -> bool {
    let mut words = sender.split_whitespace().filter(|word| {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '\'' | '’'))
    });
    sender.contains([',', '.', ';', '?', '!', '，', '。', '；', '？', '！'])
        && (sender.chars().count() > 64 || words.nth(5).is_some())
}

#[cfg(test)]
#[test]
fn fs_read_054_rejected_names_keep_the_fifty_most_recent_distinct_spellings() {
    let mut store = crate::store::Store::open(":memory:".as_ref()).unwrap();
    let names: Vec<_> = (1..=50).map(|i| format!("合成标签{i}")).collect();
    remember_rejected(
        store.connection_mut(),
        "测试",
        names.iter().map(String::as_str),
    )
    .unwrap();
    remember_rejected(
        store.connection_mut(),
        "测试",
        ["合成标签1", "新标签"].into_iter(),
    )
    .unwrap();
    let expected: Vec<_> = names[2..]
        .iter()
        .map(String::as_str)
        .chain(["合成标签1", "新标签"])
        .collect();
    assert_eq!(
        store.get("rejected_senders:测试").unwrap(),
        Some(json!(expected))
    );
}

// With learn=false, use the same name matches as intake without registering a new spelling.
pub(super) fn resolve_sender(
    db: &Connection,
    g: &str,
    sender: &str,
    uncertain: bool,
    learn: bool,
) -> Result<String> {
    if sender.is_empty() {
        return Ok(String::new());
    }
    if super::fingerprint::is_visual_sender(sender) || super::fingerprint::is_blank_sender(sender) {
        return Ok(if uncertain {
            String::new()
        } else {
            sender.into()
        });
    }
    let key = format!("senders:{g}");
    let known = ledger::kv(db, &key)?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let clean = known.iter().filter_map(Value::as_str).collect::<Vec<_>>();
    let n = sender.chars().count();
    let name = norm_name(sender);
    let exact_only = exact_unicode_name_key(&name);
    let mixed = mention_name(sender) != sender;
    let fuller = clean
        .iter()
        .filter(|k| {
            !exact_only
                && n >= 2
                && k.chars().count() == n + 1
                && !mixed && mention_name(k) == **k
                && k.char_indices()
                    .any(|(i, c)| format!("{}{}", &k[..i], &k[i + c.len_utf8()..]) == sender)
        })
        .collect::<Vec<_>>();
    if !fuller.is_empty()
        && (clean.contains(&sender) || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM questions WHERE group_name=?1 AND student=?2)
                OR EXISTS(SELECT 1 FROM screen_messages WHERE group_name=?1 AND sender=?2 AND side='left' AND role IN ('student','old','staff'))",
            params![g,sender], |r| r.get::<_,bool>(0),
        )?)
    {
        // A complete short name belongs to its known owner. When cropped, either owner fits.
        return Ok(if uncertain { String::new() } else { sender.into() });
    }
    if fuller.len() == 1 {
        return Ok((*fuller[0]).to_owned());
    }
    if let Some(known) = clean
        .iter()
        .copied()
        .find(|&k| k == sender || exact_only && !mixed && mention_name(k) == k && norm_name(k) == name)
    {
        return Ok(known.into());
    }
    let fallback = if learn { sender } else { "" };
    if !uncertain && learn && !sentence_label(sender) {
        let mut names = known;
        names.push(json!(sender));
        names.drain(..names.len().saturating_sub(300));
        // Rejected spellings can still submit a genuine new message. Only learning is vetoed.
        db.execute(
            "INSERT INTO kv(key,value) SELECT ?1,?2 WHERE NOT EXISTS (
                SELECT 1 FROM kv, json_each(kv.value) AS entry WHERE kv.key=?3 AND entry.value=?4
            ) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![
                key,
                Value::Array(names).to_string(),
                format!("rejected_senders:{g}"),
                sender
            ],
        )?;
        return Ok(sender.into());
    }
    if !uncertain || mixed {
        return Ok(fallback.into());
    }
    let mut ranked = clean
        .iter()
        .filter(|k| k.chars().count().abs_diff(n) <= 1)
        .filter(|k| mention_name(k) == **k)
        .map(|k| (name_similarity(&norm_name(k), &name), *k))
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(a.1)));
    Ok(ranked
        .first()
        .filter(|(w, _)| *w >= 0.5 && ranked.get(1).is_none_or(|(v, _)| *w > *v))
        .map_or(fallback, |r| r.1)
        .to_owned())
}
#[derive(Default)]
pub(super) struct Outgoing {
    answers: Vec<String>,
    acks: BTreeSet<String>,
    issued: BTreeSet<String>,
}

impl Outgoing {
    fn add(&mut self, row: &Value) {
        let key = text_key(s(row, "text"));
        if row["kind"] == "ack" {
            if (row["phase"] == "submitting" || row["id"].is_i64()) && key.ends_with("收到") {
                self.issued.insert(key.clone());
            }
            self.acks.insert(key);
        } else {
            self.answers.push(key);
        }
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        // Sharing only a recipient or the word 收到 is not evidence that a
        // longer teacher reply is ours. Paragraph OCR can still be partial.
        self.acks.contains(key)
            // A one-digit OCR artifact following an actual short ACK
            // cannot prove an answer or confirm the submitted receipt.
            || key
                .strip_suffix(|c: char| c.is_ascii_digit())
                .is_some_and(|prefix| self.issued.contains(prefix))
            || self.answers.iter().any(|body| delivery::is_ours(key, body))
    }
}

pub fn ours(db: &Connection, g: &str, settings: &Settings) -> Result<Vec<String>> {
    let outgoing = outgoing(db, g, settings)?;
    Ok(outgoing.answers.into_iter().chain(outgoing.acks).collect())
}

pub(super) fn outgoing(db: &Connection, g: &str, settings: &Settings) -> Result<Outgoing> {
    let qs = rows(
        db,
        "SELECT id,student,status,answer,answer_messages,sent_segments FROM questions WHERE group_name=? ORDER BY id DESC LIMIT 30",
        [g],
    )?;
    let mut outgoing = Outgoing::default();
    for row in ledger::recent(db, g, 300)? {
        outgoing.add(&row);
    }
    let mut students = BTreeSet::new();
    for r in qs {
        students.insert(s(&r, "student").to_owned());
        let id = &r["id"];
        if let Some(p) = ledger::kv(db, &format!("delivery_pending:{id}"))? {
            outgoing.add(&p);
        }
        let sent = r["sent_segments"].as_u64().unwrap_or(0) as usize;
        let status = s(&r, "status");
        if status == "HUMAN" && sent == 0 {
            continue;
        }
        let frozen = s(&r, "answer_messages");
        if !frozen.is_empty() && status != "SENT" {
            let messages = serde_json::from_str::<Vec<String>>(frozen).unwrap_or_default();
            outgoing
                .answers
                .extend(messages.iter().take(sent).map(|t| text_key(t)))
        } else if status == "SENT" || sent != 0 {
            outgoing.answers.push(text_key(
                s(&r, "answer")
                    .split("\n\n【老师")
                    .next()
                    .unwrap_or_default(),
            ))
        }
    }
    let ack = settings.values["ack_text"].as_str().unwrap_or_default();
    for student in students {
        let prefix = delivery::prefix(
            settings.values["reply_prefix"].as_str().unwrap_or_default(),
            &student,
        )?;
        outgoing.acks.insert(text_key(&format!("{prefix}{ack}")));
    }
    outgoing.acks.insert(text_key(ack));
    outgoing.acks.remove("");
    outgoing.answers.retain(|v| !v.is_empty());
    Ok(outgoing)
}
pub fn waiting(db: &Connection, g: &str) -> Result<Vec<Value>> {
    let mut out = vec![];
    for r in rows(
        db,
        "SELECT id,student FROM questions WHERE group_name=? AND status IN ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED') AND ack_state IN ('PENDING','DUE') ORDER BY id DESC",
        [g],
    )? {
        if ledger::kv(db, &format!("delivery_pending:{}", r["id"]))?
            .is_none_or(|v| v["kind"] != "ack")
        {
            out.push(r)
        }
    }
    Ok(out)
}
pub(super) fn pending_blank_ack(db: &Connection, g: &str, observed: &str) -> Result<bool> {
    let pending = rows(
        db,
        &format!("SELECT q.student,k.value {}
         AND json_extract(k.value,'$.kind')='ack' AND json_extract(k.value,'$.phase')='submitting'",
         super::ack_claim::pending_in_group(super::ack_claim::Candidates::Bare)),
        [g],
    )?;
    for p in pending {
        let student = s(&p, "student");
        if super::fingerprint::is_blank_sender(student) {
            let intent = ledger::decode(s(&p, "value"))?;
            let body = s(&intent, "text");
            if super::receipts::exact_addressed_ack(body, student, observed)
                && !delivery::recorded_ack(db, g, student, body, &intent)?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub fn ack_copy(db: &Connection, g: &str, settings: &Settings, fp: &str) -> Result<bool> {
    let ack = settings.values["ack_text"].as_str().unwrap_or_default();
    for r in waiting(db, g)? {
        if fp == text_key(ack)
            || fp
                == text_key(&format!(
                    "{}{ack}",
                    delivery::prefix(
                        settings.values["reply_prefix"].as_str().unwrap_or_default(),
                        s(&r, "student")
                    )?
                ))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// OCR sometimes drops the space after a nickname. Do not use an arbitrary
/// nickname prefix to split two people with similar names.
static REPLY_LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:这(?:道题|一题|个空|题|一空)|这里(?:要|应该|是|选|填)|先(?:看|找|读)|第\s*\d+\s*[题空]|(?:选|答案是)\s*[A-D]\b)").unwrap()
});

pub(super) fn explanation(text: &str) -> bool {
    REPLY_LEAD
        .find(text.trim_start())
        .is_some_and(|m| m.start() == 0)
}

fn joined_body(token: &str) -> Option<&str> {
    let start = token.chars().next()?.len_utf8();
    let rest = &token[start..];
    let pos = [
        rest.find("收到"),
        rest.find("稍等"),
        REPLY_LEAD.find(rest).map(|m| m.start()),
    ]
    .into_iter()
    .flatten()
    .min()?;
    Some(&rest[pos..])
}

pub(super) fn teacher_mentions<'a>(
    text: &str,
    students: impl Iterator<Item = &'a str> + Clone,
) -> Option<BTreeSet<&'a str>> {
    let mut matches = BTreeSet::new();
    let mut addressed = false;
    for token in text
        .split_whitespace()
        .filter_map(|t| t.strip_prefix(['@', '＠']))
    {
        let Some(first) = token.chars().next() else {
            continue;
        };
        let first = first.to_string();
        let unicode = exact_unicode_name_key(&norm_name(&first));
        addressed = true;
        let token = token.nfc().collect::<String>();
        let joined = joined_body(&token);
        let key = norm_name(&token);
        let prefix = norm_name(
            token
                .split(['，', ',', '：', ':', '、'])
                .next()
                .unwrap_or_default(),
        );
        // A known nickname can itself contain punctuation. Prefer the complete, longest name.
        let name = students
            .clone()
            .filter_map(|name| {
                let full = name.nfc().collect::<String>();
                let exact = token.strip_prefix(&full).is_some_and(|rest| {
                    rest.is_empty() || rest.starts_with(['，', ',', '：', ':', '、'])
                });
                let nick = norm_name(name);
                let folded = !unicode && !nick.is_empty() && (nick == key || nick == prefix);
                let compact = joined
                    .and_then(|body| token.strip_suffix(body))
                    .is_some_and(|before| {
                        before == full || !unicode && !nick.is_empty() && norm_name(before) == nick
                    });
                (!full.is_empty() && (exact || folded || compact)).then_some((
                    exact,
                    folded,
                    full.len(),
                    name,
                ))
            })
            .max();
        if let Some((_, _, _, name)) = name {
            matches.insert(name);
        }
    }
    addressed.then_some(matches)
}

fn teacher_acked(
    db: &Connection,
    g: &str,
    text: &str,
    quote: &Value,
    epoch: f64,
    at: &str,
) -> Result<()> {
    let waiting = waiting(db, g)?;
    let who = norm_name(s(quote, "sender"));
    let head = norm_name(&text.chars().take(24).collect::<String>());
    let mentions = teacher_mentions(text, waiting.iter().map(|r|s(r,"student")));
    let named = waiting.iter().find(|r| {
        let n = norm_name(s(r, "student"));
        if !who.is_empty() {
            n == who
        } else if let Some(names) = &mentions {
            names.contains(s(r, "student"))
        } else {
            !n.is_empty() && !exact_unicode_name_key(&n) && head.contains(&n)
        }
    });
    let fallback = waiting.len() == 1
        && who.is_empty()
        && mentions.is_none()
        && !text.trim_start().starts_with(['@', '＠']);
    if let Some(r) = named.or_else(|| fallback.then(|| &waiting[0])) {
        let id = r["id"].as_i64();
        db.execute("UPDATE questions SET ack_state='SENT', ack_at=? WHERE id=? AND ack_state IN ('PENDING','DUE')",params![epoch,id])?;
        notice(
            db,
            g,
            id,
            at,
            "INFO",
            &format!(
                "{g}：老师已经给 {} 回了“收到”，程序不再重复回，讲解照常",
                s(r, "student")
            ),
        )?
    }
    Ok(())
}
pub fn open(status: &str) -> bool {
    matches!(
        status,
        "COLLECTING"
            | "READY"
            | "CLASSIFYING"
            | "NEEDS_CONTEXT"
            | "CLASSIFIED"
            | "ANSWERING"
            | "ANSWERED"
    )
}

#[cfg(test)]
#[test]
fn fs_read_046_emoji_address_and_readback() {
    use crate::store::Store;
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let db = store.connection();
    for name in ["甲", "甲C", "甲Q"] {
        assert_eq!(canonical(db, "合成群", name, false).unwrap(), name);
    }
    assert_eq!(canonical(db, "合成群", "甲💭", true).unwrap(), "甲💭");
    for name in ["甲💭", "甲🌞", "甲乙💭", "甲乙"] {
        assert_eq!(canonical(db, "合成群", name, false).unwrap(), name);
    }
    for name in ["甲💭", "甲乙", "甲🌞"] {
        assert_eq!(canonical(db, "合成群", name, true).unwrap(), name);
    }
    for (name, expected) in [
        ("X💭", "＠X "), ("💭", "＠💭 "), ("甲👩🏽‍🏫乙", "＠甲乙 "), ("1️⃣", "＠1️⃣ "),
        ("A.", "＠A. "), ("ξ.💭", "＠ξ. "), ("🌨️.", "＠🌨️. "),
    ] {
        assert_eq!(delivery::prefix("＠{name} ", name).unwrap(), expected);
    }
    for (sent, observed) in [
        ("＠X💭 收到", "@XQ收到"),
        ("＠💭 同学先读最后一句。", "@Q同学先读最后一句。"),
    ] {
        assert!(delivery::is_ours(&text_key(observed), &text_key(sent)));
    }
}
fn takeover(status: &str) -> bool {
    open(status) || matches!(status, "SKIPPED" | "FAILED")
}
fn pick<'a>(candidates: impl Iterator<Item = &'a Value>) -> Option<&'a Value> {
    let mut done = None;
    for r in candidates {
        if takeover(s(r, "status")) || r["status"] == "SENDING" {
            return Some(r);
        }
        if done.is_none() && matches!(s(r, "status"), "HUMAN" | "SENT") {
            done = Some(r)
        }
    }
    done
}
pub(crate) fn explicit_teacher_ack(text: &str) -> bool {
    static ACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:收到(?:了?[,，、\s]*稍等(?:一下)?)?|好的?|稍等(?:一下)?|马上|在的?|嗯+|ok|OK|好)(?:了|哈|啊|呀|哦|喔)*[!！。.~～]*$").unwrap()
    });
    let body = teacher_body(text);
    ACK.is_match(body) || text_key(body) == "收到老师马上看"
}

pub(super) fn teacher_ack_text(st: &Settings, text: &str) -> bool {
    let configured = text_key(st.values["ack_text"].as_str().unwrap_or_default());
    explicit_teacher_ack(text)
        || !configured.is_empty() && text_key(teacher_body(text)) == configured
}

fn teacher_body(text: &str) -> &str {
    static MENTIONS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[\s\x1c-\x1f]*(?:[@＠][^\s\x1c-\x1f]+[\s\x1c-\x1f]*)+").unwrap()
    });
    let ocr_space = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    if let Some(after) = text.trim_start_matches(ocr_space).strip_prefix(['@', '＠'])
        && let Some(token) = after.split(ocr_space).next()
        && let Some(body) = joined_body(token)
    {
        return &after[token.len() - body.len()..];
    }
    // Strip leading recipients, including the compact "＠学生，稍等" form.
    let rest = MENTIONS
        .find(text)
        .map_or(text, |m| &text[m.end()..])
        .trim_matches(ocr_space);
    if rest.is_empty() {
        text.trim_start_matches(ocr_space)
            .strip_prefix(['@', '＠'])
            .and_then(|v| v.split_once(['，', ',', '：', ':', '、']))
            .map_or(rest, |(_, body)| body.trim_matches(ocr_space))
    } else {
        rest
    }
}

#[derive(Default)]
pub struct TeacherMemory {
    last: HashMap<String, (i64, f64)>,
}
impl TeacherMemory {
    pub fn reply(
        &mut self,
        db: &Connection,
        g: &str,
        text: &str,
        quote: &Value,
        ack: Option<bool>,
        epoch: f64,
        at: &str,
    ) -> Result<Option<i64>> {
        let rest = teacher_body(text);
        if ack == Some(true)
            || text_key(rest).chars().count() <= 2 && !explanation(rest)
            || ack.is_none() && explicit_teacher_ack(text)
        {
            teacher_acked(db, g, text, quote, epoch, at)?;
            return Ok(None);
        }
        let date = Local
            .timestamp_opt(epoch.floor() as i64, 0)
            .single()
            .unwrap_or_else(Local::now)
            - TimeDelta::hours(24);
        let qs = rows(
            db,
            "SELECT id,student,status,answer,answer_messages,sent_segments,summary FROM questions WHERE group_name=? AND created_at>=? ORDER BY id DESC",
            params![g, date.to_rfc3339_opts(SecondsFormat::Secs, false)],
        )?;
        let mut target = None;
        let who = norm_name(s(quote, "sender"));
        if !who.is_empty() {
            let said = text_key(s(quote, "text"))
                .chars()
                .take(24)
                .collect::<String>();
            if !said.is_empty() {
                for m in rows(
                    db,
                    "SELECT question_id,text FROM screen_messages WHERE group_name=? AND role='student' AND question_id IS NOT NULL ORDER BY id DESC LIMIT 200",
                    [g],
                )? {
                    if text_key(s(&m, "text")).contains(&said)
                        && let Some(r) = qs.iter().find(|r| {
                            r["id"] == m["question_id"] && norm_name(s(r, "student")) == who
                        })
                    {
                        target = Some(r);
                        break;
                    }
                }
            }
            if target.is_none() {
                target = pick(qs.iter().filter(|r| norm_name(s(r, "student")) == who))
            }
        }
        let mentions = teacher_mentions(text, qs.iter().map(|r|s(r,"student")));
        if target.is_none()
            && let Some(names) = &mentions
        {
            target = pick(qs.iter().filter(|r| names.contains(s(r, "student"))));
        } else if target.is_none() && who.is_empty() {
            let head = norm_name(&text.chars().take(24).collect::<String>());
            let key = norm_name(text);
            let contains = |r: &&Value, h: &str| {
                let n = norm_name(s(r, "student"));
                !n.is_empty() && !exact_unicode_name_key(&n) && h.contains(&n)
            };
            let head_named = qs.iter().any(|r| contains(&r, &head));
            target = pick(
                qs.iter()
                    .filter(|r| contains(r, if head_named { &head } else { &key })),
            )
        }
        if target.is_none()
            && who.is_empty()
            && mentions.is_none()
            && !text.trim_start().starts_with(['@', '＠'])
            && let Some((id, when)) = self.last.get(g)
            && epoch - when < 1800.
        {
            target = qs.iter().find(|r| r["id"] == *id)
        }
        let Some(r) = target else { return Ok(None) };
        let id = r["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
        self.last.insert(g.into(), (id, epoch));
        let status = s(r, "status");
        let name = s(r, "student");
        if status == "SENDING" {
            notice(
                db,
                g,
                Some(id),
                at,
                "ERROR",
                &format!(
                    "{g}：{name} 这道题正在发送，老师又人工回复了；剩下的段是否还要发，请在工作台决定"
                ),
            )?
        } else if matches!(status, "SENT" | "HUMAN") {
            let addition = if status == "HUMAN" {
                text.to_owned()
            } else {
                format!("【老师补充】{text}")
            };
            let answer = format!("{}\n\n{addition}", s(r, "answer").trim_end());
            db.execute(
                "UPDATE questions SET answer=? WHERE id=?",
                params![answer.trim(), id],
            )?;
        } else if takeover(status) {
            let frozen =
                serde_json::from_str::<Vec<String>>(s(r, "answer_messages")).unwrap_or_default();
            let sent = frozen
                .iter()
                .take(r["sent_segments"].as_u64().unwrap_or(0) as usize)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n\n");
            let body = if sent.is_empty() {
                text.to_owned()
            } else {
                format!("{sent}\n\n【老师人工回复】\n{text}")
            };
            db.execute("UPDATE questions SET status='HUMAN', answer=?,summary='（老师人工回复）' WHERE id=?",params![body,id])?;
            notice(
                db,
                g,
                Some(id),
                at,
                "INFO",
                &format!("{g}：{name} 的问题老师已人工回复，程序不再发送，回复内容已记录"),
            )?;
        } else {
            return Ok(None);
        }
        Ok(Some(id))
    }
}
