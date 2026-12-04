//! Bind "这道题的 B、C" to a printed stem or to the student's latest delivered confirmation.
use crate::{
    config::truthy,
    intake_text::{question_numbers, quoted_text},
};
use fancy_regex::Regex as Fancy;
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::LazyLock};

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
static STEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^[ \t]*(\d{1,3})(?:\s*[.．、)]\s*|\s+)((?:which|what|how|when|where|who|why|according|the underlined)\b[^\n?？]*[?？])").unwrap()
});
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^[ \t]*(\d{1,3})(?:[.．、)]\s*|\s+)[A-Za-z]").unwrap());
static POINT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"这(?:一?道)?题|这一题|这两个选项").unwrap());
static BROAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"上次|上一题|还有|另外|所有|全部|整篇").unwrap());
static PAIR: LazyLock<Fancy> = LazyLock::new(|| {
    Fancy::new(r"(?i)(?<![a-z])([a-d])[\s、，,和与或跟/]*([a-d])(?![a-z])").unwrap()
});
static ONE: LazyLock<Fancy> = LazyLock::new(|| {
    Fancy::new(r"(?i)(?:[不没]?选|选项)\s*([a-d])(?![a-z])|(?<![a-z])([a-d])\s*选项").unwrap()
});
static GENERIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:老师[，, ]*)?(?:可以|麻烦|请)?这(?:一?道)?题(?:怎么(?:做|选|讲)|(?:能|可以)?(?:给我)?讲(?:一)?下|不会)[吗呀啊。！!？?\s]*\z").unwrap()
});
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:老师[，,\s]*)?(?:我(?:想)?问(?:的)?(?:是)?|是|就(?:是)?)?\s*第?\s*(\d{1,3})\s*(?:小?题)?[呀啊的，。.!！\s]*\z").unwrap()
});
static YES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:是的?|对的?|没错|就是这(?:一)?[道题]+)[呀啊，。.!！\s]*\z").unwrap()
});
static RETAKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A(?:这(?:一)?[道题张]+[。！!]?|重拍的)\z").unwrap());

#[cfg(feature = "native-ocr")]
pub(crate) fn generic_pointer(words: &str) -> bool {
    GENERIC.is_match(words)
}

