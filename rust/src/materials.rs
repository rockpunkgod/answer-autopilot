//! Render the evidence for classifying a question, including previous delivered answers.
use crate::intake_text::quoted_text;
use crate::model_prompts::PlanningOrder;
use regex::Regex;
use serde_json::{Map, Value};
#[cfg(not(feature = "native-ocr"))]
use sha2::{Digest, Sha256};
#[cfg(not(feature = "native-ocr"))]
use std::{fs::File, io};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::LazyLock,
};

const GRADE: &str = "【看图判出的错题题号：看图模型看照片判出学生做错的题，按图片和篇列出。看图判断，个别可能误判】";
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn txt(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn fallback<'a>(v: &'a Value, alt: &'a str) -> &'a str {
    v.as_str().filter(|s| !s.is_empty()).unwrap_or(alt)
}
fn display(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}
fn number_list(v: &Value) -> String {
    list(v).iter().map(display).collect::<Vec<_>>().join("、")
}
fn meaningful(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
fn first_chars(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

pub(crate) fn fingerprint(page: &Value) -> Option<String> {
    #[cfg(feature="native-ocr")]
    return answer_vision::checked_papers::fingerprint(std::path::Path::new(page["image_path"].as_str()?)).ok();
    #[cfg(not(feature="native-ocr"))]
    {
    let mut file = File::open(page["image_path"].as_str()?).ok()?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
    }
}

fn reading_scope<'a>(q: &Value, verified: &'a Value) -> Option<&'a Value> {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A(?:老师)?(?:请|麻烦)?(?:帮我)?(?:讲解?|分析|看)(?:一下|下|一讲)?(?:这篇)?(?:阅读)?([A-D])篇[吧吗嘛呀啊。？！!?]*\z").unwrap()
    });
    let parts = list(&q["parts"]);
    let words = parts
        .iter()
        .filter(|p| p["role"] != "context" && p["kind"] == "text")
        .map(|p| txt(p.get("student_text").unwrap_or(&p["text"])))
        .collect::<String>();
    let words = words.replace(
        |ch: char| ch.is_whitespace() || ('\x1c'..='\x1f').contains(&ch),
        "",
    );
    let label = PATTERN.captures(&words)?[1].to_ascii_uppercase();
    let mut photos = parts
        .iter()
        .filter(|p| p["role"] != "context" && p["kind"] == "image")
        .map(|p| {
            verified
                .get("ink_reviews")?
                .get(fingerprint(p)?)?
                .get("阅读理解")
        });
    let first = photos.next()??;
    (first["passage_label"] == label && photos.all(|v| v == Some(first))).then_some(first)
}

pub(crate) fn page_grade<'a>(q: &'a Value, page: &Value) -> Option<&'a Value> {
    list(&q["grading"]["images"]).iter().find(|r| {
        r["status"] == "GRADED" && (r["question_id"].is_null() || r["question_id"] == q["id"])
            && if !r["message_id"].is_null() { r["message_id"] == page["id"] }
               else { !page["image_number"].is_null() && r["image"] == page["image_number"] }
    })
}
fn wrong_numbers(q: &Value, scope: Option<&Value>) -> String {
    let numbers: HashMap<_, _> = list(&q["image_catalog"])
        .iter()
        .filter_map(|p| Some((p["id"].as_i64()?, &p["image_number"])))
        .collect();
    let targets: HashSet<String> = scope
        .into_iter()
        .flat_map(|s| list(&s["passage_numbers"]))
        .map(display)
        .collect();
    let mut lines = Vec::new();
    let mut unmatched = Vec::new();
    for rec in list(&q["grading"]["images"])
        .iter()
        .filter(|r| r["status"] == "GRADED")
    {
        let image = rec["message_id"]
            .as_i64()
            .and_then(|id| numbers.get(&id).copied())
            .unwrap_or(&rec["image"]);
        if scope.is_none() && q["reading"]["find_wrong"] == true {
            for note in list(&rec["mark_warnings"]).iter().filter_map(Value::as_str)
                .filter(|note| note.starts_with("未归入篇目的批改："))
            {
                unmatched.push(format!("图{} {note}", display(image)));
            }
        }
        for material in list(&rec["materials"]) {
            if scope.is_some()
                && matches!(txt(&material["type"]), "完形填空" | "语法填空" | "七选五")
            {
                continue;
            }
            let mut wrong: Vec<String> = if material["verified_wrong"].is_null() {
                list(&material["items"])
                    .iter()
                    .filter(|i| i["mark"] == "错")
                    .map(|i| display(&i["number"]))
                    .collect()
            } else {
                list(&material["verified_wrong"])
                    .iter()
                    .map(display)
                    .collect()
            };
            if scope.is_some() {
                wrong.retain(|n| targets.contains(n));
            }
            if !wrong.is_empty() {
                lines.push(format!(
                    "图片{}《{}》（{}）：{}",
                    display(image),
                    fallback(&material["material"], "未命名材料"),
                    fallback(&material["type"], "题型未知"),
                    wrong.join("、")
                ));
            }
        }
    }
    if !unmatched.is_empty() {
        lines.push(format!("【另有未定位批改】{}\n先讲已定位的题。未定位批改不计入已确认错题，避免并到另一篇的同号题。", unmatched.join("\n")));
    }
    lines.join("\n")
}

