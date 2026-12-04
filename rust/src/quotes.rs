//! Attach the particular pre-existing chat message a student quoted.
use crate::cursor::{
    fingerprint::{shared_run, similar, text_key},
    ledger::{answers_before, event_timestamp},
};
use crate::segments::answer_messages;
use crate::store::rows;
use fancy_regex::Regex as Fancy;
use regex::Regex;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::LazyLock};

type Error = Box<dyn std::error::Error>;
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn first(text: &str, n: usize) -> &str {
    text.char_indices()
        .nth(n)
        .map_or(text, |(idx, _)| &text[..idx])
}
fn stamp(v: &Value) -> Option<f64> {
    v.as_f64()
        .filter(|n| n.is_finite())
        .or_else(|| event_timestamp(s(v)))
}
#[derive(Clone, Eq, Hash, PartialEq)]
struct Source {
    text: String,
    role: &'static str,
    qid: Option<i64>,
}

pub(crate) fn strip_mention<'a>(text: &'a str, sender: &str) -> &'a str {
    let trimmed = text.trim();
    let Some(rest) = trimmed
        .strip_prefix(['@', '＠'])
        .and_then(|s| s.strip_prefix(sender))
    else {
        return trimmed;
    };
    let parenthetical = rest
        .strip_prefix('(')
        .and_then(|s| s.strip_prefix(sender))
        .and_then(|s| s.strip_prefix(')'))
        .or_else(|| {
            rest.strip_prefix('（')
                .and_then(|s| s.strip_prefix(sender))
                .and_then(|s| s.strip_prefix('）'))
        });
    parenthetical.unwrap_or(rest).trim_start()
}

pub(crate) fn inline(text: &str) -> Result<Option<(Value, String)>, Error> {
    static HEAD: LazyLock<Fancy> = LazyLock::new(|| {
        Fancy::new(
            r"\A[\s\x1c-\x1f]*([^\s\x1c-\x1f()（）:：]{1,30})[(（]\1[)）][\s\x1c-\x1f]*[:：]",
        )
        .unwrap()
    });
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)\A(.+(?:\.{3,}|…+|⋯+))[ \t]*\r?\n[\s\x1c-\x1f]*([^\s\x1c-\x1f][\s\S]*)\z")
            .unwrap()
    });
    static ASK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:老师|那|我|请问|还有|但是|可是|为什么|为啥|是不是|这个|这[道句题空]|好的|明白|谢谢|作文|题目|原文)").unwrap()
    });
    let Some(head) = HEAD.captures(text)? else {
        return Ok(None);
    };
    let tail = text[head.get(0).unwrap().end()..].trim();
    let Some(cap) = SPLIT.captures(tail) else {
        return Ok(None);
    };
    let reply = strip_mention(&cap[2], &head[1]);
    Ok(ASK
        .is_match(reply)
        .then(|| (json!({"sender":&head[1],"text":&cap[1]}), reply.to_owned())))
}

pub(crate) fn matched_answer_question(
    db: &Connection,
    group: &str,
    at: &str,
    excerpt: &str,
) -> super::cursor::delivery::Result<Option<i64>> {
    let receipts: HashSet<_> = answers_before(db, group, at, None, None)?
        .into_iter()
        .map(|r| Source {
            text: s(&r["text"]).to_owned(),
            role: "answer",
            qid: r["question_id"].as_i64(),
        })
        .collect();
    let matched = receipt_matches(excerpt, &receipts);
    Ok((matched.len() == 1)
        .then(|| matched.iter().next().and_then(|r| r.qid))
        .flatten())
}

fn receipt_matches(excerpt: &str, receipts: &HashSet<Source>) -> HashSet<Source> {
    let exact: HashSet<_> = receipts
        .iter()
        .filter(|r| text_key(&r.text).contains(excerpt))
        .cloned()
        .collect();
    let n = excerpt.chars().count();
    if !exact.is_empty() || n < 24 {
        return exact;
    }
    let scores: Vec<_> = receipts
        .iter()
        .map(|r| (r, similar(excerpt, first(&text_key(&r.text), n))))
        .collect();
    let best = scores.iter().map(|(_, v)| *v).fold(0.0, f64::max);
    scores
        .into_iter()
        .filter(|(_, v)| best >= 0.93 && best - v < 0.06)
        .map(|(r, _)| r.clone())
        .collect()
}