fn numbers(p: &Value) -> BTreeSet<&str> {
    NUMBER
        .captures_iter(s(&p["text"]))
        .map(|m| m.get(1).unwrap().as_str())
        .collect()
}
fn single(p: &Value) -> Option<&str> {
    let mut captures = STEM.captures_iter(s(&p["text"]));
    let n = captures.next()?.get(1)?.as_str();
    (captures.next().is_none() && numbers(p).len() == 1).then_some(n)
}
fn options(words: &str) -> Result<Option<String>, String> {
    if !POINT.is_match(words)
        || !question_numbers(words)
            .map_err(|e| e.to_string())?
            .is_empty()
        || BROAD.is_match(words)
    {
        return Ok(None);
    }
    if let Some(c) = PAIR.captures(words).map_err(|e| e.to_string())?
        && !c[1].eq_ignore_ascii_case(&c[2])
    {
        return Ok(Some(format!(
            "{}、{}",
            c[1].to_uppercase(),
            c[2].to_uppercase()
        )));
    }
    if let Some(c) = ONE.captures(words).map_err(|e| e.to_string())? {
        return Ok(c
            .get(1)
            .or_else(|| c.get(2))
            .map(|v| v.as_str().to_uppercase()));
    }
    Ok(GENERIC.is_match(words).then(String::new))
}
fn subject(letters: &str) -> String {
    if letters.is_empty() {
        String::new()
    } else {
        format!("的 {letters} 选项")
    }
}
fn clarify(photos: &[&Value], letters: &str, candidate: &str) -> Value {
    let subject = subject(letters);
    let text = if candidate.is_empty() {
        format!("你想问的是第几题{subject}呀？把题号发我就行。")
    } else {
        format!("你想问的是近照上第{candidate}题{subject}吗？回我一个题号就行。")
    };
    json!({"reply":format!("{text}如果题号或选项没拍全，可以单独拍一下那一题，把题号、题干和选项一起拍进去。"),"state":{"photo_ids":photos.iter().map(|p|&p["id"]).collect::<Vec<_>>(),"options":letters,"candidate":candidate}})
}
fn task(photos: &[&Value], number: &str, letters: &str) -> Option<Value> {
    let stems: BTreeSet<_> = photos
        .iter()
        .flat_map(|p| STEM.captures_iter(s(&p["text"])))
        .filter(|m| &m[1] == number)
        .map(|m| m.get(2).unwrap().as_str())
        .collect();
    if stems.len() != 1 {
        return None;
    }
    let stem = stems.first()?;
    Some(
        json!({"task":{"type":"阅读理解","material":format!("第{number}题 {stem}"),"targets":number,"images":photos.iter().map(|p|&p["image_number"]).collect::<Vec<_>>(),"focus":format!("学生问第{number}题{}。对照本题原文讲解，不把圈画当作标准答案。",subject(letters))}}),
    )
}
pub fn decision(q: &Value) -> Result<Option<Value>, String> {
    if truthy(&q["context_plan"]["manual_kind"]) {
        return Ok(None);
    }
    let own = items(&q["parts"])
        .iter()
        .filter(|p| p["role"].is_null() || p["role"] == "student");
    let mut words = vec![];
    let mut ids = BTreeSet::new();
    for p in own {
        if p["kind"] == "text" {
            if truthy(&p["quoted"]) || quoted_text(s(&p["text"])).map_err(|e| e.to_string())? {
                return Ok(None);
            }
            words.push(
                p["student_text"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| s(&p["text"])),
            );
        } else if p["kind"] == "image"
            && let Some(id) = p["id"].as_i64()
        {
            ids.insert(id);
        }
    }
    let text = words.join(" ");
    let words = text.trim();
    let catalog = items(&q["image_catalog"]);
    let present = |p: &&Value| p["id"].as_i64().is_some_and(|id| ids.contains(&id));
    let fresh = catalog.iter().filter(present).collect::<Vec<_>>();
    if let Some(last) = items(&q["history"]).last().filter(|h| {
        h["kind"] == "确认题号"
            && (h["status"] == "SENT" && !truthy(&h["partial"]) || truthy(&h["delivered"]))
    }) {
        let decoded;
        let ctx = if let Some(text) = last["context_plan"].as_str() {
            decoded = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            &decoded
        } else {
            &last["context_plan"]
        };
        let state = &ctx["choice_location"];
        if state.get("options").is_none() {
            return Ok(None);
        }
        let named = NAMED.captures(words);
        let yes = YES.is_match(words);
        let number = if let Some(c) = &named {
            c.get(1).unwrap().as_str()
        } else if yes {
            s(&state["candidate"])
        } else if fresh.len() == 1 && (words.is_empty() || RETAKE.is_match(words)) {
            single(fresh[0]).unwrap_or("")
        } else {
            ""
        };
        let photos = catalog
            .iter()
            .filter(|p| present(p) || items(&state["photo_ids"]).contains(&p["id"]))
            .collect::<Vec<_>>();
        if !number.is_empty() && !photos.is_empty() {
            let relevant = photos
                .iter()
                .copied()
                .filter(|p| single(p).is_none_or(|n| n == number))
                .collect::<Vec<_>>();
            if let Some(result) = task(&relevant, number, s(&state["options"])) {
                return Ok(Some(result));
            }
            if fresh.is_empty() && named.is_some() {
                return Ok(None);
            }
        }
        if (!fresh.is_empty() && words.is_empty()) || yes {
            return Ok(Some(clarify(&photos, s(&state["options"]), "")));
        }
    }
    let Some(letters) = options(words)? else {
        return Ok(None);
    };
    if fresh.is_empty() {
        return Ok(None);
    }
    #[cfg(all(windows, feature = "native-ocr"))]
    if letters.is_empty()
        && fresh.iter().all(|photo| {
            photo["question_id"] == q["id"]
                && photo["image_path"]
                    .as_str()
                    .is_some_and(|path| std::path::Path::new(path).is_file())
        })
        && fresh
            .iter()
            .flat_map(|photo| {
                crate::service::question_review::printed(s(&photo["text"])).into_keys()
            })
            .collect::<BTreeSet<_>>()
            .len()
            >= 2
    {
        // The current originals can resolve a circle or ask for the number without a retake.
        return Ok(None);
    }
    let proposed = fresh
        .iter()
        .filter_map(|p| single(p))
        .collect::<BTreeSet<_>>();
    let all = fresh
        .iter()
        .flat_map(|p| numbers(p))
        .collect::<BTreeSet<_>>();
    if proposed.len() == 1 && proposed == all {
        return Ok(task(&fresh, proposed.first().unwrap(), &letters));
    }
    let candidate = if proposed.len() == 1 {
        proposed.first().copied().unwrap_or("")
    } else {
        ""
    };
    Ok(Some(clarify(&fresh, &letters, candidate)))
}

#[cfg(all(test, windows, feature = "native-ocr"))]
mod tests {
    use super::*;

    #[test]
    fn readable_multiple_questions_defer_only_generic_photo_requests() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let photo = json!({"id":1,"question_id":1,"kind":"image","image_number":1,
            "image_path":file.path(),"text":"29. Which point is relevant?\n30. What can we infer?"});
        let mut q = json!({"id":1,"parts":[photo,{"id":2,"kind":"text","text":"这道题怎么做？"}],"image_catalog":[photo]});
        assert!(decision(&q).unwrap().is_none());
        q["parts"][1]["text"] = "这道题为什么不选B？".into();
        let existing = decision(&q).unwrap().unwrap();
        assert_eq!(existing["state"]["options"], "B");
    }
}
