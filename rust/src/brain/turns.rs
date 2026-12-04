use super::*;
use crate::{config::truthy, planning::is_writing};
use std::collections::{HashMap, HashSet};
pub fn turn_text(
    student: &str,
    parts: &[&Value],
    limit: usize,
    selected: &HashMap<i64, &Value>,
) -> String {
    let mut lines = vec![super::student_identity(student)];
    let mut images = 0;
    for p in parts {
        let earlier = match s(&p["role"]) {
            "context" => "（往前翻聊天记录找到的此前消息）",
            "record" => "（学生转发的聊天记录里的）",
            _ => "",
        };
        if p["kind"] == "image" {
            images += 1;
            if let Some(page) = p["id"].as_i64().and_then(|id| selected.get(&id))
                && truthy(&page["text"])
                && page["text"] == p["text"]
            {
                lines.push(format!(
                    "[图片{}{earlier}，识别全文见下方本任务题面]",
                    page["image_number"]
                ));
                continue;
            }
            let number = p
                .get("image_number")
                .map_or_else(|| images.to_string(), Value::to_string);
            let text = p["text"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("（图片文字未能识别）");
            lines.push(format!(
                "[图片{number}{earlier} 识别文字]\n{}",
                front(text, limit)
            ));
        } else if truthy(&p["text"]) {
            lines.push(format!("[学生文字{earlier}] {}", s(&p["text"])))
        }
    }
    lines.join("\n\n")
}
pub fn history(
    q: &Value,
    t: &Value,
    selected: &[&Value],
    bound_writing: bool,
    use_print: bool,
    _total: usize,
    reconsider_answer: bool,
) -> Vec<Value> {
    let mut budget = 40_000;
    let sids: HashMap<_, _> = selected
        .iter()
        .filter_map(|p| Some((p["id"].as_i64()?, *p)))
        .collect();
    let empty = HashMap::new();
    let link = &t["quoted_reading"];
    let linked = items(&t["quoted_messages"]);
    let separate = !linked.is_empty();
    let mut turns = Vec::new();
    for h in items(&q["history"]).iter().rev() {
        if bound_writing && !items(&t["writing_history"]).contains(&h["id"])
            || truthy(link) && h["id"] != *link
            || (truthy(&h["partial"]) || !matches!(s(&h["status"]), "SENT" | "HUMAN"))
                && !truthy(&h["delivered"])
        {
            continue;
        }
        let parts = items(&h["parts"])
            .iter()
            // The current essay turn already includes the selected spans from these photos.
            // Repeating the full historical OCR can insert a second essay printed on the same page.
            .filter(|p| t["_writing_followup_source"] != h["id"] || p["kind"] != "image")
            .filter(|p| {
                !separate
                    || p["kind"] != "text"
                    || !crate::intake_text::teacher_reminder(s(&p["text"]))
            })
            .filter(|p| {
                !truthy(link)
                    || p["kind"] != "image"
                    || reconsider_answer && selected.is_empty()
                    || p["id"].as_i64().is_some_and(|id| sids.contains_key(&id))
            })
            .collect::<Vec<_>>();
        let mut asked = turn_text(
            s(&q["student"]),
            &parts,
            5000,
            if use_print { &sids } else { &empty },
        );
        let mut reply = if reconsider_answer {
            String::new()
        } else if separate {
            items(&q["parts"])
                .iter()
                .filter(|p| linked.contains(&p["id"]) && truthy(&p["quoted"]))
                .map(|p| s(&p["quoted"]["text"]))
                .collect::<Vec<_>>()
                .join("\n\n")
        } else {
            h["answer"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("（这次由老师人工回复，内容没有记录。）")
                .to_owned()
        };
        if !reconsider_answer && truthy(&h["summary"]) {
            reply.push_str("\n\n【汇总】");
            reply.push_str(s(&h["summary"]));
        }
        if (asked.chars().count() + reply.chars().count()) as isize > budget {
            if !truthy(link) {
                break;
            }
            let half = budget.max(0) as usize / if reconsider_answer { 1 } else { 2 };
            asked = front(&asked, half).into();
            if half > 0 {
                reply = tail(&reply, half).into();
            }
        }
        budget -= (asked.chars().count() + reply.chars().count()) as isize;
        let mut pair = vec![json!({"role":"user","content":asked})];
        if !reconsider_answer {
            pair.push(json!({"role":"assistant","content":reply}));
        }
        turns.push(pair);
    }
    turns.into_iter().rev().flatten().collect()
}
pub fn current_words(
    q: &Value,
    t: &Value,
    selected: &[&Value],
    use_print: bool,
    total: usize,
) -> String {
    let linked = items(&t["quoted_messages"]);
    let separate = !linked.is_empty();
    let sids: HashMap<_, _> = selected
        .iter()
        .filter_map(|p| Some((p["id"].as_i64()?, *p)))
        .collect();
    let makeup = truthy(&q["context_plan"]["photo_makeup_of"]) && truthy(&t["request_ids"]);
    let my = items(&q["parts"])
        .iter()
        .filter(|p| {
            if p["role"] == "student"
                && p["kind"] == "text"
                && !truthy(&p["quoted"])
                && crate::intake_text::teacher_reminder(s(&p["text"]))
            {
                return false;
            }
            if total > 1
                && p["kind"] == "text"
                && items(&t["other_photo_request_ids"]).contains(&p["id"])
            {
                return false;
            }
            if p["kind"] == "text"
                && (items(&t["other_quote_request_ids"]).contains(&p["id"])
                    || separate && truthy(&p["quoted"]) && !linked.contains(&p["id"]))
            {
                return false;
            }
            if makeup
                && p["kind"] != "image"
                && !items(&t["request_ids"]).contains(&p["id"])
                && p["question_id"] != q["id"]
            {
                return false;
            }
            selected.is_empty()
                || total == 1 && !use_print
                || (p["kind"] != "image"
                    || p["id"].as_i64().is_some_and(|id| sids.contains_key(&id)))
                    && (!separate || !truthy(&p["quoted"]) || linked.contains(&p["id"]))
        })
        .collect::<Vec<_>>();
    turn_text(s(&q["student"]), &my, 6000, &sids)
}
pub fn selected<'a>(q: &'a Value, t: &Value) -> Vec<&'a Value> {
    let mut seen = HashSet::new();
    items(&t["images"])
        .iter()
        .filter_map(Value::as_i64)
        .filter(|n| seen.insert(*n))
        .filter_map(|n| {
            items(&q["image_catalog"])
                .iter()
                .rev()
                .find(|p| p["image_number"] == n)
        })
        .collect()
}
pub fn instructions(
    current: &mut String,
    q: &Value,
    task: &Value,
    kind: &str,
    targets: &str,
    index: usize,
    total: usize,
    has_turns: bool,
) {
    if has_turns && !is_writing(kind) && !items(&q["parts"]).iter().any(|p| p["kind"] == "image") {
        current.insert_str(
            0,
            "（同一位学生接着前面的对话发来，本次没有新图片：题面以前面对话里的图片为准。）\n\n",
        );
    }
    let focus = s(&task["focus"]);
    let photos = items(&task["images"]);
    let where_ = if photos.is_empty() {
        String::new()
    } else {
        format!(
            "（题面在图片{}）",
            photos
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("、")
        )
    };
    let scope = s(&q["context_plan"]["scope"]);
    if kind == "客观题方法"
        && matches!(targets, "" | "全部" | "方法" | "无")
        && !matches!(scope, "all_batch" | "remaining_batch")
    {
        current.push_str(&format!(
            "\n\n本次第 {index}/{total} 部分是方法问答{where_}。"
        ));
        if !focus.is_empty() {
            current.push_str(&format!("学生的疑问：{focus}。"))
        }
        current.push_str("按学生原话解释方法，必要时取同篇一处印刷例句演示。纯方法问答的【汇总】写“无”。若学生还明确要求做题，按所问范围讲并汇总相应题号。");
    } else {
        if total > 1 {
            current.push_str(&format!("\n\n学生这次问了好几部分，已经拆成 {total} 个讲解任务，一个一个讲。现在只写第 {index} 个任务：{kind}，第 {targets} 题{where_}"));
        } else {
            current.push_str(&format!(
                "\n\n问题类型：{kind}；学生要问：{targets}{where_}"
            ));
        }
        if !focus.is_empty() {
            current.push_str(&format!("；根据提问整理的讲解重点：{focus}"))
        }
        if total > 1 {
            current
                .push_str("。只讲这几题，按这类题的课程顺序逐题讲清，其他任务另外讲，这里不要提。");
            current.push_str(if index == 1 {
                "从这一部分开头称呼同学。"
            } else {
                "这是同一条回复的后续部分，不要再称呼同学，开头用一句话点明接下来讲哪一篇、哪几题。"
            });
            current.push_str("这一部分末尾照样单独一段【汇总】，只汇总这一部分的题。")
        } else {
            current.push_str("。请直接写出回复学生的消息。")
        }
    }
    if is_writing(kind) {
        current.push_str("\n给出完整范文时，每一篇都用独立的【范文开始】和【范文结束】两行包住全文，保留称呼、段落换行和落款。评语、原文引用和单句示例放在标记外，【汇总】仍在最后。没有范文就不用标记。");
    }
    if index == 1
        && items(&q["history"])
            .iter()
            .rev()
            .find(|h| matches!(s(&h["status"]), "SENT" | "HUMAN"))
            .is_some_and(|h| h["kind"] == "请先批改")
    {
        current.push_str("\n\n【上一次的回复】上次请学生先核对答案。这次直接接着讲。学生明确指出上张照片已经批改时，承认之前漏看；本次新发的答案或照片按本次材料使用。");
    }
}
