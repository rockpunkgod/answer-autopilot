//! One short outgoing bubble can be mistaken for a teacher replying to a
//! different recipient. This check can only veto reusing that observation.
//! It never assigns a ticket, confirms delivery or modifies a sender.
use super::{fingerprint::text_key, ledger, receipts::exact_addressed_ack};
use rusqlite::{Connection, Result};
use serde_json::{Value, json};

/// Restrict ambiguity checks to the same case as the single-line visual reread.
pub(super) fn split_name(text: &str, mark: char) -> Option<(&str, &str)> {
    let name = text
        .trim()
        .strip_prefix(['@', '＠'])?
        .strip_suffix("收到")?
        .trim_end();
    let (left, right) = name.split_once(mark)?;
    if left.chars().count() < 2
        || right.chars().count() < 2
        || name.chars().count() > 16
        || !left
            .chars()
            .chain(right.chars())
            .all(|c| ('一'..='鿿').contains(&c) && c != '一')
    {
        return None;
    }
    Some((left, right))
}

fn counterpart(text: &str) -> Option<String> {
    let (left, right) = split_name(text, '一')?;
    Some(format!("{left}—{right}"))
}

// A dash crop is a candidate for this particular submitted ACK only. It
// cannot affect ordinary teacher messages, the cursor, or an answer segment.
pub(super) fn boundary<'a>(intent: &'a Value, student: &str) -> std::borrow::Cow<'a, Value> {
    let original = &intent["before"];
    if intent["kind"] == "ack"
        && intent["phase"] == "submitting"
        && original["version"] == 4
        && intent["reader_after_id"].as_i64().is_some_and(|id| id >= 0)
        && intent["at"].as_f64().is_some_and(|t| t > 0.)
        && let Some(body) = intent["text"].as_str()
        && split_name(body, '—').is_some()
        && exact_addressed_ack(body, student, body)
    {
        let mut boundary = original.clone();
        boundary["_submitted_dash_ack"] = true.into();
        return std::borrow::Cow::Owned(boundary);
    }
    std::borrow::Cow::Borrowed(original)
}

// A photo further back may be reclassified after scrolling. Two distinct,
// complete, unchanged text rows immediately before the ACK are sufficient.
pub(super) fn text_pair(rows: &[Value]) -> bool {
    rows.len() == 2
        && rows[0]["fingerprint"] != rows[1]["fingerprint"]
        && rows.iter().all(|r| {
            r["kind"] == "text"
                && r["cut"] != true
                && r["fingerprint"]
                    .as_str()
                    .is_some_and(|f| f.chars().count() >= 8)
        })
}

pub(super) fn visual_ack(body: &str, visible: &[Value], end: usize) -> bool {
    let [row] = &visible[end..] else { return false };
    if row["side"] != "right"
        || row["kind"] != "text"
        || row["extra"]["_ack_dash"] != true
        || row["extra"]["quote"].is_object()
        || row["cut"] == true
    {
        return false;
    }
    let Some(observed) = row["text"].as_str() else {
        return false;
    };
    let Some(recipient) = counterpart(observed) else {
        return false;
    };
    let source = text_key(observed);
    let target = text_key(body);
    row["fingerprint"] == source
        && exact_addressed_ack(body, &recipient, body)
        && body.trim().ends_with("收到")
        && visible[..end].iter().all(|r| {
            r["side"] != "right" || (r["fingerprint"] != source && r["fingerprint"] != target)
        })
}

// Store a small suffix of the pre-send boundary only on the corresponding
// confirmed ACK. No new source text, name or image goes into the ledger.
pub(super) fn anchor(intent: &Value, student: &str) -> Option<Value> {
    let after = intent["reader_after_id"].as_i64()?;
    let mut boundary = tail_boundary(intent, student)?;
    boundary["after"] = after.into();
    Some(boundary)
}

// A legacy intent without a reader watermark can veto a lookalike match.
// It can never prove delivery, or create a confirmed ledger anchor.
fn tail_boundary(intent: &Value, student: &str) -> Option<Value> {
    let text = intent["text"].as_str()?;
    if intent["kind"] != "ack"
        || intent["phase"] != "submitting"
        || intent["before"]["version"] != 4
        || !student.contains('—')
        || split_name(text, '—').is_none()
        || !exact_addressed_ack(text, student, text)
    {
        return None;
    }
    let tail = intent["before"]["tail"].as_array()?;
    let take = if text_pair(&tail[tail.len().saturating_sub(2)..]) {
        2
    } else {
        3
    };
    let suffix: Vec<_> = tail
        .iter()
        .rev()
        .take(take)
        .map(|r| json!([r["side"], r["kind"], r["fingerprint"]]))
        .collect();
    Some(json!({"suffix":suffix}))
}

