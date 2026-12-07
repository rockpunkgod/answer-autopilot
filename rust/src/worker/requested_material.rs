use super::{items, s};
use crate::cursor::{controls::name_matches, fingerprint::text_key};
use crate::store::rows;
use crate::{config::truthy, intake_text::bare_ack};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::LazyLock;
mod passages;

static MATERIAL_POINTER: LazyLock<Regex> = LazyLock::new(|| {
    let material = r"(?:原文|题目|题面|原题|答案|选项|材料|作文|习作|(?:读后)?续写|这(?:一)?页)";
    let location = r"(?:(?:这|那)?(?:上面|下面|上边|下边)|(?:这|那)(?:里|儿|一页|一张)|[上下]图)";
    let subject = format!(r"{material}(?:的?{material})?");
    let present = r"(?:这(?:个|份|一?[张页]|里)?|上面|下面|[上下]图)(?:就)?是";
    let attach = r"(?:我)?(?:附上|补发)(?:了|一下)?";
    Regex::new(&format!(
        r"\A(?:老师[，, ]*)?(?:(?:{present}|{attach})[ ]*(?:(?:这|一)[份篇道页张])?{subject}|{subject}(?:就)?在{location})[。！!呀啊]*\z"
    )).unwrap()
});

fn is_pointer(text: &str) -> bool {
    let words = text.trim();
    words.chars().count() <= 40 && MATERIAL_POINTER.is_match(words)
}

pub(super) fn student_pointer(part: &Value, student: &str) -> bool {
    let words = part["student_text"].as_str().unwrap_or_else(|| s(&part["text"]));
    let from_student = |quote: &Value| name_matches(s(&quote["sender"]), student, false, 0);
    if is_pointer(words) {
        return match &part["quote"] {
            Value::String(raw) if !raw.is_empty() => {
                serde_json::from_str(raw).is_ok_and(|quote| from_student(&quote))
            }
            quote if truthy(quote) => from_student(quote),
            _ => !truthy(&part["quoted"]) || from_student(&part["quoted"]),
        };
    }
    // Queued reviews can still have the inline quote and the reply in a single bubble.
    !truthy(&part["quote"]) && !truthy(&part["quoted"])
        && crate::quotes::inline(words).ok().flatten()
            .is_some_and(|(quote, reply)| is_pointer(&reply) && from_student(&quote))
}

/// A fresh student pointer can refer to an answer still being sent. Use the same
/// 24-hour window as the conversation history, measured when this ticket was opened.
pub(super) fn pointer_source(
    db: &Connection,
    row: &Value,
    q: &Value,
) -> rusqlite::Result<Option<i64>> {
    let mut current = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] != "context" && p["kind"] != "image");
    let Some(p) = current.next() else {
        return Ok(None);
    };
    if current.next().is_some()
        || p["role"] != "student"
        || p["question_id"] != row["id"]
        || p["kind"] != "text"
        || !student_pointer(p, s(&row["student"]))
    {
        return Ok(None);
    }
    db.query_row(
        "SELECT id FROM questions WHERE group_name=?1 AND student=?2 AND id<?3
         AND julianday(created_at) BETWEEN julianday(?4,'-1 day') AND julianday(?4)
         AND status NOT IN ('IGNORED','SKIPPED') ORDER BY id DESC LIMIT 1",
        params![
            row["group_name"].as_str(),
            row["student"].as_str(),
            row["id"].as_i64(),
            row["created_at"].as_str()
        ],
        |r| r.get(0),
    )
    .optional()
}