fn bubbles(
    db: &Connection,
    group: &str,
    mid: i64,
    excerpt: &str,
    cutoff: Option<f64>,
) -> Result<Vec<(String, f64)>, Error> {
    let Some(cutoff) = cutoff else {
        return Ok(vec![]);
    };
    if excerpt.chars().count() < 24 {
        return Ok(vec![]);
    };
    static MENTION: LazyLock<Fancy> =
        LazyLock::new(|| Fancy::new(r"\A\s*[@＠][^\s，,]{1,32}?\s*(?=同学)").unwrap());
    let mut found = Vec::new();
    for row in rows(
        db,
        "SELECT seen_at,text FROM messages WHERE group_name=? AND side='right' AND role='self' AND kind='text' AND id<? ORDER BY id DESC LIMIT 300",
        params![group, mid],
    )? {
        if let (Some(at), Some(raw)) = (stamp(&row["seen_at"]), row["text"].as_str())
            && at <= cutoff
            && text_key(raw).contains(excerpt)
        {
            let after = MENTION.find(raw)?.map_or(raw, |m| &raw[m.end()..]);
            found.push((text_key(after), at));
        }
    }
    Ok(found)
}

fn archived(
    db: &Connection,
    group: &str,
    qid: i64,
    cutoff: Option<f64>,
    bubbles: &[(String, f64)],
    limit: i64,
) -> Result<(HashSet<Source>, HashSet<Source>), Error> {
    let mut available = HashSet::new();
    let mut witnessed = HashSet::new();
    let older = rows(
        db,
        "SELECT q.id,q.answer,q.answer_messages,q.sent_segments,q.sent_at,q.created_at,q.status,p.value AS interrupted FROM questions q LEFT JOIN kv p ON p.key='delivered_before:' || q.id WHERE q.group_name=? AND q.id<=? AND (p.key IS NOT NULL OR q.sent_segments>0) ORDER BY q.id DESC LIMIT 200",
        params![group, qid],
    )?;
    for old in older {
        let finished = old["status"] == "SENT"
            && cutoff
                .zip(stamp(&old["sent_at"]))
                .is_some_and(|(end, sent)| sent <= end);
        if !finished && bubbles.is_empty() {
            continue;
        }
        let Ok(Value::Array(frozen)) = answer_messages(&old, limit) else {
            continue;
        };
        let mut prior = if let Some(raw) = old["interrupted"].as_str().filter(|v| !v.is_empty()) {
            let Ok(value) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            s(&value).to_owned()
        } else {
            String::new()
        };
        if !bubbles.is_empty()
            && prior.is_empty()
            && old["status"] == "SENT"
            && !s(&old["answer_messages"]).is_empty()
            && let Some(first) = frozen.first().and_then(Value::as_str)
        {
            let paragraphs: Vec<_> = s(&old["answer"]).split("\n\n").collect();
            if let Some(i) = paragraphs
                .iter()
                .position(|p| !p.is_empty() && (first == *p || first.ends_with(&format!(" {p}"))))
            {
                prior = paragraphs[..i].join("\n\n");
            }
        }
        let count = old["sent_segments"].as_i64().unwrap_or(0);
        let end = if count < 0 {
            frozen.len().saturating_sub(count.unsigned_abs() as usize)
        } else {
            count as usize
        };
        let delivered: Vec<_> = frozen.iter().take(end).filter_map(Value::as_str).collect();
        let source = |text: &str| Source {
            text: text.to_owned(),
            role: "answer",
            qid: old["id"].as_i64(),
        };
        if finished {
            available.extend(delivered.iter().map(|text| source(text)));
        }
        let Some(created) = stamp(&old["created_at"]) else {
            continue;
        };
        if bubbles.is_empty() {
            continue;
        }
        for p in prior
            .split("\n\n")
            .filter(|_| !prior.is_empty())
            .chain(delivered)
        {
            let key = text_key(p);
            let n = key.chars().count();
            if bubbles.iter().any(|(bubble, at)| {
                created <= *at
                    && n.abs_diff(bubble.chars().count()) as f64 <= (n as f64 * 0.12).max(3.0)
                    && similar(&key, bubble) >= 0.92
            }) {
                witnessed.insert(source(p));
            }
        }
    }
    Ok((available, witnessed))
}

fn pick_one(set: HashSet<Source>) -> Option<Source> {
    if set.len() == 1 {
        set.into_iter().next()
    } else {
        None
    }
}

