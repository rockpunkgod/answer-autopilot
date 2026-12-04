//! Corroborate quoted option wording when the delivered reply has no stored photo binding.
use super::{items, s, stamp};
use crate::{
    cursor::fingerprint::text_key,
    planning::quoted::printed,
    store::{Store, rows},
};
use regex::Regex;
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::LazyLock,
};

static STEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*([1-9][0-9]{0,2})[.．、)][ \t]*[A-Za-z]").unwrap());
static OPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^A-Za-z])([A-D])[ .:、]+([A-Z][A-Za-z'’ -]*(?:\n[A-Za-z'’ -]+)?)").unwrap()
});
static EXAMPLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)例如|比如|举例|举个例子|假设|for example|for instance|suppose").unwrap()
});

fn recipient(raw: &str, student: &str) -> bool {
    !student.is_empty()
        && raw
            .trim_start()
            .strip_prefix(['@', '＠'])
            .and_then(|s| s.strip_prefix(student))
            .is_some_and(|s| s.starts_with(char::is_whitespace))
}

fn choice_anchors(answer: &str) -> BTreeMap<u8, String> {
    OPTION
        .captures_iter(answer)
        .filter_map(|c| {
            let before = &answer[..c.get(0)?.start()];
            let clause = before
                .rsplit(['。', '！', '？', '!', '?', '\n'])
                .next()
                .unwrap_or_default();
            if EXAMPLE.is_match(clause) {
                return None;
            }
            let phrase = c[2].trim();
            let key = text_key(phrase);
            (phrase.split_whitespace().count() >= 3 && key.len() >= 14)
                .then_some((c[1].as_bytes()[0], phrase.to_owned()))
        })
        .collect()
}

fn corroborated_options(text: &str, n: u32, choices: &BTreeMap<u8, String>) -> Option<Vec<String>> {
    let mut rows = STEM.captures_iter(text).peekable();
    while let Some(stem) = rows.next() {
        if stem[1].parse::<u32>().ok() != Some(n) {
            continue;
        }
        let start = stem.get(0).unwrap().start();
        let end = rows
            .peek()
            .map_or(text.len(), |next| next.get(0).unwrap().start());
        let question = text_key(&text[start..end]);
        let mut used = BTreeSet::new();
        let matches: Vec<_> = choices
            .iter()
            .filter(|(_, choice)| {
                let key = text_key(choice);
                question.contains(&key) && used.insert(key)
            })
            .map(|(letter, choice)| format!("{} {choice}", char::from(*letter)))
            .collect();
        if matches.len() >= 2 {
            return Some(matches);
        }
    }
    None
}

