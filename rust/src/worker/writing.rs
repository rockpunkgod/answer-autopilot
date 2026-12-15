#[cfg(all(windows, feature = "native-ocr"))]
pub(crate) mod images;

use super::reading::WRITING;
use super::{items, s, truthy};
use regex::Regex;
use serde_json::Value;
use std::{collections::HashSet, sync::LazyLock};

pub(crate) static OBJECTIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"语法填空|完形|七选五|阅读理解|选择题|第\s*\d+\s*(?:题|空)").unwrap()
});
static LIMITED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\d+|[一二两三四五六七八九十])篇|(?:只|仅)(?:看|讲|改|批|要)").unwrap()
});
static PAST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"上次|上周|昨天|之前|下次|已经|改过|讲过").unwrap());
static CORRECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:作文|习作|应用文|续写).{0,10}(?:需要|请|帮|麻烦).{0,6}(?:改|批|看|讲)|(?:请|帮|麻烦|老师).{0,12}(?:批改|改下|改改|看下|讲讲).{0,10}(?:作文|习作|应用文|续写)").unwrap()
});
static STUDY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"素材|语料|好词|好句|词块|句型").unwrap());
static DRAFT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"批改|打分|评分|评讲|润色|改写这|帮.{0,8}(?:改|写一篇)|我(?:自己)?写的|我的(?:文章|作文|续写|习作)|[这那]篇(?:文章|作文|续写|习作).{0,10}(?:看|改|写)|[这那](?:篇|封|段).{0,12}(?:看看|看下|看一下|对不对|怎么样|有没有)|帮.{0,5}(?:看看|看下|看一下).{0,10}(?:这篇|这封|这段|作文|习作)|给.{0,6}(?:范文|分数)").unwrap()
});
static DRAFT_REVIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"批改|评改|打分|评分|润色|点评|改一改|改一下|改下|改改|帮.{0,8}(?:修改|改正|挑错)|(?:帮|请).{0,6}(?:看下|看一下|看看).{0,8}(?:我写的|我的(?:作文|习作|续写))").unwrap()
});
static NEGATED_REVIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:不(?:用|必|需要|要|想|是要|是让)|无需)(?:再|继续|老师|请|麻烦|你|帮我|给我|我)*\s*$",
    )
    .unwrap()
});
static HOW: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"怎么|怎样|如何|哪些|哪[些句个]|最重要").unwrap());
static LEARN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"积累|挑选|筛选|摘抄|整理|记忆|背|怎么选|怎么记|最重要的部分").unwrap()
});

fn student(p: &Value) -> &str {
    s(p.get("student_text").unwrap_or(&p["text"]))
}
pub fn request_parts(q: &Value) -> Vec<&Value> {
    let parts = items(&q["parts"]);
    let mut fresh: Vec<_> = parts
        .iter()
        .filter(|p| p["kind"] == "text" && p["role"] != "context")
        .collect();
    let own = fresh
        .iter()
        .map(|p| student(p))
        .collect::<Vec<_>>()
        .join("\n");
    if LIMITED.is_match(&own)
        || !parts.iter().any(|p| p["kind"] == "image")
        || OBJECTIVE.is_match(&own) && !WRITING.is_match(&own)
    {
        return fresh;
    }
    fresh.extend(parts.iter().filter(|p| {
        p["kind"] == "text"
            && p["role"] == "context"
            && !PAST.is_match(s(&p["text"]))
            && CORRECT.is_match(s(&p["text"]))
    }));
    fresh
}
pub fn words(q: &Value) -> String {
    request_parts(q)
        .iter()
        .map(|p| student(p))
        .collect::<Vec<_>>()
        .join("\n")
}
pub(crate) fn draft_review_requested(words: &str) -> bool {
    DRAFT_REVIEW
        .find_iter(words)
        .any(|m| !NEGATED_REVIEW.is_match(&words[..m.start()]))
}