fn owner(db: &Connection, group: &str, recipient: &str, depth: usize) -> Result<Option<Value>> {
    Ok(ledger::recent(db, group, depth as i64)?
        .into_iter()
        .rev()
        .find(|row| {
            row["kind"] == "ack"
                && row["ack_anchor"].is_object()
                && row["text"].as_str().is_some_and(|body| {
                    exact_addressed_ack(body, recipient, body) && body.trim().ends_with("收到")
                })
        }))
}

// Keep closed submissions intact for retries. Release their claim on a
// later receipt only after both a completed read and the earliest possible
// recipient's new ticket have cleared the submission AND the skip window.
pub(super) enum Candidates {
    Bare,
    Lookalike,
    Submitted,
}

pub(super) fn pending_in_group(scope: Candidates) -> String {
    let recipient = match scope {
        // Match reader_roles::waiting: an ACK already in flight cannot
        // receive another teacher reply.
        Candidates::Bare => {
            "NOT EXISTS(SELECT 1 FROM kv p WHERE p.key='delivery_pending:'||a.id
                   AND json_extract(p.value,'$.kind')='ack')"
        }
        Candidates::Lookalike => "a.student=replace(q.student,'—','一')",
        // Different blank avatars can submit identical visible receipts.
        Candidates::Submitted => {
            "EXISTS(SELECT 1 FROM kv p WHERE p.key='delivery_pending:'||a.id
                   AND json_extract(p.value,'$.kind')='ack'
                   AND json_extract(p.value,'$.text')=json_extract(k.value,'$.text'))"
        }
    };
    format!(
        "FROM questions q JOIN kv k ON k.key='delivery_pending:'||q.id
         WHERE q.group_name=?1 AND q.ack_state='DUE' AND CASE
           WHEN q.status NOT IN ('SKIPPED','HUMAN','IGNORED','SENT') THEN 1
           WHEN json_type(k.value,'$.at') IN ('integer','real')
             AND json_extract(k.value,'$.at')>0 AND q.updated_at>0 THEN
             COALESCE(min((SELECT unixepoch(last_ok_at) FROM groups WHERE name=?1),
                          (SELECT min(coalesce(unixepoch(a.created_at),0)) FROM questions a
                           WHERE a.group_name=?1 AND {recipient}
                           AND a.status IN ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT',
                                            'CLASSIFIED','ANSWERING','ANSWERED')
                           AND a.ack_state IN ('PENDING','DUE'))),0)
               <= max(q.updated_at,json_extract(k.value,'$.at'))+{}
           ELSE 1 END",
        super::journal::UNKNOWN_TIMEOUT
    )
}

fn pending_lookalikes(db: &Connection, group: &str, recipient: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT k.value {} AND q.student=?2
         AND json_extract(k.value,'$.kind')='ack' AND json_extract(k.value,'$.phase')='submitting'
         AND json_extract(k.value,'$.at')>0 AND json_extract(k.value,'$.text') IN (?3,?4)",
        pending_in_group(Candidates::Lookalike)
    ))?;
    let mut results = vec![];
    for value in stmt.query_map(
        rusqlite::params![
            group,
            recipient,
            format!("＠{recipient} 收到"),
            format!("@{recipient} 收到")
        ],
        |row| row.get::<_, String>(0),
    )? {
        results.push(ledger::decode(&value?)?);
    }
    Ok(results)
}

pub(super) fn reserved(db: &Connection, group: &str, text: &str) -> Result<bool> {
    let Some(recipient) = counterpart(text) else {
        return Ok(false);
    };
    for intent in pending_lookalikes(db, group, &recipient)? {
        let body = intent["text"].as_str().unwrap_or_default();
        if !super::delivery::recorded_ack(db, group, &recipient, body, &intent)? {
            return Ok(true);
        }
    }
    // Intake can lag behind other sends. Check the unconsumed anchor,
    // not just the most recent outgoing paragraph.
    let Some(entry) = owner(db, group, &recipient, ledger::CAP)? else {
        return Ok(false);
    };
    let Some(after) = entry["ack_anchor"]["after"].as_i64() else {
        return Ok(false);
    };
    // Incoming students can be recorded before the outgoing ACK is read.
    // Only a distinct, exact observation of the confirmed recipient releases
    // a subsequent manual reply. Never substitute names in the messages.
    db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM messages WHERE group_name=? AND id>?
         AND side='right' AND kind='text' AND quote IS NULL AND fingerprint=? AND role='self')",
        rusqlite::params![
            group,
            after,
            text_key(entry["text"].as_str().unwrap_or_default())
        ],
        |r| r.get(0),
    )
}

pub(super) fn claimed_tail(
    db: &Connection,
    group: &str,
    body: &str,
    before: &Value,
) -> Result<bool> {
    let Some(recipient) = counterpart(body) else {
        return Ok(false);
    };
    for intent in pending_lookalikes(db, group, &recipient)? {
        if let Some(boundary) = tail_boundary(&intent, &recipient)
            && same_tail(&boundary, body, before)
        {
            return Ok(true);
        }
    }
    Ok(owner(db, group, &recipient, 1)?
        .is_some_and(|entry| same_tail(&entry["ack_anchor"], body, before)))
}