static WORD_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:把|将|你想讲的|想问的|剩下的|其他的|哪些|哪个).{0,20}词.{0,8}",
        r"(?:发(?:给我|一下|来|过来)|打(?:出来|给我)|列(?:出来|给我)|贴(?:出来|给我)|写给我)|",
        r"(?:请|你可以|你|麻烦你|再|补)(?:补发|发|贴|列出|提供|补充).{0,16}(?:单词|生词|词汇)"
    ))
    .unwrap()
});
static EXAMPLE_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:请|你|能否|能不能|试着|可以).{0,10}(?:举|造|给|发|写).{0,8}(?:例子|例句|个例|个句子)|",
        r"(?:把|将).{0,12}(?:例句|例子).{0,5}(?:发给我|发来|贴出来)|",
        r"用\s*[A-Za-z-]+\s*(?:给我)?(?:造|写|举)(?:一?[个句]|个例)"
    ))
    .unwrap()
});
static WORD_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(?:想问的|要补的|剩下的)?(?:单词|词汇|词)(?:是|有)?\s*[:：]\s*)").unwrap()
});
static TARGET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"用\s*([A-Za-z-]+)").unwrap());
fn english_sentence(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.is_ascii()
        && lower.split_ascii_whitespace().count() >= 3
        && ![
            "thank ",
            "thanks",
            "thx",
            "got it",
            "have a nice",
            "have a good",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}
fn contains_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphabetic())
        .any(|t| t.eq_ignore_ascii_case(word))
}
static EXAMPLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:(?:我的|我写的)?(?:例句|例子|造句)(?:是)?|例如|example)\s*[:：,，]\s*(.+)$",
    )
    .unwrap()
});

fn word(term: &str) -> bool {
    let bytes = term.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..].iter().all(u8::is_ascii_lowercase)
        && !matches!(
            term.to_ascii_lowercase().as_str(),
            "yes"
                | "yep"
                | "yeah"
                | "nope"
                | "sure"
                | "fine"
                | "great"
                | "nice"
                | "cool"
                | "perfect"
                | "hello"
                | "bye"
                | "goodbye"
                | "cheers"
                | "understood"
                | "noted"
                | "lol"
                | "lmao"
                | "btw"
                | "brb"
                | "ttyl"
                | "asap"
                | "etc"
                | "omg"
                | "idk"
                | "tbh"
                | "tysm"
                | "pls"
                | "plz"
                | "sorry"
                | "gotcha"
        )
}

