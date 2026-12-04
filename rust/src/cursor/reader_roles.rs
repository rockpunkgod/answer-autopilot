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
pub(super) fn s<'a>(r: &'a Value, k: &str) -> &'a str {
    r[k].as_str().unwrap_or_default()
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
    if sender.is_empty() {
        return Ok(String::new());
    }
    if super::fingerprint::is_visual_sender(sender) {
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
    let fuller = clean
        .iter()
        .filter(|k| {
            !exact_only
                && n >= 2
                && k.chars().count() == n + 1
                && k.char_indices()
                    .any(|(i, c)| format!("{}{}", &k[..i], &k[i + c.len_utf8()..]) == sender)
        })
        .collect::<Vec<_>>();
    if !fuller.is_empty()
        && (clean.contains(&sender) || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM questions WHERE group_name=?1 AND student=?2)
                OR EXISTS(SELECT 1 FROM messages WHERE group_name=?1 AND sender=?2 AND side='left' AND role IN ('student','old','staff'))",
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
        .find(|&k| k == sender || exact_only && norm_name(k) == name)
    {
        return Ok(known.into());
    }
    if !uncertain {
        let mut names = known;
        names.push(json!(sender));
        names.drain(..names.len().saturating_sub(300));
        db.execute("INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,Value::Array(names).to_string()])?;
        return Ok(sender.into());
    }
    let mut ranked = clean
        .iter()
        .filter(|k| k.chars().count().abs_diff(n) <= 1)
        .map(|k| (name_similarity(&norm_name(k), &name), *k))
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(a.1)));
    Ok(ranked
        .first()
        .filter(|(w, _)| *w >= 0.5 && ranked.get(1).is_none_or(|(v, _)| *w > *v))
        .map_or(sender, |r| r.1)
        .to_owned())
}
pub fn ours(db: &Connection, g: &str, settings: &Settings) -> Result<Vec<String>> {
    let qs = rows(
        db,
        "SELECT id,student,status,answer,answer_messages,sent_segments FROM questions WHERE group_name=? ORDER BY id DESC LIMIT 30",
        [g],
    )?;
    let mut bodies = ledger::recent(db, g, 300)?
        .iter()
        .map(|e| text_key(s(e, "text")))
        .collect::<Vec<_>>();
    let mut students = BTreeSet::new();
    for r in qs {
        students.insert(s(&r, "student").to_owned());
        let id = &r["id"];
        if let Some(p) = ledger::kv(db, &format!("delivery_pending:{id}"))? {
            bodies.push(text_key(s(&p, "text")))
        }
        let sent = r["sent_segments"].as_u64().unwrap_or(0) as usize;
        let status = s(&r, "status");
        if status == "HUMAN" && sent == 0 {
            continue;
        }
        let frozen = s(&r, "answer_messages");
        if !frozen.is_empty() && status != "SENT" {
            let messages = serde_json::from_str::<Vec<String>>(frozen).unwrap_or_default();
            bodies.extend(messages.iter().take(sent).map(|t| text_key(t)))
        } else if status == "SENT" || sent != 0 {
            bodies.push(text_key(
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
        bodies.push(text_key(&format!("{prefix}{ack}")))
    }
    bodies.push(text_key(ack));
    bodies.retain(|v| !v.is_empty());
    Ok(bodies)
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

fn unicode_mentions<'a>(text: &str, questions: &'a [Value]) -> Option<BTreeSet<&'a str>> {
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
        if !read_name(&first) || !exact_unicode_name_key(&norm_name(&first)) {
            continue;
        }
        addressed = true;
        let token = token.nfc().collect::<String>();
        // A known nickname can itself contain punctuation. Prefer the complete, longest name.
        let name = questions
            .iter()
            .map(|r| s(r, "student"))
            .filter_map(|name| {
                let full = name.nfc().collect::<String>();
                let rest = token.strip_prefix(&full)?;
                (!full.is_empty()
                    && (rest.is_empty() || rest.starts_with(['，', ',', '：', ':', '、'])))
                .then_some((full.len(), name))
            })
            .max();
        if let Some((_, name)) = name {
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
    let mentions = unicode_mentions(text, &waiting);
    let named = waiting.iter().find(|r| {
        let n = norm_name(s(r, "student"));
        if let Some(names) = &mentions {
            names.contains(s(r, "student"))
        } else {
            !n.is_empty() && (n == who || !exact_unicode_name_key(&n) && head.contains(&n))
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
        Regex::new(r"^(?:收到|好的?|稍等(?:一下)?|马上|在的?|嗯+|ok|OK|好)(?:了|哈|啊|呀|哦|喔)*[!！。.~～]*$").unwrap()
    });
    ACK.is_match(teacher_body(text))
}

fn teacher_body(text: &str) -> &str {
    static MENTIONS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[\s\x1c-\x1f]*(?:[@＠][^\s\x1c-\x1f]+[\s\x1c-\x1f]*)+").unwrap()
    });
    let ocr_space = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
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
            || text_key(rest).chars().count() <= 2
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
        if !s(quote, "sender").is_empty() {
            let said = text_key(s(quote, "text"))
                .chars()
                .take(24)
                .collect::<String>();
            if !said.is_empty() {
                for m in rows(
                    db,
                    "SELECT question_id,text FROM messages WHERE group_name=? AND role='student' AND question_id IS NOT NULL ORDER BY id DESC LIMIT 200",
                    [g],
                )? {
                    if text_key(s(&m, "text")).contains(&said) {
                        target = qs.iter().find(|r| r["id"] == m["question_id"]);
                        break;
                    }
                }
            }
            if target.is_none() {
                let who = norm_name(s(quote, "sender"));
                target = pick(qs.iter().filter(|r| norm_name(s(r, "student")) == who))
            }
        }
        let mentions = unicode_mentions(text, &qs);
        if target.is_none()
            && let Some(names) = &mentions
        {
            target = pick(qs.iter().filter(|r| names.contains(s(r, "student"))));
        } else if target.is_none() {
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