pub(super) fn verify_print(
    store: &Store,
    row: &Value,
    old: &Value,
    parts: &mut [Value],
) -> Result<(), Box<dyn std::error::Error>> {
    let student = s(&row["student"]);
    let group = s(&row["group_name"]);
    if old["status"] != "SENT"
        || old["student"] != row["student"]
        || old["group_name"] != row["group_name"]
    {
        return Ok(());
    }
    let Some(qid) = old["id"].as_i64() else {
        return Ok(());
    };
    let delivered = old["sent_segments"].as_u64().unwrap_or(0) as usize;
    let confirmed = store
        .get(&format!("delivery_confirmed:{qid}"))?
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let frozen: Value = serde_json::from_str(s(&old["answer_messages"])).unwrap_or(Value::Null);
    let sent = items(&frozen);
    if delivered == 0
        || confirmed < delivered
        || !sent.first().is_some_and(|p| recipient(s(p), student))
    {
        return Ok(());
    }
    let mut candidates = None;
    for part in parts.iter_mut().filter(|p| p["role"] == "student") {
        let quote = &part["quoted"];
        if quote["question_id"] != qid
            || quote["source"] != "answer"
            || quote["exact"] != true
            || !stamp(&old["sent_at"])
                .zip(stamp(&part["seen_at"]))
                .is_some_and(|(at, ask)| at <= ask)
        {
            continue;
        }
        let body = s(&quote["text"]);
        let key = text_key(body);
        if !sent.iter().take(delivered).any(|p| text_key(s(p)) == key) {
            continue;
        }
        let nums = printed(body)?;
        let Some(&n) = nums.iter().next().filter(|_| nums.len() == 1) else {
            continue;
        };
        let choices = choice_anchors(body);
        if choices.len() < 2 {
            continue;
        }
        if candidates.is_none() {
            candidates = Some(rows(store.connection(),
                "SELECT id,kind,text,image_path FROM messages WHERE group_name=? AND side='left' AND kind='image' AND COALESCE(image_path,'')<>''
                 AND ((role='unattributed' AND question_id IS NULL AND COALESCE(sender,'')='') OR (role='student' AND sender=?))
                 AND julianday(seen_at) BETWEEN julianday(?)-1 AND julianday(?) ORDER BY id",
                params![group, student, s(&old["created_at"]), s(&old["created_at"])],
            )?);
        }
        let mut pages = BTreeMap::new();
        for page in candidates.as_deref().unwrap_or_default() {
            let file = s(&page["image_path"]);
            if let Some(options) = corroborated_options(s(&page["text"]), n, &choices)
                && Path::new(file).is_file()
            {
                pages.entry(file).or_insert(options);
            }
        }
        if pages.len() != 1 {
            continue;
        }
        // Material from an unattributed photo is corroboration of the printed wording only.
        // Export the overlapping phrases from the recipient's own archived answer.
        part["quoted"]["verified_options"] = json!(pages.into_values().next().unwrap());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_require_their_own_printed_question_and_two_exact_spans() {
        let choices = choice_anchors(
            "第33题，A The training process只覆盖第一句，B The underlying reasons并未讲到，C The working mechanism正确。",
        );
        assert_eq!(choices.len(), 3);
        let text = "33. What is the passage about?\nA. The training process.\nB. The underlying reasons.\n34. Other question";
        assert_eq!(
            corroborated_options(text, 33, &choices),
            Some(vec![
                "A The training process".into(),
                "B The underlying reasons".into()
            ])
        );
        assert_eq!(corroborated_options(text, 34, &choices), None);
        assert_eq!(
            corroborated_options(
                "32. Wrong question\nA. The training process\n33. Actual question\nB. The underlying reasons",
                33,
                &choices
            ),
            None
        );
        assert_eq!(
            corroborated_options(
                "33. Actual question\nA. The training routine\nB. The underlying reasons",
                33,
                &choices
            ),
            None
        );
        assert!(recipient("＠ξ 同学", "ξ"));
        assert!(!recipient("＠ξξ 同学", "ξ"));
    }

    #[test]
    fn quoted_options_require_recipient_receipt_and_one_independently_matched_page() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(&temp.path().join("fixture.db")).unwrap();
        let file = |name| {
            let p = temp.path().join(name);
            std::fs::write(&p, b"fixture with OCR in the database").unwrap();
            p.to_str().unwrap().to_owned()
        };
        let add =
            |role: &str, sender: &str, path: String, text: &str| {
                store.connection().execute(
                "INSERT INTO messages(group_name,side,sender,kind,role,text,image_path,seen_at)
                 VALUES('Example group','left',?,'image',?,?,?,'2026-01-15T09:00:00+09:00')",
                params![sender, role, text, path],
            ).unwrap();
            };
        let printed = "33. What is the passage about?\nA. The training process.\nB. The underlying reasons.\nprivate marginal note";
        let other_paper = "33. Which result fits the passage?\nA. An unexpected discovery.\nB. The underlying reasons.";
        let body =
            "＠Learner 第33题，A The training process过窄，B The underlying reasons改变了焦点。";
        let row = json!({"id":2,"student":"Learner","group_name":"Example group"});
        let old = json!({"id":1,"student":"Learner","group_name":"Example group","status":"SENT",
            "created_at":"2026-01-15T10:00:00+09:00","sent_at":"2026-01-15T10:01:00+09:00",
            "sent_segments":1,"answer_messages":json!([body]).to_string()});
        let check = |old: &Value, exact: bool, words: &str| {
            let mut parts = [
                json!({"id":6,"role":"student","seen_at":"2026-01-15T10:02:00+09:00",
                "quoted":{"source":"answer","question_id":1,"text":words,"exact":exact}}),
            ];
            verify_print(&store, &row, old, &mut parts).unwrap();
            parts[0]["quoted"].clone()
        };
        store.put("delivery_confirmed:1", &json!(1)).unwrap();
        add(
            "student",
            "Other learner",
            file("other-learner.png"),
            printed,
        );
        add("unattributed", "", file("same-number.png"), other_paper);
        assert!(check(&old, true, body)["verified_options"].is_null());
        add("unattributed", "", file("matching.png"), printed);
        let quote = check(&old, true, body);
        assert_eq!(
            quote["verified_options"],
            json!(["A The training process", "B The underlying reasons"])
        );
        assert!(
            quote["photo_ids"].is_null() && !quote.to_string().contains("private marginal note")
        );
        assert!(check(&old, false, body)["verified_options"].is_null());
        let mut wrong_recipient = old.clone();
        wrong_recipient["student"] = "Other learner".into();
        assert!(check(&wrong_recipient, true, body)["verified_options"].is_null());
        store.put("delivery_confirmed:1", &json!(0)).unwrap();
        assert!(check(&old, true, body)["verified_options"].is_null());
        store.put("delivery_confirmed:1", &json!(1)).unwrap();
        let example = "＠Learner 第33题，举个例子，假设 A The training process是我们第一项例文，B The underlying reasons仍是示例。";
        let mut archived_example = old.clone();
        archived_example["answer_messages"] = json!([example]).to_string().into();
        assert!(check(&archived_example, true, example)["verified_options"].is_null());
        add("unattributed", "", file("second-matching.png"), printed);
        assert!(check(&old, true, body)["verified_options"].is_null());
    }
}
