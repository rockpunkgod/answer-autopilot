//! Teacher response formatting, model dispatch and request construction.
use crate::{completion, config::Settings, service::log::Log, settings_view::key, usage::Usage};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
    time::Duration,
};

pub mod blind;
pub mod marks;
pub mod conclusions;
pub mod turns;
mod spelling;
pub mod marking;
mod cloze_context;
pub mod blanks;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod paper;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod conversation;
#[cfg(all(windows, feature = "native-ocr"))]
mod local_photo_evidence;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod model;
#[cfg(all(windows, feature = "native-ocr"))]
mod worksheets;
static SCOPE: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("../resources/course_scope.json")).unwrap());
pub mod verdict;

/// Names the sender in a model prompt. A bare `学生：昵称` line read as the student saying the
/// nickname when only photos followed, so the label states that it is only an identifier.
pub fn student_identity(nickname: &str) -> String {
    format!("【学生群昵称，只用于区分是谁，不是学生说的话，回复里不要引用或解读】{nickname}")
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
pub(crate) fn front(text: &str, count: usize) -> &str {
    text.char_indices()
        .nth(count)
        .map_or(text, |(i, _)| &text[..i])
}
pub(crate) fn tail(text: &str, count: usize) -> &str {
    if count == 0 {
        ""
    } else {
        text.char_indices()
            .rev()
            .nth(count - 1)
            .map_or(text, |(i, _)| &text[i..])
    }
}
fn system_user(system: &str, user: Value) -> Vec<Value> {
    vec![
        json!({"role":"system","content":system}),
        json!({"role":"user","content":user}),
    ]
}
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub model: &'a str,
    pub json: bool,
    pub timeout: u64,
    pub attempts: u32,
    pub max_tokens: Option<u64>,
    pub purpose: &'a str,
    pub effort: Option<&'a str>,
}
pub trait Transport {
    fn complete(&mut self, request: Request<'_>, messages: &[Value]) -> Result<String, String>;
    /// Called after a whole writing unit has been checked, including genre retries.
    fn writing_checked(&mut self, _accepted: bool) {}
}
/// Thinking depth of an answer: the setting lowers it for the first draft of a
/// question with one definite answer. Essays and every rewrite keep the default.
pub fn draft_effort<'a>(values: &'a serde_json::Map<String, Value>, drafting: bool, kind: &str) -> Option<&'a str> {
    let set = values.get("answer_draft_effort").and_then(Value::as_str);
    set.filter(|effort| drafting && conclusions::wanted(kind) && *effort == "low")
}
pub struct Hosted<'a> {
    pub settings: &'a Settings,
    pub usage: Usage,
    pub log: &'a Log,
}
impl Transport for Hosted<'_> {
    fn complete(&mut self, r: Request<'_>, messages: &[Value]) -> Result<String, String> {
        let s = self.settings;
        let opts = completion::Options {
            base: s.values["deepseek_base_url"].as_str().unwrap_or_default(),
            model: r.model,
            json_mode: r.json,
            max_tokens: r.max_tokens,
            proxy_port: s.values["model_proxy_port"]
                .as_u64()
                .and_then(|n| u16::try_from(n).ok()),
            timeout: Duration::from_secs(r.timeout),
            attempts: r.attempts,
            purpose: r.purpose,
            effort: r.effort,
            temperature: None,
        };
        let token = key(&s.home, "deepseek.key", "DEEPSEEK_API_KEY");
        completion::chat(
            &opts,
            messages,
            &token,
            &self.usage,
            |model, attempt, why| {
                self.log.write(
                    "WARNING",
                    "autopilot",
                    &format!("DeepSeek {model} attempt {attempt} failed: {why}"),
                )
            },
        )
    }
}
static FENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\x60\x60\x60.*?\x60\x60\x60").unwrap());
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s{0,3}#{1,6}\s*").unwrap());
static BULLET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*[-*•]\s+").unwrap());
static ASIDE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*[（(][^\n]{0,200}[）)]\s*$").unwrap());
static SPACING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());
static ESSAY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)【范文开始】.*?【范文结束】").unwrap());
pub fn clean_reply(text: &str) -> String {
    let no_fence = FENCE.replace_all(text, "");
    let unmarked = HEADING
        .replace_all(&no_fence, "")
        .replace("**", "")
        .replace("__", "");
    let prose = BULLET.replace_all(&unmarked, "");
    let reviewed = ASIDE.replace_all(&prose, "");
    SPACING.replace_all(&reviewed, "\n\n").trim().into()
}
pub fn clean_answer(kind: &str, text: &str) -> String {
    if !crate::planning::is_writing(kind)
        || !text.contains("【范文开始】")
        || !text.contains("【范文结束】")
    {
        return clean_reply(text);
    }
    let mut parts = Vec::new();
    let mut cursor = 0;
    for m in ESSAY.find_iter(text) {
        let prose = clean_reply(&text[cursor..m.start()]);
        if !prose.is_empty() {
            parts.push(prose)
        }
        parts.push(m.as_str().to_owned());
        cursor = m.end();
    }
    let prose = clean_reply(&text[cursor..]);
    if !prose.is_empty() {
        parts.push(prose)
    }
    parts.join("\n\n")
}
pub fn human_sentence(
    model: &str,
    transport: &mut impl Transport,
    sentence: &str,
) -> Result<String, String> {
    let prompt = "把这句答疑老师的话改成老师自己的口吻：不提识别、程序、照片处理、图片编号，其他意思、题号、选项和英文原样保留。只输出改好的这一句。";
    let raw = transport.complete(
        Request {
            model,
            json: false,
            timeout: 45,
            attempts: 1,
            max_tokens: None,
            purpose: "human_sentence",
            effort: None,
        },
        &system_user(prompt, sentence.into()),
    )?;
    Ok(clean_reply(&raw)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string())
}
pub fn resend_request(
    model: &str,
    transport: &mut impl Transport,
    student: &str,
    where_: &str,
    example: &str,
) -> Result<String, String> {
    let prompt = format!(
        "你在群里回学生。原样用已核实的位置开头，然后用一句家常话请他只补拍那一块。别再要其他材料，不加称呼或开场白。只输出要发的消息。\n可参考：{example}"
    );
    let raw = transport.complete(
        Request {
            model,
            json: false,
            timeout: 60,
            attempts: 2,
            max_tokens: None,
            purpose: "resend_request",
            effort: None,
        },
        &system_user(
            &prompt,
            format!(
                "{}\n看不清的地方：{where_}",
                student_identity(student)
            )
            .into(),
        ),
    )?;
    Ok(clean_reply(&raw)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches(['"', '“', '”'])
        .into())
}
/// The model that inventories essay photos: the setting, or the answer model when blank.
pub fn inventory_model(values: &serde_json::Map<String, Value>) -> &str {
    let named = |key: &str| values.get(key).and_then(Value::as_str).unwrap_or_default().trim();
    Some(named("writing_inventory_model"))
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| named("answer_model"))
}
pub fn inventory(
    transport: &mut impl Transport,
    model: &str,
    prompt: &str,
    content: &Value,
    tokens: u64,
) -> Result<Value, String> {
    let raw = transport.complete(
        Request {
            model,
            json: true,
            timeout: 600,
            attempts: 1,
            max_tokens: Some(tokens),
            purpose: "inventory_writing",
            // Sorting photos into essays passed the same checks at either depth (26 of 28).
            effort: Some("low"),
        },
        &system_user(prompt, content.clone()),
    )?;
    serde_json::from_str(&raw).map_err(|e| e.to_string())
}