#[cfg(test)]
mod review_request_tests {
    use super::draft_review_requested;

    #[test]
    fn fs_ticket_014_negated_draft_review_does_not_require_a_draft() {
        for words in [
            "老师不用批改，只想知道情节怎么安排。",
            "不需要帮我评改，我想问波折的设计原则。",
            "不是要批改这篇续写，只是想问构思。",
        ] {
            assert!(!draft_review_requested(words), "{words}");
        }
        for words in [
            "请帮我批改这篇续写。",
            "不用打分，但请帮我批改一下。",
            "这次想请你点评，另外讲讲如何衔接。",
        ] {
            assert!(draft_review_requested(words), "{words}");
        }
    }
}
pub fn current_photos(q: &Value) -> Vec<&Value> {
    let ids = items(&q["parts"])
        .iter()
        .filter(|p| p["kind"] == "image")
        .filter_map(|p| p["id"].as_i64())
        .collect::<HashSet<_>>();
    items(&q["image_catalog"])
        .iter()
        .filter(|p| p["id"].as_i64().is_some_and(|id| ids.contains(&id)))
        .collect()
}
pub fn writing_intent(q: &Value) -> bool {
    let reading = if truthy(&q["reading"]) {
        &q["reading"]
    } else {
        &q["intent"]["reading"]
    };
    let fresh = items(&q["parts"])
        .iter()
        .filter(|p| p["kind"] == "text" && p["role"] != "context")
        .map(student)
        .collect::<Vec<_>>()
        .join("\n");
    // The local reading of the student's request is about their own words,
    // not every exercise printed on a photographed worksheet. A writing
    // heading on the same page must not turn an explicit non-writing request
    // into a request for a missing draft.
    if reading["writing"] == false
        && !truthy(&reading["draft_language_review"])
        && !(WRITING.is_match(&fresh) && draft_review_requested(&fresh))
    {
        return false;
    }
    let own = words(q);
    if OBJECTIVE.is_match(&own) && !WRITING.is_match(&own) {
        return false;
    }
    truthy(&q["reading"]["draft_language_review"])
        || WRITING.is_match(&own)
        || current_photos(q)
            .into_iter()
            .any(super::marking::writing_page)
}

#[cfg(test)]
mod intent_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fs_ticket_026_objective_request_does_not_turn_printed_writing_prompt_into_missing_draft() {
        let mut q = json!({
            "parts": [{"kind":"image","id":1},{"kind":"text","text":"讲一下 12、13"}],
            "image_catalog": [{"id":1,"text":"语法填空\n应用文写作"}],
            "reading":{"writing":false}
        });
        assert!(!writing_intent(&q));
        q["reading"] = Value::Null;
        q["intent"]["reading"]["writing"] = false.into();
        assert!(!writing_intent(&q));
        q["intent"]["reading"]["writing"] = true.into();
        assert!(writing_intent(&q));
        // Photo-only request has no explicit local negative intent.
        q["intent"] = Value::Null;
        assert!(writing_intent(&q));
        // A local model's mistaken negative cannot erase a current explicit
        // request to review writing.
        q["reading"]["writing"] = false.into();
        q["parts"][1]["text"] = "请批改我的作文".into();
        assert!(writing_intent(&q));
        q["parts"][1]["text"] = "不用批改作文，讲一下 12、13".into();
        assert!(!writing_intent(&q));
    }
}
pub fn material_study_request(q: &Value) -> bool {
    let reading = if truthy(&q["reading"]) {
        &q["reading"]
    } else {
        &q["intent"]["reading"]
    };
    if let Some(prior) = reading.get("material_study_only") {
        return prior == true;
    }
    let text = words(q);
    STUDY.is_match(&text)
        && !OBJECTIVE.is_match(&text)
        && !DRAFT.is_match(&text)
        && HOW.is_match(&text)
        && LEARN.is_match(&text)
}