fn source(
    db: &Connection,
    row: &Value,
    part: &Value,
    sender: &str,
    excerpt: &str,
    self_name: &str,
    limit: i64,
) -> Result<Option<Source>, Error> {
    let n = excerpt.chars().count();
    if n < 4 || sender.is_empty() {
        return Ok(None);
    }
    let group = s(&row["group_name"]);
    let qid = row["id"].as_i64().unwrap_or(0);
    let mid = part["id"].as_i64().unwrap_or(0);
    let messages = rows(
        db,
        "SELECT question_id,text FROM messages WHERE group_name=? AND sender=? AND side='left' AND role='student' AND kind='text' AND question_id IS NOT NULL AND id<? ORDER BY id DESC LIMIT 300",
        params![group, sender, mid],
    )?;
    let mut candidates: HashSet<_> = messages
        .iter()
        .map(|m| Source {
            text: s(&m["text"]).to_owned(),
            role: "message",
            qid: m["question_id"].as_i64(),
        })
        .collect();
    if text_key(sender) == text_key(self_name) {
        let at = part["seen_at"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| s(&row["created_at"]));
        let receipts: HashSet<_> = answers_before(db, group, at, None, Some(qid))?
            .into_iter()
            .map(|e| Source {
                text: s(&e["text"]).to_owned(),
                role: "answer",
                qid: e["question_id"].as_i64(),
            })
            .collect();
        let exact = receipt_matches(excerpt, &receipts);
        if !exact.is_empty() {
            return Ok(pick_one(exact));
        }
        let cutoff = event_timestamp(at);
        let observed = bubbles(db, group, mid, excerpt, cutoff)?;
        let (finished, witnessed) = archived(db, group, qid, cutoff, &observed, limit)?;
        if !witnessed.is_empty() {
            return Ok(pick_one(witnessed));
        }
        candidates.extend(receipts);
        candidates.extend(finished);
    }
    let scores: Vec<_> = candidates
        .into_iter()
        .map(|c| {
            let v = shared_run(excerpt, &text_key(&c.text));
            (c, v)
        })
        .collect();
    let best = scores.iter().map(|(_, v)| *v).max().unwrap_or(0);
    if (best as f64) < (n as f64 * 0.75).max(4.0) {
        return Ok(None);
    }
    Ok(pick_one(
        scores
            .into_iter()
            .filter(|(_, v)| *v == best)
            .map(|(c, _)| c)
            .collect(),
    ))
}

pub fn resolve(
    db: &Connection,
    self_name: &str,
    limit: i64,
    row: &Value,
    parts: &mut [Value],
) -> Result<Vec<i64>, Error> {
    let mut linked = Vec::new();
    for part in parts {
        let mut own = s(&part["text"]).to_owned();
        let raw = s(&part["quote"]);
        let quote = if raw.is_empty() {
            Value::Null
        } else {
            let Ok(q) = serde_json::from_str(raw) else {
                continue;
            };
            q
        };
        let quote = if quote.is_null() {
            let Some((q, words)) = inline(&own)? else {
                continue;
            };
            own = words;
            q
        } else {
            quote
        };
        let (Some(sender), Some(excerpt)) = (quote["sender"].as_str(), quote["text"].as_str())
        else {
            continue;
        };
        let who = if sender.is_empty() { "某人" } else { sender };
        let hit = source(
            db,
            row,
            part,
            sender.trim(),
            first(&text_key(excerpt), 160),
            self_name,
            limit,
        )?;
        let (text, role, qid) = hit
            .as_ref()
            .map_or((excerpt, "unresolved", None), |h| (&*h.text, h.role, h.qid));
        let label = if role == "answer" {
            "老师之前的讲解".into()
        } else {
            format!("{who} 之前的消息")
        };
        part["text"] = json!(format!(
            "{own}\n（这条是引用回复：学生引用了{label}，被引用的原文是：「{}」。学生这次的话针对的就是这段内容。）",
            first(text, 2000)
        ));
        part["student_text"] = own.into();
        let key = text_key(excerpt);
        let exact = role == "answer" && key.chars().count() >= 24 && text_key(text).contains(&key);
        part["quoted"] =
            json!({"sender":who,"text":text,"source":role,"question_id":qid,"exact":exact});
        if let Some(id) = qid
            && id != 0
            && Some(id) != row["id"].as_i64()
        {
            linked.push(id);
        }
    }
    Ok(linked)
}