/// Only the latest conversation with the same recipient may invite a material-only reply.
/// The history builder limits answers to what had actually been delivered when the student wrote.
pub(super) fn supplied(db: &Connection, row: &Value, q: &Value) -> rusqlite::Result<Option<Value>> {
    let Some(id) = row["id"].as_i64() else {
        return Ok(None);
    };
    let own = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] == "student" && p["question_id"] == id);
    let mut materials = Vec::new();
    let mut terms = Vec::new();
    let mut examples = Vec::new();
    let mut unlabelled = Vec::new();
    let mut quoted_invitations = Vec::new();
    for p in own {
        if p["kind"] != "text" {
            return Ok(None);
        }
        if truthy(&p["quote"]) || truthy(&p["quoted"]) {
            let quote = &p["quoted"];
            if quote["source"] != "answer"
                || quote["exact"] != true
                || !quote["question_id"].is_i64()
                || !p["student_text"].is_string()
            {
                return Ok(None);
            }
            quoted_invitations.push(quote);
        }
        let text = p["student_text"]
            .as_str()
            .unwrap_or_else(|| s(&p["text"]))
            .trim();
        if bare_ack(text) {
            continue;
        }
        materials.push(json!({"id":p["id"],"text":text}));
        if let Some(c) = EXAMPLE.captures(text) {
            let example = c.get(1).unwrap().as_str();
            if !english_sentence(example) {
                return Ok(None);
            }
            examples.push(example);
        } else if english_sentence(text) && !text.contains([',', ';', '/', '\n']) {
            unlabelled.push(text);
        } else {
            let text = WORD_LABEL.find(text).map_or(text, |m| &text[m.end()..]);
            for term in text.split([',', '，', '、', '/', '\n', ';', '；']) {
                let term = term.trim();
                if !word(term) {
                    return Ok(None);
                }
                terms.push(term);
            }
        }
    }
    if terms.is_empty() && examples.is_empty() && unlabelled.is_empty() {
        return Ok(None);
    }
    let Some((previous,frozen)): Option<(i64,Option<String>)> = db.query_row(
        "SELECT id,answer_messages FROM questions WHERE group_name=? AND student=? AND id<? ORDER BY id DESC LIMIT 1",
        params![row["group_name"].as_str(),row["student"].as_str(),id], |r| Ok((r.get(0)?,r.get(1)?))
    ).optional()? else {return Ok(None)};
    let Some(prior) = items(&q["history"]).iter().find(|h| {
        h["id"] == previous
            && (truthy(&h["delivered"]) || h["status"] == "SENT" && !truthy(&h["partial"]))
    }) else {
        return Ok(None);
    };
    let prefix = format!("＠{} ", s(&row["student"]));
    let delivered = frozen
        .as_deref()
        .filter(|_| prior["status"] == "SENT" && !truthy(&prior["partial"]))
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .filter(|segments| !segments.is_empty())
        .map(|segments| {
            segments
                .iter()
                .map(|v| v.strip_prefix(&prefix).unwrap_or(v))
                .collect::<Vec<_>>()
                .join("\n")
        });
    // A partial turn's history contains only confirmed segments before this message.
    let answer = delivered
        .as_deref()
        .unwrap_or_else(|| crate::segments::split_summary(s(&prior["answer"])).0);
    let (mut asks_words, mut asks_examples) = (false, false);
    let mut requested_usage = Vec::new();
    let mut invitations = Vec::new();
    for sentence in answer.split_inclusive(['。', '！', '？', '\n']) {
        let mut matched = false;
        for clause in sentence.split(['，', ',', '；', ';']) {
            if ["不用", "不必", "不要", "不需要", "无需", "别把", "别发"]
                .iter()
                .any(|neg| clause.contains(neg))
            {
                continue;
            }
            if !terms.is_empty() && WORD_REQUEST.is_match(clause) {
                asks_words = true;
                matched = true;
            }
            if (!examples.is_empty() || !unlabelled.is_empty()) && EXAMPLE_REQUEST.is_match(clause)
            {
                asks_examples = true;
                matched = true;
                requested_usage.extend(
                    TARGET
                        .captures_iter(clause)
                        .filter_map(|c| c.get(1).map(|w| w.as_str())),
                );
            }
        }
        if matched {
            invitations.push(sentence.trim());
        }
    }
    // An exact quote may accompany the material. Accept only the latest same-recipient
    // delivered invitation itself, not a different paragraph or another student's answer.
    let delivered_key = text_key(answer);
    if quoted_invitations.iter().any(|quote| {
        let quoted = s(&quote["text"]);
        let key = text_key(quoted.strip_prefix(&prefix).unwrap_or(quoted));
        quote["question_id"] != previous
            || key.is_empty()
            || !delivered_key.contains(&key)
            || !invitations.iter().any(|invite| {
                let invite = text_key(invite.strip_prefix(&prefix).unwrap_or(invite));
                !invite.is_empty() && key.contains(&invite)
            })
    }) {
        return Ok(None);
    }
    if unlabelled
        .iter()
        .any(|e| !requested_usage.iter().any(|w| contains_word(e, w)))
    {
        return Ok(None);
    }
    examples.extend(unlabelled);
    let fresh_word = terms.iter().any(|w| !contains_word(answer, w));
    let fresh_example = examples.iter().any(|e| !answer.contains(e));
    if !(terms.is_empty() || asks_words)
        || !(examples.is_empty() || asks_examples)
        || !(fresh_word || fresh_example)
    {
        return Ok(None);
    }
    let sources = rows(
        db,
        "SELECT id,kind,text,quote FROM messages WHERE question_id=? AND group_name=? AND sender=? AND side='left' AND role='student' AND kind IN ('text','image') AND id<? ORDER BY id",
        params![
            previous,
            row["group_name"].as_str(),
            row["student"].as_str(),
            materials.first().and_then(|p| p["id"].as_i64())
        ],
    )?;
    let student_requests: Vec<_> = sources
        .iter()
        .filter(|p| p["kind"] == "text")
        .filter_map(|p| {
            let raw = s(&p["text"]).trim();
            let words = if let Some((_, own)) = crate::quotes::inline(raw).ok()? {
                own
            } else if crate::intake_text::quoted_text(raw).unwrap_or(true) || truthy(&p["quote"]) {
                return None;
            } else {
                raw.to_owned()
            };
            let words = passages::student_words(&words);
            (!words.is_empty()
                && !bare_ack(&words)
                && !crate::intake_text::teacher_reminder(&words))
            .then(|| json!({"id":p["id"],"text":words}))
        })
        .collect();
    let (passages, missing_terms) =
        passages::locate(&sources, items(&q["image_catalog"]), previous, &terms);
    let requires_passage = student_requests.iter().any(|m| {
        [
            "原文",
            "原句",
            "文中",
            "上图",
            "图中",
            "题干",
            "那段",
            "本文",
            "这段",
            "文里",
            "图片中",
        ]
        .iter()
        .any(|hint| s(&m["text"]).contains(hint))
    });
    Ok(Some(
        json!({"source_question_id":previous,"student_requests":student_requests,
        "invitation":invitations.join("\n"),"materials":materials,"source_passages":passages,"terms_without_source":missing_terms,"requires_passage":requires_passage}),
    ))
}