#[cfg(test)]
mod draft_effort_tests {
    use super::*;

    // AA-191: on 120 replayed tasks a low-effort first draft was as accurate as the
    // default, so only that call is lowered. Rewrites follow a detected problem.
    #[test]
    fn fs_verify_038_only_the_first_objective_draft_thinks_less() {
        let mut values: serde_json::Map<String, Value> =
            serde_json::from_str(include_str!("settings_defaults.json")).unwrap();
        for kind in ["阅读理解", "七选五", "完形填空", "语法填空"] {
            assert_eq!(draft_effort(&values, true, kind), Some("low"), "{kind}");
            assert_eq!(draft_effort(&values, false, kind), None, "a rewrite of {kind}");
        }
        for kind in ["应用文", "读后续写", "其他英语问题", "客观题方法", "听力"] {
            assert_eq!(draft_effort(&values, true, kind), None, "{kind}");
        }
        values.insert("answer_draft_effort".into(), json!("high"));
        assert_eq!(draft_effort(&values, true, "阅读理解"), None);

        let mut opts = completion::Options {
            base: "https://api.deepseek.com",
            model: "deepseek-flash",
            json_mode: false,
            max_tokens: None,
            proxy_port: None,
            timeout: Duration::ZERO,
            attempts: 0,
            purpose: "answer",
            effort: Some("low"),
            temperature: None,
        };
        let body = |opts: &completion::Options| -> Value {
            serde_json::from_slice(&completion::prepare(opts, &[]).unwrap().body).unwrap()
        };
        assert_eq!(body(&opts)["reasoning_effort"], "low");
        opts.effort = None;
        assert!(body(&opts).get("reasoning_effort").is_none());
    }
}

#[cfg(test)]
mod inventory_model_tests {
    use super::*;

    struct Seen(Vec<String>);
    impl Transport for Seen {
        fn complete(&mut self, request: Request<'_>, _: &[Value]) -> Result<String, String> {
            self.0.push(request.model.to_owned());
            Ok("{}".into())
        }
    }

    // AA-177: the essay inventory always called deepseek-reasoner, whatever the
    // settings said. It now uses its own setting, or the answer model when blank.
    #[test]
    fn inventory_uses_the_configured_model() {
        let defaults: serde_json::Map<String, Value> =
            serde_json::from_str(include_str!("settings_defaults.json")).unwrap();
        assert_eq!(inventory_model(&defaults), "deepseek-reasoner");
        let mut values = serde_json::Map::new();
        values.insert("writing_inventory_model".into(), json!(" 合成清点模型 "));
        values.insert("answer_model".into(), json!("合成作答模型"));
        assert_eq!(inventory_model(&values), "合成清点模型");
        values.insert("writing_inventory_model".into(), json!(""));
        assert_eq!(inventory_model(&values), "合成作答模型");
        let mut seen = Seen(vec![]);
        inventory(&mut seen, inventory_model(&values), "清点", &json!([]), 24000).unwrap();
        assert_eq!(seen.0, ["合成作答模型"]);
    }
}