fn same_tail(boundary: &Value, body: &str, before: &Value) -> bool {
    let (Some(suffix), Some(rows)) = (boundary["suffix"].as_array(), before["tail"].as_array())
    else {
        return false;
    };
    let Some((last, prior)) = rows.split_last() else {
        return false;
    };
    // A clipped prefix cannot prove a second independent ACK. A visible
    // intervening bubble does break this suffix and permits a manual reply.
    before["version"] == 4
        && last["fingerprint"] == text_key(body)
        && !suffix.is_empty()
        && suffix.iter().zip(prior.iter().rev()).all(|(s, r)| {
            s[0] == r["side"]
                && s[1] == r["kind"]
                && s[2].as_str().is_some_and(|f| !f.is_empty())
                && s[2] == r["fingerprint"]
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::{
        delivery,
        receipts::{self, ChatPage, Pages},
    };

    struct Page(Vec<Value>);
    impl Pages for Page {
        fn page(&mut self, n: usize) -> delivery::Result<Option<ChatPage>> {
            Ok((n == 0).then(|| ChatPage {
                rows: self.0.clone(),
                chat: Default::default(),
            }))
        }
        fn content_shift(&mut self, _: usize, _: usize) -> delivery::Result<Option<i32>> {
            Ok(None)
        }
    }

    #[test]
    fn fs_delivery_055_dash_proof_requires_this_submission_and_one_new_bubble() {
        const STUDENT: &str = "甲乙丙丁—小同学";
        let body = format!("＠{STUDENT} 收到");
        let observed = "@甲乙丙丁一小同学收到";
        let prefix = vec![
            json!({"side":"left","kind":"image","sender":"甲","fingerprint":"first"}),
            json!({"side":"left","kind":"text","fingerprint":"whichsentence"}),
            json!({"side":"left","kind":"text","fingerprint":"whynotthisoption"}),
        ];
        let bubble = json!({"side":"right","kind":"text","text":observed,
            "extra":{"_ack_dash":true},"fingerprint":text_key(observed)});
        for mode in [
            "exact",
            "changed photo",
            "prior",
            "two",
            "intervening",
            "no crop",
            "wrong glyph",
            "weak",
            "both weak",
            "prepared",
            "different",
            "answer",
            "cut",
            "quote",
            "wrong recipient",
            "no watermark",
            "duplicate boundary",
        ] {
            let mut rows = prefix.clone();
            let mut intent = json!({"kind":"ack","phase":"submitting","text":body,"reader_after_id":5,"at":99.5,
                "before":{"version":4,"tail":prefix}});
            let mut ack = bubble.clone();
            match mode {
                "changed photo" => rows[0]["kind"] = "text".into(),
                "prior" => rows.insert(0, bubble.clone()),
                "two" => rows.push(bubble.clone()),
                "intervening" => {
                    rows.push(json!({"side":"right","kind":"image","fingerprint":"photo"}))
                }
                "both weak" => {
                    rows.remove(0);
                    rows[0]["fingerprint"] = "好".into();
                    rows[1]["fingerprint"] = "嗯".into();
                    intent["before"]["tail"] = json!(rows);
                }
                "weak" => {
                    rows[0]["kind"] = "text".into();
                    rows[1]["fingerprint"] = "x".into();
                    intent["before"]["tail"][1]["fingerprint"] = "x".into();
                }
                "no crop" => ack["extra"] = Value::Null,
                "wrong glyph" => {
                    ack["text"] = "＠甲乙丙丁一新同学收到".into();
                    ack["fingerprint"] = text_key(ack["text"].as_str().unwrap()).into();
                }
                "answer" => intent["kind"] = "answer".into(),
                "prepared" => intent["phase"] = "prepared".into(),
                "different" => intent["text"] = "＠其他同学 收到".into(),
                "no watermark" => intent["reader_after_id"] = Value::Null,
                "cut" => ack["cut"] = true.into(),
                "quote" => ack["extra"]["quote"] = json!({"text":"quoted"}),
                "duplicate boundary" => rows.extend(prefix.clone()),
                _ => {}
            }
            rows.push(ack);
            let student = if mode == "wrong recipient" {
                "甲乙丙丁一小同学"
            } else {
                STUDENT
            };
            let before = boundary(&intent, student);
            let mut source = Page(rows);
            assert_ne!(
                receipts::recover(&mut source, &body, &intent["before"]).unwrap(),
                Some(true),
                "{mode}"
            );
            assert_eq!(
                receipts::recover(&mut source, &body, &before).unwrap() == Some(true),
                matches!(mode, "exact" | "changed photo"),
                "{mode}"
            );
            assert_eq!(
                source.0.last().unwrap()["text"],
                if mode == "wrong glyph" {
                    "＠甲乙丙丁一新同学收到"
                } else {
                    observed
                }
            );
        }
    }
}