/// Both model stages see the same evidence. Historical exam pages are outside this
/// text-only continuation; their association with the original ticket is unchanged.
pub(crate) fn scope(q: &Value) -> Option<Value> {
    let bound = &q["intent"]["requested_material"];
    bound["source_question_id"].as_i64()?;
    let mut scoped = q.clone();
    scoped["history"] = json!([]);
    if let Some(catalog) = scoped["image_catalog"].as_array_mut() {
        catalog.retain(|p| {
            p["question_id"] == bound["source_question_id"]
                && items(&bound["source_passages"])
                    .iter()
                    .any(|r| r["kind"] == "image" && r["id"] == p["id"])
        });
    }
    scoped["cleaned_images"] = json!([]);
    scoped["grading"] = Value::Null;
    scoped["context_plan"] =
        json!({"scope":"specific","source_question_ids":[bound["source_question_id"]]});
    let ids: Vec<_> = items(&bound["materials"])
        .iter()
        .map(|m| &m["id"])
        .collect();
    scoped["parts"].as_array_mut()?.retain(|p| {
        p["role"] == "student" && p["question_id"] == q["id"] && ids.contains(&&p["id"])
    });
    Some(scoped)
}

pub(crate) fn guidance(q: &Value) -> Option<String> {
    let b = &q["intent"]["requested_material"];
    let source = b["source_question_id"].as_i64()?;
    let lines = |k: &str| {
        items(&b[k])
            .iter()
            .filter_map(|m| m["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut context = format!(
        "【同一学生应邀补充，原工单 #{source}】\n上轮学生原话：{}\n老师实际发出的邀请：{}\n本轮补充的材料：{}\n将上轮学生所求用于本轮材料。若问考试里的用法，给各词的具体搭配与考场例句，点明判断词义的上下文线索，自拟例句标为示例。若问文中用法，先引用该学生实际提供的原句，再用原段说明词义；其余情形按原问作答。不把拼写联想说成词源。",
        lines("student_requests"),
        s(&b["invitation"]),
        lines("materials")
    );
    for p in items(&b["source_passages"]) {
        let label = if p["kind"] == "image" {
            "原图识别"
        } else {
            "学生提供的正文"
        };
        context.push_str(&format!(
            "\n{label}，消息 {}{}：\n{}",
            p["id"],
            p["image_number"]
                .as_i64()
                .map_or(String::new(), |n| format!("（图 {n}）")),
            s(&p["text"])
        ));
    }
    let missing = items(&b["terms_without_source"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("、");
    if !missing.is_empty() {
        context.push_str(&format!("\n前单材料未核到 {missing} 的原句。涉及特定旧题时如实指出缺少哪处出处；独立用法照常讲，自拟示例不当作原题。"));
    }
    Some(context)
}
