use super::*;
// Evidence passed to the judge is restricted to the same printed targets as the answer.
pub fn messages(
    system: &str,
    q: &Value,
    t: &Value,
    ours: &BTreeMap<u32, String>,
    evidence: &[String],
    analysis: &str,
    semantic_text: &str,
    blank_map: &str,
) -> (Vec<Value>, BTreeSet<u32>) {
    let pages = items(&t["images"]);
    let cleaned = items(&q["cleaned_images"]);
    let text = items(&q["image_catalog"])
        .iter()
        .filter(|p| pages.is_empty() || pages.contains(&p["image_number"]))
        .map(|p| {
            let mut s1 = format!("图片{} 原图识别：\n{}", p["image_number"], s(&p["text"]));
            if let Some(c) = cleaned
                .iter()
                .rev()
                .find(|c| c["image"] == p["image_number"])
                && let Some(extra) = c["text"].as_str().filter(|v| !v.is_empty())
            {
                s1.push_str("\n同图去手写后识别：\n");
                s1.push_str(extra);
            }
            s1
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let numbers = ours
        .keys()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join("、");
    let mut printed = vec![];
    if !semantic_text.is_empty() {
        printed.push(semantic_text.to_owned());
    }
    if t["type"] == "完形填空" && blank_map.contains("原图印刷空号：") {
        printed.push(blank_map.to_owned());
    }
    if let Some(ms) = t["items"].as_object() {
        for (n, m) in ms {
            printed.push(format!("第{n}题：{}\n{}", s(&m["stem"]), s(&m["options"])));
        }
    }
    if let Some(ms) = t["recovered"].as_object() {
        for (n, m) in ms {
            let extra = m["hint"]
                .as_str()
                .filter(|v| !v.is_empty())
                .map_or(String::new(), |v| format!("（提示词 {v}）"));
            printed.push(format!("第{n}题：{}{extra}", s(&m["sentence"])));
        }
    }
    let reading = t["type"] == "阅读理解";
    let locate = if reading {
        "核对题号、题干和对应选项，再查文章依据"
    } else if t["type"] == "完形填空" {
        "先把本卷四个选项分别代回原句，确认空格修饰谁。遇到状态变化，要区分变化前与变化后，结合后文是否恢复原状，引用能区分两个选项的原文"
    } else {
        "先按学生试卷确定所问的每一题（每个空）在哪两句之间"
    };
    let worked = analysis.find("### 第").map_or(analysis, |i| &analysis[i..]);
    let mut user = format!(
        "学生问{}第 {numbers} 题。下面是学生试卷照片的识别文字（学生的手写可能把部分题号盖住了）：\n{}\n\n",
        s(&t["type"]),
        front(&text, 12000)
    );
    if !printed.is_empty() {
        user.push_str("按原图复核的题号与印刷题面：\n");
        user.push_str(&printed.join("\n"));
        user.push_str("\n\n");
    }
    if !worked.is_empty() {
        user.push_str("另一份资料：作业帮找到的同一篇文章（可能是另一个版本，空的个数、题号不一定一样），它逐题给出了空前后的句子、分析和答案（资料也可能出错）：\n");
        user.push_str(front(worked, 8000));
        user.push_str("\n\n");
    }
    if !evidence.is_empty() {
        user.push_str("核对发现：\n");
        user.push_str(&evidence.join("\n"));
        user.push_str("\n\n");
    }
    let which = if !worked.is_empty() && evidence.is_empty() {
        "资料"
    } else {
        "上面的"
    };
    user.push_str(&format!("已有一份答案：{}，它和{which}不一致。请只做判决，不写讲解：{locate}，再按课程方法判断答案，已有答案对就维持，不对就改。\n只输出 JSON：",ours.iter().map(|(n,a)|format!("{n} {a}")).collect::<Vec<_>>().join("，")));
    let mut quoted: BTreeSet<u32> = items(&t["semantic_numbers"])
        .iter()
        .filter_map(|v| v.as_u64().and_then(|i| i.try_into().ok()))
        .collect();
    if reading {
        quoted.extend(
            ours.keys()
                .filter(|n| crate::config::truthy(&t["_semantic_items"][n.to_string()]["passage"]))
                .copied(),
        );
    }
    let mut template = json!({});
    for n in ours.keys() {
        let mut row = json!({"answer":"答案","reason":"一句话理由"});
        if !reading {
            row["before"] = json!("空前一句");
            row["after"] = json!("空后一句");
        }
        if quoted.contains(n) {
            row["quote"] = json!("原文逐字引用");
        }
        template[n.to_string()] = row;
    }
    user.push_str(&template.to_string());
    if !quoted.is_empty() {
        user.push_str("\n有 quote 字段的题，从该题印刷正文逐字引用连续 4 至 48 个英文单词。材料不足时略去该题。");
    }
    user.push_str("\nreason 用对学生说话的口吻，一句话说清原文依据和另一个选项错在哪。需逐字引用时把引文放在 quote。不要提资料、作业帮、复核、投票、判定、模型、系统或程序。");
    (system_user(system, user.into()), quoted)
}
/// The reason is sent to the student: an overlong one ends at its last complete
/// clause, never in the middle of a word or comparison (AA-182).
fn whole_clauses(reason: &str, count: usize) -> &str {
    let head = front(reason, count);
    if head.len() == reason.len() {
        return reason;
    }
    let end = head
        .rfind(['。', '！', '？', '；'])
        .or_else(|| head.rfind('，'));
    end.map_or(head, |i| &head[..i])
}
pub fn parse(
    reply: &str,
    t: &Value,
    ours: &BTreeMap<u32, String>,
    quoted: &BTreeSet<u32>,
    support: impl Fn(&Value, &str) -> String,
) -> Value {
    let mut out = json!({});
    let Some(start) = reply.find('{') else {
        return json!({"_dropped":["没有 JSON"]});
    };
    let Some(parsed) = reply[start..].rfind('}')
        .and_then(|end| serde_json::from_str::<serde_json::Map<String, Value>>(&reply[start..=start+end]).ok()) else {
        return json!({"_dropped":["JSON 无效"]});
    };
    let mut missing: BTreeSet<_> = ours.keys().copied().collect();
    let mut dropped = BTreeSet::new();
    for (number, item) in parsed {
        if number.starts_with('_') { continue; }
        // Keep labels such as 第39题, but never join two separate numbers
        // (e.g. 3、9) into a vote for an unrelated question on the same page.
        let digits: String = number.trim_matches(|c: char| !c.is_numeric())
            .chars()
            .map(|c| match c {
                '０'..='９' => (b'0' + (c as u32 - '０' as u32) as u8) as char,
                _ => c,
            })
            .collect();
        let Ok(n) = digits.parse::<u32>() else {
            continue;
        };
        if !ours.contains_key(&n) {
            continue;
        }
        missing.remove(&n);
        if matches!(item["answer"], Value::Array(_) | Value::Object(_) | Value::Bool(_)) {
            dropped.insert("答案格式无效");
            continue;
        }
        let raw_answer = crate::config::spelling(&item["answer"]);
        let answer = raw_answer.trim();
        if !crate::config::truthy(&item["answer"]) || answer.is_empty() {
            dropped.insert("没给答案");
            continue;
        }
        let reason = s(&item["reason"]).trim();
        let raw_quote = s(&item["quote"]).trim();
        let quote = if raw_quote.is_empty() { String::new() } else {
            support(&t["_semantic_items"][n.to_string()], raw_quote)
        };
        if quoted.contains(&n) && quote.is_empty() {
            dropped.insert(if raw_quote.is_empty() { "缺原文引文" } else { "引文在原文里找不到" });
            continue;
        }
        if reason.is_empty() {
            dropped.insert("缺理由");
            continue;
        }
        let a = if matches!(answer.as_bytes().first(), Some(b'A'..=b'G'))
            && !answer
                .as_bytes()
                .get(1)
                .is_some_and(u8::is_ascii_alphabetic)
        {
            &answer[..1]
        } else {
            front(answer, 60)
        };
        let reason = whole_clauses(reason, 240);
        out[n.to_string()] = if quote.is_empty() { json!([a, reason]) } else {
            json!([a, format!("“{quote}” {reason}"), quote])
        };
    }
    if !missing.is_empty() { dropped.insert("缺所问题号"); }
    if !dropped.is_empty() { out["_dropped"] = json!(dropped); }
    out
}