fn student_request(q: &Value) -> Vec<String> {
    let words = list(&q["parts"])
        .iter()
        .filter(|p| p["kind"] != "image")
        .map(|p| {
            let label = match txt(&p["role"]) {
                "context" => "往前翻到的历史消息",
                "record" => "转发记录中的消息",
                _ => "学生本次消息",
            };
            format!("{label} ID {}：{}", display(&p["id"]), txt(&p["text"]))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut lines = vec![
        format!("【本次提问及附带上下文，批次ID {}】", display(&q["id"])),
        words,
    ];
    if meaningful(&q["intent"]["category"]) {
        let ignored = [
            "reading",
            "input_sha256",
            "route_receipt",
            "model",
            "reused",
            "prompt_eval_count",
            "eval_count",
        ];
        let kept: Map<String, Value> = q["intent"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| !ignored.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        lines.push(format!("【本地意图】{}", Value::Object(kept)));
    }
    let reading = &q["reading"];
    if meaningful(reading) {
        let mut said = Vec::new();
        if meaningful(&reading["explain"]) {
            said.push(format!("要讲 {}", number_list(&reading["explain"])));
        }
        if meaningful(&reading["skip"]) {
            said.push(format!("已懂不讲 {}", number_list(&reading["skip"])));
        }
        if meaningful(&reading["scoped_skip"]) {
            said.push(format!(
                "这些举例的题号只在学生点名的篇章内已懂。原话：{}",
                txt(&reading["scoped_skip"]["words"])
            ));
        }
        if meaningful(&reading["find_wrong"]) {
            said.push("要找出照片上做错的题".into());
        }
        said.push(
            if meaningful(&reading["writing"]) {
                "问的是自己的写作"
            } else {
                "问的不是写作"
            }
            .into(),
        );
        lines.push(format!(
            "【学生原话解析（只依据学生原话）】{}",
            said.join("；")
        ));
    }
    let resend = &q["resend"];
    if meaningful(resend) {
        let numbers = number_list(&resend["numbers"]);
        if meaningful(&resend["whole"]) {
            let done = if meaningful(&resend["delivered"]) {
                format!(
                    "上次已经讲过的第 {} 题不再讲。",
                    number_list(&resend["delivered"])
                )
            } else {
                String::new()
            };
            lines.push(format!("【学生补发照片】上一次学生要整批讲解，第 {numbers} 题当时缺题面或看不清，标为待定；这次的照片就是学生补发的。这几题所在的那一篇，以这次照片为准整篇讲完：照片上这篇的全部题都放进任务，上次只看到其中几个题号的，按这次照片补齐，不只讲待定的几题。{done}这次补发的照片上还有上次没讲过、题面完整的别的材料，也一起讲；只露出一角、题面不全的残篇不讲，也不用请学生补发。上次批次里别的材料（不在这次照片上的）照上次的处理，不放进这次的任务。学生另有提问的照问。"));
        } else {
            lines.push(format!("【学生补发清晰照片】上一次回答里第 {numbers} 题因照片看不清标为待定，这次的照片就是学生补发的清晰版。先把这几题讲完；学生另有提问的照问。"));
        }
    }
    if meaningful(&q["cleaned_images"]) && meaningful(&q["context_plan"]) {
        lines.push(format!(
            "【已确认的本次范围，补充识别后只补全和细化，不缩小批次或省略原任务】{}",
            q["context_plan"]
        ));
    }
    lines
}

fn history_record(item: &Value) -> String {
    let raw = display(&item["plan"]);
    let plan = if raw.trim_start().starts_with(['[', '{']) {
        serde_json::from_str::<Value>(&raw).map_or(raw, |v| v.to_string())
    } else {
        raw
    };
    let words = list(&item["parts"])
        .iter()
        .filter(|p| p["kind"] != "image")
        .map(|p| format!("消息ID {}：{}", display(&p["id"]), txt(&p["text"])))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "批次ID {}，状态{}，题型{}，请求题号{}：{words}\n此前计划：{plan}\n已生成汇总（只有SENT/HUMAN才表示已交付）：{}\n此前讲解片段：{}",
        display(&item["id"]),
        display(&item["status"]),
        display(&item["kind"]),
        display(&item["targets"]),
        display(&item["summary"]),
        first_chars(txt(&item["answer"]), 1200)
    )
}

pub(crate) fn cache_makeup_note(q: &Value) -> Option<String> {
    let ctx = &q["context_plan"];
    if ctx["cache_photo_makeup"] != true { return None; }
    let late = ctx["late_original"] == true;
    let numbers = |own: bool| {
        list(&q["image_catalog"])
            .iter()
            .filter(|p| (p["question_id"] == q["id"]) == own)
            .map(|p| display(&p["image_number"]))
            .collect::<Vec<_>>()
            .join("、")
    };
    let mut note = if late {
        let read = numbers(false);
        let others = if read.is_empty() {
            String::new()
        } else {
            format!("图片 {read} 是原单里当时就读到的，文章或题目跨页时拿来对照，上面已经讲过的题不讲。")
        };
        format!("图片 {} 是原单里的一张：当时只取到缩略图，上面的题没讲成，现在找到了原图。{others}只讲学生在原单里要求讲、原单没讲出来（原单汇总写待定或没有提到）、文章或题目至少有一部分在新找到的照片上的题。文章在新照片上、题目印在读到的页上的也要讲，images 把这两页都写上。原单或后来的工单讲过的题不重复讲，学生没问的题不讲。没有这样的题时，needs_answer 填 false。", numbers(true))
    } else {
        String::from("这是工作台补收的照片。按原单学生的请求，只讲本单新增照片的题。原单题图只作背景，不重复讲。")
    };
    if let Some(old) = list(&q["history"]).iter().find(|h| h["id"] == ctx["photo_makeup_of"]) {
        // The pages of the earlier ticket are in the catalog of a make-up the program began.
        for p in list(&old["parts"]).iter().filter(|p| p["role"] == "student" && !(late && p["kind"] == "image")) {
            let label = if p["kind"] == "image" { "原单照片识别文字" } else { "原单学生原话" };
            note.push_str(&format!("\n{label}：{}", first_chars(txt(&p["text"]), 4000)));
        }
    }
    Some(note)
}

pub fn material(
    q: &Value,
    order: Option<&PlanningOrder>,
    verified: &Value,
) -> Result<String, fancy_regex::Error> {
    if q.get("image_catalog").is_none() {
        return legacy(q);
    }
    let catalog = list(&q["image_catalog"]);
    let history = list(&q["history"]);
    let grouped = order.is_some()
        && !catalog.is_empty()
        && q["id"].is_i64()
        && catalog.iter().all(|p| p["question_id"].is_i64())
        && history.iter().all(|p| p["id"].is_i64());
    let mut batches: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    let mut index = Vec::new();
    let mut lines = if grouped {
        vec!["【原图与答疑记录】批次ID越大越新，原图按消息ID查找，任务图号见对照表。同图可含多篇，跨篇可同号。以最后的本次提问为准。".into()]
    } else {
        vec!["（材料依次是：完整图片目录、同一学生此前的记录、看图和去手写的补充、本次提问。判断以最后的本次提问为准。）".into(),"【完整图片目录：各图片可能含多篇，题号可能跨篇重复】".into()]
    };
    let mut repeats = HashMap::new();
    for p in catalog {
        *repeats.entry(txt(&p["text"])).or_insert(0) += 1;
    }
    let mut first_copy: HashMap<(String, &str), &Value> = HashMap::new();
    for p in catalog {
        let id = display(&p["id"]);
        let number = display(&p["image_number"]);
        let batch = display(&p["question_id"]);
        let source = if meaningful(&p["crop_source_id"]) {
            format!(
                "与同一学生消息ID {} 的原图局部像素吻合，以下为该原图识别文字\n",
                display(&p["crop_source_id"])
            )
        } else {
            String::new()
        };
        let raw = txt(&p["text"]);
        let mut text = fallback(&p["text"], "（本图文字未能识别，不能视为没有题）").to_owned();
        if source.is_empty()
            && raw.chars().count() >= 80
            && repeats[raw] > 1
            && let Some(key) = fingerprint(p)
        {
            let prev = *first_copy.entry((key, raw)).or_insert(p);
            if prev["image_number"] != p["image_number"] {
                let reference = if grouped {
                    format!("消息ID {}", display(&prev["id"]))
                } else {
                    format!("上方图片{}", display(&prev["image_number"]))
                };
                text = format!(
                    "【重发同一原图：识别全文见{reference}，本条仍按自己的图片编号和批次引用】"
                );
            }
        }
        let label = format!("图片{number}，发题批次ID {batch}，消息ID {id}");
        if grouped {
            index.push(label);
            batches
                .entry(p["question_id"].as_i64().unwrap())
                .or_default()
                .push(format!("批次{batch} 消息ID {id}\n{source}{text}"));
        } else {
            lines.push(format!("{label}\n{source}{text}"));
        }
    }
    if !grouped {
        lines.push("【同一学生此前请求与交付记录】".into());
    }
    for h in history {
        let dest = if grouped {
            batches.entry(h["id"].as_i64().unwrap()).or_default()
        } else {
            &mut lines
        };
        dest.push(history_record(h));
    }
    if grouped {
        lines.extend(order.unwrap().order(
            q["student"].as_str(),
            q["id"].as_i64().unwrap(),
            batches,
        ));
        lines.push(format!("【本次图片编号对照】\n{}", index.join("\n")));
    }
    let mut now = student_request(q);
    let scope = reading_scope(q, verified);
    if let Some(s) = scope {
        now.push(format!(
            "学生明确要讲本图阅读 {} 篇（{}），印刷题号为 {}，按整篇规划。",
            txt(&s["passage_label"]),
            txt(&s["title"]),
            number_list(&s["passage_numbers"])
        ));
    }
    let wrong = wrong_numbers(q, scope);
    if !wrong.is_empty() {
        lines.push(format!("{GRADE}\n{wrong}"));
    }
    let mut marks = Vec::new();
    for page in list(&q["image_catalog"]).iter().filter(|p| p["question_id"] == q["id"]) {
        if let Some(record) = page_grade(q, page) {
            let selected: Vec<_> = list(&record["student_marks"]).iter()
                .filter(|m| matches!(txt(&m["style"]), "划线" | "圈出" | "打点" | "星标"))
                .map(|m| format!("{}（{}）", display(&m["number"]), txt(&m["style"]))).collect();
            if !selected.is_empty() {
                marks.push(format!("图{}：{}", display(&page["image_number"]), selected.join("、")));
            }
        }
    }
    if !marks.is_empty() {
        lines.push(format!("【学生标出的题号】\n{}", marks.join("\n")));
    }
    for p in list(&q["cleaned_images"]) {
        lines.push(format!(
            "图片{}的去手写补充识别（可能误擦空位或符号，须与原识别合看）：\n{}",
            display(&p["image"]),
            txt(&p["text"])
        ));
    }
    lines.append(&mut now);
    lines.extend(cache_makeup_note(q));
    Ok(lines.join("\n\n"))
}

fn render(parts: &[Value], limit: usize) -> Result<Vec<String>, fancy_regex::Error> {
    let mut out = Vec::new();
    let mut count = 0;
    for p in parts {
        if p["kind"] == "image" {
            count += 1;
            out.push(format!(
                "[图片{count} 识别文字]\n{}",
                first_chars(fallback(&p["text"], "（图片文字未能识别）"), limit)
            ));
        } else if meaningful(&p["text"]) {
            let text = txt(&p["text"]);
            let label = if quoted_text(text)? {
                "学生转引的别人的话（不是本次提问，题号不算学生要问的）"
            } else {
                "学生文字"
            };
            out.push(format!("[{label}] {text}"));
        }
    }
    Ok(out)
}

fn legacy(q: &Value) -> Result<String, fancy_regex::Error> {
    let mut lines = vec![format!(
        "【本次学生消息】\n{}",
        crate::brain::student_identity(&display(&q["student"]))
    )];
    lines.extend(render(list(&q["parts"]), 6000)?);
    if meaningful(&q["history"]) {
        if !list(&q["parts"]).iter().any(|p| p["kind"] == "image") {
            lines.push("（本次没有新图片：如果是在追问，题面以下面此前记录里的图片为准。）".into());
        }
        lines.push("【此前与该学生的答疑记录，按时间先后；本次多半是在追问这些】".into());
        for (i, h) in list(&q["history"]).iter().enumerate() {
            let asked = if let Some(parts) = h.get("parts") {
                render(list(parts), 5000)?.join("\n")
            } else {
                txt(&h["question"]).to_owned()
            };
            lines.push(format!(
                "—— 第{}次（题型：{}）——\n学生发来：\n{asked}\n老师当时的回答：\n{}",
                i + 1,
                fallback(&h["kind"], "未知"),
                first_chars(fallback(&h["answer"], "（未回答）"), 3000)
            ));
        }
    }
    Ok(lines.join("\n\n"))
}
