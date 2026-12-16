//! Read a student's own request with the configured local Ollama model.
use crate::{
    completion::wire_json,
    config::{Settings, coerce, truthy},
    intake_text::{question_numbers, quoted_text},
};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    sync::{Condvar, LazyLock, Mutex},
    time::{Duration, Instant},
};
pub mod reading;
pub mod reuse;

const GUIDE: &str = include_str!("../resources/intent/guide.txt");
const LABELS: [&str; 10] = [
    "",
    "新题",
    "追问",
    "补充",
    "更正",
    "同材料其他小题",
    "异议",
    "致谢或结束",
    "转述回复",
    "无关消息",
];
static QUOTATIONS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"“[^”]*”|「[^」]*」").unwrap());
static QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"[?？]|(?:吗|么)[呀啊呢\s\x1c-\x1f]*(?:$|[，,。！!\n])|为什[么麼]|为啥|能不能|可不可以",
    )
    .unwrap()
});
static CLARIFIES_MEANING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|[，,。！!\s])我(?:这里|这儿|这句|这一句|当时|原本|其实|本来)*",
        r"(?:是)?(?:想(?:表达|说|写|讲)的(?:是)?|的(?:意思|原意)(?:是)?|写的是|说的是)",
        r"[，,：:\s]*[^\s。！？!?]"
    ))
    .unwrap()
});
/// The student owns up to a typo or slip and names what they meant ("我打错字了，是and"), so
/// the delivered answer explained the wrong word and the question stands again.
static CORRECTS_OWN_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:(?:打|输|写|说|拼)错|(?:打|输|写)成|笔误|口误)[^。！？!?]{0,8}?",
        r"(?:[，,：:\s]是|[了的]是|应该是|其实是)",
        r"\s*([^，,。！？!?；;\n]+)"
    ))
    .unwrap()
});
pub fn corrects_own_words(words: &str) -> bool {
    static REASSERTS_QUESTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"我(?:想|要)?问的(?:是|其实是)\s*[^\s，,。！？!?]").unwrap());
    REASSERTS_QUESTION.is_match(words)
        || CORRECTS_OWN_WORDS.captures_iter(words).any(|m| {
            let correction = m[1].trim();
            // Acknowledging a mistake or explaining its cause is not a replacement for
            // the words in the question (e.g. "我写错了，是因为没看清").
            !correction.is_empty()
                && ![
                    "因为",
                    "由于",
                    "自己",
                    "我",
                    "你",
                    "他",
                    "她",
                    "没看清",
                    "没注意",
                ]
                .iter()
                .any(|prefix| correction.starts_with(prefix))
                && !matches!(correction, "的" | "这样" | "对的" | "好的" | "谢谢老师")
        })
}
static LOCATES_MATERIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:作文|续写|习作|原文|题面|题目|选项|答题框|答案)(?:正文|部分)?[\s，,]*(?:就|是)?在",
        r"(?:紧接着的|前面|后面|后边|上面|下面|(?:第|上|下|前|后|另)\s*[一二两三四五六七八九十0-9]*\s*[张页幅]|图\s*[一二两三四五六七八九十0-9]+)"
    )).unwrap()
});
static TERMS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b[a-z]{3,}\b)").unwrap());
static ANSWER_TERMS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z]+").unwrap());
static CHOICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:老师[，, ]*)?(?:第\s*)?(\d{1,3})\s*题?\s*(?:正确|参考|标准)?答案\s*(?:应该|应当|应)?\s*(?:是|为|选|[:：])\s*([A-Da-d])\s*[。.!！]?\z").unwrap()
});
static QUOTED_CHOICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\A(?:老师[，,\s]*)?(?:",
        r"(?:(?:我(?:觉得|认为|想|看)[，,\s]*)?(?:这|本|该)(?:道|一)?[题空]|(?:正确|参考|标准)?答案|我(?:觉得|认为))",
        r"\s*(?:应该|应当|应|要)?\s*(?:是|为|选|填)|",
        r"(?:为什么|为啥)\s*(?:不|不能|不是|不应该)\s*(?:选|填)?)",
        r"\s*[A-Za-z][A-Za-z '-]{0,26}\s*[。.!！?？]?\z"
    )).unwrap()
});
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn own(p: &Value) -> &str {
    s(p.get("student_text").unwrap_or(&p["text"]))
}
fn slice(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}
fn last(s: &str, n: usize) -> &str {
    let k = s.chars().count().saturating_sub(n);
    &s[s.char_indices().nth(k).map_or(s.len(), |(i, _)| i)..]
}
fn brief(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.into();
    }
    let half = ((n - 12) / 2).max(1);
    format!("{}\n[中间省略]\n{}", slice(s, half), last(s, half))
}
fn numbers(s: &str) -> Result<BTreeSet<u32>, String> {
    question_numbers(s).map_err(|e| e.to_string())
}
fn is_quote(p: &Value) -> Result<bool, String> {
    quoted_text(s(&p["text"])).map_err(|e| e.to_string())
}
fn digest(mut inputs: Value) -> String {
    inputs.sort_all_objects();
    format!("{:x}", Sha256::digest(wire_json(&inputs)))
}
fn delivered(h: &Value) -> bool {
    truthy(&h["delivered"]) || (h["status"] == "SENT" && !truthy(&h["partial"]))
}
fn properties(props: Value) -> Value {
    json!({"type":"object","properties":props,"required":props.as_object().unwrap().keys().collect::<Vec<_>>(),"additionalProperties":false})
}
fn message(
    model: &str,
    guide: &str,
    data: &Value,
    schema: Value,
    context: u32,
    predict: usize,
) -> Value {
    json!({"model":model,"stream":false,"think":false,"format":schema,"keep_alive":"60s",
        "options":{"temperature":0,"num_ctx":context,"num_predict":predict},
        "messages":[{"role":"system","content":guide},{"role":"user","content":wire_json(data)}]})
}
pub trait LocalModel {
    fn model(&self) -> &str;
    fn chat(
        &self,
        body: &Value,
        timeout: Option<Duration>,
        max_wait: Option<Duration>,
    ) -> Result<Value, String>;
}
static LOCAL_BUSY: Mutex<bool> = Mutex::new(false);
static FREE: Condvar = Condvar::new();
struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        *LOCAL_BUSY.lock().unwrap_or_else(|e| e.into_inner()) = false;
        FREE.notify_one();
    }
}
pub struct Ollama {
    model: String,
    address: String,
    timeout: Duration,
    client: reqwest::blocking::Client,
}
impl Ollama {
    pub fn new(settings: &Settings) -> Result<Self, String> {
        let address = coerce("local_model_url", &settings.values["local_model_url"])?;
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            model: s(&settings.values["local_model"]).into(),
            address: s(&address).into(),
            timeout: Duration::from_secs_f64(
                settings.values["local_model_timeout"]
                    .as_f64()
                    .unwrap_or(30.),
            ),
            client,
        })
    }
    pub fn health(&self) -> Value {
        let result = (|| -> Result<Vec<String>, String> {
            let bytes = self
                .client
                .get(format!("{}/api/tags", self.address))
                .timeout(Duration::from_secs(3))
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.bytes())
                .map_err(|e| e.to_string())?;
            let response: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            items(&response["models"])
                .iter()
                .map(|m| {
                    m["name"]
                        .as_str()
                        .map(str::to_string)
                        .ok_or("模型名称缺失".into())
                })
                .collect()
        })();
        match result {
            Ok(models) => {
                let ok = models.contains(&self.model);
                json!({"ok":ok,"models":models,"message":if ok{"本地模型已就绪"}else{"Ollama 已连接，但所选模型尚未安装"}})
            }
            Err(e) => json!({"ok":false,"models":[],"message":"本地模型未连接","error":e}),
        }
    }
}
impl LocalModel for Ollama {
    fn model(&self) -> &str {
        &self.model
    }
    fn chat(
        &self,
        body: &Value,
        timeout: Option<Duration>,
        max_wait: Option<Duration>,
    ) -> Result<Value, String> {
        let start = Instant::now();
        let guard = LOCAL_BUSY.lock().unwrap_or_else(|e| e.into_inner());
        let mut guard = if let Some(wait) = max_wait {
            FREE.wait_timeout_while(guard, wait, |busy| *busy)
                .unwrap_or_else(|e| e.into_inner())
                .0
        } else {
            FREE.wait_while(guard, |busy| *busy)
                .unwrap_or_else(|e| e.into_inner())
        };
        let mut duration = timeout.unwrap_or(self.timeout);
        if let Some(wait) = max_wait {
            let left = wait.saturating_sub(start.elapsed());
            if *guard || left.is_zero() {
                return Err("本地提问范围复核排队超时".into());
            }
            duration = duration.min(left);
        }
        *guard = true;
        drop(guard);
        let _slot = Slot;
        let bytes = self
            .client
            .post(format!("{}/api/chat", self.address))
            .header("Content-Type", "application/json")
            .timeout(duration)
            .body(wire_json(body))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.bytes())
            .map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }
}
pub fn direct_question(words: &str) -> bool {
    QUESTION.is_match(&QUOTATIONS.replace_all(words, ""))
}
fn asks_uncovered(data: &Value) -> bool {
    items(&data["numbers_asked_now"])
        .iter()
        .any(|n| !items(&data["numbers_already_covered"]).contains(n))
}
fn quoted_override(category: usize, data: &Value) -> Option<usize> {
    if truthy(&data["quoted_answer"]) && !truthy(&data["image_count"]) {
        let words: Vec<_> = items(&data["student_messages"])
            .iter()
            .map(|m| s(&m["text"]).replace(['\n', '\r'], ""))
            .collect();
        if words.iter().any(|w| QUOTED_CHOICE.is_match(w.trim())) {
            return Some(6);
        }
        if matches!(category, 7..=9) {
            if words.iter().any(|w| LOCATES_MATERIAL.is_match(w)) {
                return Some(3);
            }
            if words.iter().any(|w| {
                CLARIFIES_MEANING.is_match(w) || direct_question(w) || corrects_own_words(w)
            }) {
                return Some(if asks_uncovered(data) { 5 } else { 2 });
            }
        }
    }
    None
}
fn typo_followup(category: usize, data: &Value, history: &[Value]) -> Option<usize> {
    if category == 7
        && history
            .iter()
            .any(|h| h["status"] != "IGNORED" && delivered(h))
        && items(&data["student_messages"])
            .iter()
            .any(|m| corrects_own_words(s(&m["text"])))
    {
        // New photos or a different explicit number keep the same scope rules as
        // a regular follow-up; the typo only overturns the thanks decision.
        Some(if truthy(&data["image_count"]) {
            1
        } else if asks_uncovered(data) {
            5
        } else {
            2
        })
    } else {
        None
    }
}
pub fn settle(category: usize, data: &Value, history: &[Value]) -> usize {
    if let Some(category) =
        quoted_override(category, data).or_else(|| typo_followup(category, data, history))
    {
        return category;
    }
    let prior: Vec<_> = history
        .iter()
        .filter(|h| h["status"] != "IGNORED")
        .collect();
    if category == 7 && truthy(&data["direct_question"]) {
        let answer = prior
            .iter()
            .rev()
            .find(|h| delivered(h))
            .map_or("", |h| s(&h["answer"]))
            .to_lowercase();
        let terms: HashSet<_> = ANSWER_TERMS
            .find_iter(&answer)
            .map(|m| m.as_str())
            .collect();
        let words = items(&data["student_messages"])
            .iter()
            .map(|p| s(&p["text"]))
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        return if !truthy(&data["image_count"])
            && TERMS.find_iter(&words).any(|m| terms.contains(m.as_str()))
        {
            2
        } else {
            1
        };
    }
    if (2..=6).contains(&category) && prior.is_empty() {
        return 1;
    }
    if category == 6 && truthy(&data["quoted_answer"]) {
        return 6;
    }
    let fresh = asks_uncovered(data);
    if matches!(category, 2 | 6) && (truthy(&data["image_count"]) || fresh) {
        return if truthy(&data["image_count"]) { 1 } else { 5 };
    }
    if category == 5 && truthy(&data["image_count"]) {
        return 1;
    }
    if category == 6
        && !prior
            .iter()
            .any(|h| matches!(s(&h["status"]), "SENT" | "HUMAN" | "SENDING"))
    {
        return 1;
    }
    category
}
pub fn recheck(intent: &Value, tasks: &[Value], history: &[Value]) -> Value {
    let mut result = intent.clone();
    if !matches!(intent["category"].as_u64(), Some(2..=6))
        || intent["category"] == 3 && intent["material_source_question_id"].is_i64()
    {
        return result;
    }
    let family = |k: &str| matches!(k, "读后续写" | "应用文" | "作文其他");
    let before: HashSet<_> = history
        .iter()
        .filter_map(|h| h["kind"].as_str().filter(|s| !s.is_empty()))
        .map(family)
        .collect();
    let now: HashSet<_> = tasks
        .iter()
        .filter_map(|t| t["type"].as_str().filter(|s| !s.is_empty()))
        .map(family)
        .collect();
    if !before.is_empty() && !now.is_empty() && before.is_disjoint(&now) {
        result["category"] = 1.into();
        result["corrected_from"] = intent["label"].clone();
        result["label"] = LABELS[1].into();
    }
    result
}
pub fn corrected_choice_plan(q: &Value) -> Option<Value> {
    let current: Vec<_> = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] != "context")
        .collect();
    let [part] = current.as_slice() else {
        return None;
    };
    if part["kind"] != "text" || truthy(&part["quoted"]) {
        return None;
    }
    let words = part["student_text"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or(s(&part["text"]))
        .trim();
    let m = CHOICE.captures(words)?;
    let number = &m[1];
    let correction = m[2].to_ascii_uppercase();
    let prior = items(&q["history"]).last()?;
    if !delivered(prior) || matches!(s(&prior["status"]), "SKIPPED" | "GONE") {
        return None;
    }
    let claimed=fancy_regex::Regex::new(&format!(r"(?i)(?:^|[\s，,。！!])(?:第\s*)?{}\s*题\s*(?:的?(?:正确)?答案\s*[是为]|选)\s*([A-D])(?![A-Za-z])",regex::escape(number))).ok()?;
    let letters: HashSet<_> = claimed
        .captures_iter(s(&prior["answer"]))
        .filter_map(Result::ok)
        .map(|m| m[1].to_ascii_uppercase())
        .collect();
    let prev = letters.iter().next()?;
    if letters.len() != 1 || prev == &correction {
        return None;
    }
    let plan: Value = serde_json::from_str(s(&prior["plan"])).ok()?;
    let context: Value = serde_json::from_str(s(&prior["context_plan"])).ok()?;
    let catalog = context["catalog_ids"].as_array()?;
    let mut matches = Vec::new();
    let n = number.parse().ok()?;
    for task in plan.as_array()? {
        if matches!(s(&task["type"]), "阅读理解" | "七选五" | "完形填空")
            && numbers(s(&task["targets"])).ok()?.contains(&n)
        {
            matches.push(task);
        }
    }
    let [task] = matches.as_slice() else {
        return None;
    };
    let mut scope = Vec::new();
    for i in task["images"].as_array()? {
        let index = usize::try_from(i.as_u64()?.checked_sub(1)?).ok()?;
        let id = catalog.get(index)?;
        let photo = items(&q["image_catalog"])
            .iter()
            .rev()
            .find(|p| p["id"] == *id && truthy(&p["image_number"]))?;
        scope.push(&photo["image_number"]);
    }
    if scope.is_empty() {
        return None;
    }
    let focus = format!(
        "学生指出第{number}题答案为 {correction}，与刚才发出的 {prev} 不同。结合原图核对并回应。"
    );
    Some(
        json!({"needs_answer":true,"type":task["type"],"targets":number,
        "tasks":[{"type":task["type"],"material":s(&task["material"]),"images":scope,"targets":number,"focus":focus}],
        "reason":"学生指出已发选项与参考答案不同","context_missing":false,"context_plan":{"scope":"specific","source_question_ids":[prior["id"]],"coverage":[]}}),
    )
}
pub fn classify(q: &Value, model: &impl LocalModel, previous: &Value) -> Result<Value, String> {
    let (current, recovered): (Vec<_>, Vec<_>) = items(&q["parts"])
        .iter()
        .partition(|p| p["role"] != "context");
    let texts: Vec<_> = current.iter().filter(|p| p["kind"] != "image").collect();
    let words = texts
        .iter()
        .map(|p| s(&p["text"]))
        .collect::<Vec<_>>()
        .join("\n");
    let limit = 30.max(2000 / texts.len().max(1));
    let history = items(&q["history"]);
    let recent = &history[history.len().saturating_sub(6)..];
    let mut covered = BTreeSet::new();
    for h in recent {
        covered.extend(numbers(s(&h["targets"]))?);
    }
    let mut own_words = Vec::new();
    for p in texts {
        if !is_quote(p)? {
            own_words.push(own(p));
        }
    }
    let own_words = own_words.join(" ");
    let summary = |parts: &[&Value], limit| {
        brief(
            &parts
                .iter()
                .filter(|p| p["kind"] != "image")
                .map(|p| s(&p["text"]))
                .collect::<Vec<_>>()
                .join(" "),
            limit,
        )
    };
    let n_images = |parts: &[&Value]| {
        parts
            .iter()
            .filter(|p| p["kind"] == "image" && !crate::intake_text::sticker_image(p))
            .count()
    };
    let n = n_images(&current);
    let mut data = json!({"numbers_asked_now":numbers(&own_words)?,"numbers_already_covered":covered,
       "student_messages":current.iter().map(|p|json!({"kind":p["kind"],"text":if p["kind"]=="image"{String::new()}else{brief(own(p),limit)}})).collect::<Vec<_>>(),
       "quoted_answer":current.iter().filter(|p|p["quoted"]["source"]=="answer").map(|p|json!({"question_id":p["quoted"]["question_id"],"text":brief(s(&p["quoted"]["text"]),400)})).collect::<Vec<_>>(),
       "image_count":n,"recovered_context":{"image_count":n_images(&recovered),"words":summary(&recovered,300)},
       "history":recent.iter().map(|h|{let parts:Vec<_>=items(&h["parts"]).iter().collect();json!({"id":h["id"],"kind":h["kind"],"targets":h["targets"],"status":h["status"],"image_count":n_images(&parts),"words":summary(&parts,200)})}).collect::<Vec<_>>()});
    if let Some(binding) = q["intent"].get("requested_material") {
        data["requested_material"] = binding.clone();
    }
    if n == 0 && direct_question(&own_words) {
        data["direct_question"] = true.into();
        if let Some(h) = history
            .iter()
            .rev()
            .find(|h| delivered(h))
            .filter(|h| truthy(&h["answer"]))
        {
            data["last_delivered_answer"] = brief(s(&h["answer"]), 450).into();
        }
    }
    let hash = digest(json!({"words":words,"data":data,"model":model.model(),"guide":GUIDE}));
    if corrected_choice_plan(q).is_some() {
        return Ok(
            json!({"category":6,"label":LABELS[6],"model":"送达记录核对","action":"PLAN","input_sha256":hash,"reused":false}),
        );
    }
    if !truthy(&previous["route_receipt"])
        && previous["input_sha256"] == hash
        && matches!(previous["category"].as_u64(), Some(1..=9))
    {
        let mut prev = previous.clone();
        let previous_category = prev["category"].as_u64().unwrap() as usize;
        if let Some(category) = quoted_override(previous_category, &data)
            .or_else(|| typo_followup(previous_category, &data, history))
        {
            prev["category"] = category.into();
            prev["label"] = LABELS[category].into();
            prev["action"] = if category <= 6 { "PLAN" } else { "IGNORE" }.into();
        }
        prev["reused"] = true.into();
        return Ok(prev);
    }
    if model.model().ends_with("-cloud") || model.model().ends_with(":cloud") {
        return Err("请选择本机模型，不支持云端模型标签".into());
    }
    if let Some(result) = reuse::new_photo_decision(q, model.model(), &hash) {
        return Ok(result);
    }
    let schema =
        properties(json!({"category":{"type":"integer","enum":(1..=9).collect::<Vec<_>>()}}));
    let response = model.chat(
        &message(model.model(), GUIDE, &data, schema, 4096, 64),
        None,
        None,
    )?;
    let result = content(&response, "本地意图分类未完成")?;
    let cat = result["category"]
        .as_u64()
        .filter(|c| (1..=9).contains(c))
        .ok_or("本地意图分类结果无效")?;
    let cat = settle(cat as usize, &data, history);
    Ok(
        json!({"category":cat,"label":LABELS[cat],"model":model.model(),"action":if cat<=6{"PLAN"}else{"IGNORE"},"input_sha256":hash,"reused":false,"prompt_eval_count":response["prompt_eval_count"],"eval_count":response["eval_count"]}),
    )
}
fn content(response: &Value, unfinished: &str) -> Result<Value, String> {
    if response["done"] != true || response["done_reason"] == "length" {
        return Err(unfinished.into());
    }
    serde_json::from_str(s(&response["message"]["content"])).map_err(|e| e.to_string())
}
fn binary(
    model: &impl LocalModel,
    guide: &str,
    input: Value,
    key: &str,
    context: u32,
    timeout: u64,
    error: &str,
) -> Result<bool, String> {
    let schema = properties(json!({(key):{"type":"boolean"}}));
    let response = model.chat(
        &message(model.model(), guide, &input, schema, context, 32),
        Some(Duration::from_secs(timeout)),
        None,
    )?;
    let result: Value =
        serde_json::from_str(s(&response["message"]["content"])).map_err(|e| e.to_string())?;
    result[key].as_bool().ok_or_else(|| error.into())
}
pub fn same_essay(model: &impl LocalModel, prompt: &str, essay: &str) -> Result<bool, String> {
    binary(
        model,
        include_str!("../resources/intent/essay_guide.txt"),
        json!({"prompt":slice(prompt,6000),"essay":slice(essay,2000)}),
        "same",
        8192,
        90,
        "本地判断作文归属无效",
    )
}
pub fn teacher_ack(model: &impl LocalModel, text: &str) -> Result<bool, String> {
    binary(
        model,
        include_str!("../resources/intent/teacher_guide.txt"),
        json!({"teacher_reply":slice(text,800)}),
        "ack_only",
        2048,
        30,
        "本地判断老师回复无效",
    )
}
