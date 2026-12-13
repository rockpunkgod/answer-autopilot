use super::*;
use fancy_regex::Regex as Fancy;
use std::collections::BTreeMap;

static CONNECT: LazyLock<Fancy> = LazyLock::new(|| {
    Fancy::new(r"(?i)(?<![a-z])(?:which|who|whom|whose|that|what|where|when|whether|if)(?![a-z])")
        .unwrap()
});
static TERM: LazyLock<Regex> = LazyLock::new(|| Regex::new("从句|谓语|主语|宾语|先行词").unwrap());
/// Course method names. "主语一致" names a method, so its "主语" is not a grammar term.
static METHOD_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?:三|主语|主客|结构|时态|褒贬|动静|单复|内容)一致").unwrap());
static RULE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("都|一般|是不是|是否|一定|也要|也需|必须|需要|要有").unwrap());
static THIS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("这(?:一)?(?:空|题|句)|这里|为什么选|为什么填|为何选|那一空").unwrap()
});
static CLAUSES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[？?！!。；;\n]+|(?:另外|顺便|还想问|还有个问题)").unwrap());
static HOW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A(?:那|它|这个|具体|到底|究竟|应该|该|要)*(?:怎么|咋|如何)(?:使用|用)[呢呀啊吗嘛]?\z",
    )
    .unwrap()
});
static WRITING_ASK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"怎么|如何|请教|帮我|请问").unwrap());
static PRINTED: LazyLock<Fancy> =
    LazyLock::new(|| Fancy::new(r"(?<![\d.])(\d{1,3})\s*(?:题|选\s*[A-G](?![a-zA-Z]))").unwrap());
static SPECIFIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Da-d]\s*篇|(?:这|此|该|本)(?:一)?篇|(?:[这本该]道|[这本该]一)题|第\s*\d{1,3}\s*[题空]|\d{1,3}\s*题").unwrap()
});
static LIST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[\d\s,，、–—-]+\z").unwrap());
pub fn review_kind(t: &Value) -> &str {
    let kind = s(&t["type"]);
    if kind != "客观题方法" {
        return kind;
    }
    let topic = format!(
        "{} {} {}",
        field(&t["material"], ""),
        field(&t["focus"], ""),
        field(&t["targets"], "")
    );
    if !SPECIFIC.is_match(&topic) && !LIST.is_match(&field(&t["targets"], "")) {
        ""
    } else if topic.contains("七选五") || topic.contains("七选5") {
        "七选五"
    } else if topic.contains("完形") {
        "完形填空"
    } else {
        "阅读理解"
    }
}
/// The one question type whose course module defines the method a method task asks about, or
/// "" when the words name none or more than one. "阅读" and "七选五" in the topic count too.
pub fn method_module(t: &Value) -> &'static str {
    static MODULES: LazyLock<[(&str, Regex); 3]> = LazyLock::new(|| {
        let reading = concat!(
            "阅读|同源替换|主客一致|比较级谨慎选|过度推测|因果选果|并列删除|例子非答案",
            "|三化法|逻辑简化|题干永远对|题文同序|名词定出处|动词定逻辑|跳读定位",
            "|首尾呼应法|核心名词法|重复定主旨|褒贬定态度|积极阅读法",
        );
        [
            ("阅读理解", format!("{reading}|{DESCRIBED}")),
            (
                "七选五",
                "七选五|七选5|7选5|三一致|总起句做题法|对应词法|逻辑关系法".to_owned(),
            ),
            (
                "完形填空",
                "完形|瞻前顾后|角色渗透|同根复现|三读法".to_owned(),
            ),
        ]
        .map(|(kind, names)| (kind, Regex::new(&names).unwrap()))
    });
    if t["type"] != "客观题方法" {
        return "";
    }
    let topic = format!("{} {}", field(&t["material"], ""), field(&t["focus"], ""));
    let mut found = MODULES.iter().filter(|(_, names)| names.is_match(&topic));
    match (found.next(), found.next()) {
        (Some((kind, _)), None) => kind,
        // Which way a logic word leans is taught with the seven-choice methods (ticket 523).
        (None, _) if LEAN.is_match(&topic) => "七选五",
        _ => "",
    }
}
/// The question type whose course files answer this task. A method question is answered from
/// the module that defines the method (ticket 533 asked what 并列删除 meant and got the
/// listening module, which defines nothing); one that names no module keeps the general files.
pub fn skill_kind(t: &Value) -> &str {
    let kind = s(&t["type"]);
    if kind != "客观题方法" {
        return kind;
    }
    match (review_kind(t), method_module(t)) {
        ("", "") => kind,
        ("", module) => module,
        (subject, _) => subject,
    }
}
/// Whether the words ask about a clause word or a sentence part, method names aside.
fn grammar(words: &str) -> Result<bool, String> {
    let words = METHOD_NAME.replace_all(words, " ");
    Ok(CONNECT.is_match(&words).map_err(|e| e.to_string())? || TERM.is_match(&words))
}
fn covered(words: &str, ts: &[Value]) -> Result<bool, String> {
    if grammar(words)? {
        return Ok(false);
    }
    let clauses = CLAUSES
        .split(words)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    Ok(ts
        .iter()
        .filter(|t| t["type"] == "客观题方法" && !truthy(&t["quoted_rule"]))
        .any(|t| {
            let n = s(&t["material"])
                .split(['（', '(', '：', ':'])
                .next()
                .unwrap_or("")
                .trim_matches([' ', '《', '》', '“', '”']);
            !n.is_empty()
                && clauses.first().is_some_and(|v| v.contains(n))
                && clauses
                    .iter()
                    .skip(1)
                    .all(|v| v.contains(n) || HOW.is_match(v))
        }))
}
pub fn rules(q: &Value, mut tasks: Vec<Value>) -> Result<Vec<Value>, String> {
    let parts = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] != "context")
        .collect::<Vec<_>>();
    if truthy(&q["context_plan"]["manual_kind"]) || parts.iter().any(|p| p["kind"] == "image") {
        return Ok(tasks);
    }
    let own = parts
        .iter()
        .map(|p| s(p.get("student_text").unwrap_or(&p["text"])))
        .collect::<Vec<_>>()
        .join(" ");
    let role = if truthy(&q["reading"]) {
        &q["reading"]["part_roles"]
    } else {
        &q["intent"]["reading"]["part_roles"]
    };
    // One message with words is one question. A bare "@老师" beside it adds none; a question
    // typed straight after the mention is still a question.
    let sole = parts
        .iter()
        .filter(|p| {
            let said = s(p.get("student_text").unwrap_or(&p["text"]));
            !said.trim().is_empty() && !crate::intake_text::teacher_reminder(said)
        })
        .count()
        == 1;
    let mut changed = false;
    for p in &parts {
        let words = s(&p["student_text"]);
        let quote = &p["quoted"];
        if !truthy(quote) || !named(words)?.is_empty() {
            continue;
        }
        let r = role.get(p["id"].to_string()).and_then(Value::as_str);
        let saved = tasks.iter().any(|t| t["quoted_rule"] == p["id"]);
        // The plan's only task already answers this message as a method question (tickets 513
        // and 529): a second task for the same words would answer it twice. Grammar words keep
        // the rule task unless the student names a course method.
        let planned = tasks
            .iter()
            .filter(|t| !truthy(&t["quoted_rule"]))
            .collect::<Vec<_>>();
        let answered = sole
            && matches!(planned.as_slice(), [t] if t["type"] == "客观题方法")
            && (!grammar(words)? || METHOD_NAME.is_match(words));
        if answered || (r == Some("general_rule") || saved) && covered(words, &tasks)? {
            if saved {
                tasks.retain(|t| t["quoted_rule"] != p["id"]);
                changed = true;
            }
            continue;
        }
        let word = CONNECT
            .find(words)
            .map_err(|e| e.to_string())?
            .map(|m| m.as_str().to_lowercase());
        if r.is_some_and(|v| v != "general_rule")
            || r.is_none()
                && (word.is_none()
                    || THIS.is_match(words)
                    || !TERM.is_match(words)
                    || !RULE.is_match(words))
        {
            continue;
        }
        let sources = named(s(&quote["text"]))?
            .difference(&named(&own)?)
            .copied()
            .collect::<BTreeSet<_>>();
        let mut kept = vec![];
        for t in tasks {
            // An already-bound question belongs to its own quote. Matching
            // grammar vocabulary can only replace an unbound plan.
            if truthy(&t["quoted_rule"]) {
                if t["quoted_rule"] != p["id"] {
                    kept.push(t);
                }
                continue;
            }
            let ns = named(&field(&t["targets"], ""))?;
            let topic = format!("{}{}", s(&t["material"]), s(&t["focus"]));
            if matches!(s(&t["type"]), "语法填空" | "其他英语问题")
                && (!ns.is_empty() && ns.is_subset(&sources)
                    || ns.is_empty()
                        && (topic == words
                            || word.as_ref().is_some_and(|w| {
                                topic.to_lowercase().contains(w) && TERM.is_match(&topic)
                            })))
            {
                continue;
            }
            kept.push(t)
        }
        kept.push(json!({"type":"其他英语问题","material":words,"focus":words,"targets":"全部","images":[],"quoted_rule":p["id"]}));
        tasks = kept;
        changed = true;
    }
    if changed || truthy(role) && parts.iter().any(|p| truthy(&p["quoted"])) {
        for p in parts
            .into_iter()
            .filter(|p| p["kind"] == "text" && !truthy(&p["quoted"]))
        {
            let words = s(&p["text"]);
            let r = role.get(p["id"].to_string()).and_then(Value::as_str);
            let mut kind = route("其他英语问题", words, None);
            if r == Some("writing") && !is_writing(kind) {
                kind = "作文其他"
            }
            if r != Some("writing")
                && !(r.is_none() && is_writing(kind) && WRITING_ASK.is_match(words))
            {
                continue;
            }
            let slots = tasks
                .iter()
                .enumerate()
                .filter(|(_, t)| is_writing(s(&t["type"])))
                .map(|(i, _)| i)
                .collect::<Vec<_>>();
            if slots.is_empty() {
                tasks.insert(0,json!({"type":kind,"material":words,"focus":words,"targets":"全部","images":[]}));
            } else if let [i] = slots.as_slice()
                && kind == "作文其他"
                && !truthy(&tasks[*i]["images"])
                && !truthy(&q["history"])
                && !truthy(&q["image_catalog"])
            {
                for (key, v) in [("type", kind), ("material", words), ("focus", words)] {
                    tasks[*i][key] = v.into();
                }
            }
        }
    }
    Ok(tasks)
}

pub fn resolve(q: &Value, tasks: Vec<Value>) -> Result<Vec<Value>, String> {
    let mut tasks = split_quote_targets(q, rules(q, tasks)?)?
        .iter()
        .map(|task| reading(q, task))
        .collect::<Result<Vec<_>, _>>()?;
    let groups = quote_groups(q);
    let claimed: BTreeSet<_> = tasks
        .iter()
        .flat_map(|task| items(&task["quoted_messages"]))
        .filter_map(Value::as_i64)
        .flat_map(|id| groups.get(&id).into_iter().flatten().copied())
        .collect();
    for task in &mut tasks {
        if let Some(fields) = task.as_object_mut() {
            fields.shift_remove("quoted_verified_options");
            fields.shift_remove("other_quote_request_ids");
        }
        let own: BTreeSet<_> = items(&task["quoted_messages"])
            .iter()
            .filter_map(Value::as_i64)
            .flat_map(|id| groups.get(&id).into_iter().flatten().copied())
            .collect();
        if !claimed.is_empty() {
            task["other_quote_request_ids"] = json!(claimed.difference(&own).collect::<Vec<_>>());
        }
        if !own.is_empty() {
            let focus = items(&q["parts"])
                .iter()
                .filter(|p| p["id"].as_i64().is_some_and(|id| own.contains(&id)))
                .map(|p| s(p.get("student_text").unwrap_or(&p["text"])))
                .filter(|words| !words.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !focus.is_empty() {
                task["focus"] = focus.into();
            }
        }
        if !truthy(&task["images"]) {
            let options: BTreeSet<_> = items(&q["parts"])
                .iter()
                .filter(|p| items(&task["quoted_messages"]).contains(&p["id"]))
                .flat_map(|p| items(&p["quoted"]["verified_options"]))
                .filter_map(Value::as_str)
                .collect();
            if !options.is_empty() {
                task["quoted_verified_options"] = json!(options);
            }
        }
    }
    if truthy(&q["context_plan"]["manual_kind"]) {
        return Ok(tasks);
    }
    static PARAGRAPH_ROLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"段落.{0,6}作用|各段.{0,6}作用|段意.{0,6}概括").unwrap());
    static WRITING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"作文|续写|应用文|写作|写一段|写一篇|范文|描写|素材|语料").unwrap()
    });
    let linked = tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| t["type"] == "阅读理解" && truthy(&t["quoted_reading"]))
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    if let [index] = linked.as_slice() {
        let parts = items(&q["parts"])
            .iter()
            .filter(|p| p["role"] != "context" && p["kind"] == "text")
            .map(|p| s(p.get("student_text").unwrap_or(&p["text"])))
            .collect::<Vec<_>>();
        if parts.iter().any(|p| PARAGRAPH_ROLE.is_match(p))
            && !parts.iter().any(|p| WRITING.is_match(p))
        {
            let mut focus = s(&tasks[*index]["focus"]).to_owned();
            for part in parts.iter().filter(|p| PARAGRAPH_ROLE.is_match(p)) {
                if !focus.contains(*part) {
                    if !focus.is_empty() {
                        focus.push('\n');
                    }
                    focus.push_str(part);
                }
            }
            tasks[*index]["focus"] = focus.into();
            tasks.retain(|task| {
                task["type"] != "作文其他"
                    || truthy(&task["images"])
                    || ![s(&task["focus"]), s(&task["material"])]
                        .iter()
                        .any(|value| PARAGRAPH_ROLE.is_match(value))
            });
        }
    }
    Ok(tasks)
}

fn split_quote_targets(q: &Value, tasks: Vec<Value>) -> Result<Vec<Value>, String> {
    if truthy(&q["context_plan"]["manual_kind"]) {
        return Ok(tasks);
    }
    let mut order = Vec::new();
    for part in items(&q["parts"])
        .iter()
        .filter(|p| p["quoted"]["source"] == "answer")
    {
        let ns = printed(s(&part["quoted"]["text"]))?;
        if let Some(n) = ns
            .first()
            .copied()
            .filter(|n| ns.len() == 1 && !order.contains(n))
        {
            order.push(n);
        }
    }
    if order.len() < 2
        || items(&q["parts"])
            .iter()
            .any(|p| p["kind"] == "image" && p["role"] != "context")
    {
        return Ok(tasks);
    }
    let mut result = Vec::new();
    for task in tasks {
        let ns = named(&field(&task["targets"], ""))?;
        if task["type"] == "阅读理解"
            && !truthy(&task["images"])
            && ns.len() > 1
            && ns.iter().all(|n| order.contains(n))
        {
            for n in order.iter().filter(|n| ns.contains(n)) {
                let mut scoped = task.clone();
                scoped["targets"] = n.to_string().into();
                result.push(scoped);
            }
        } else {
            result.push(task);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod followup_tests {
    use super::*;

    #[test]
    fn paragraph_followup_stays_with_linked_reading() {
        let q = json!({"parts":[{"kind":"text","student_text":"还有段落的作用大概分析成什么样"}]});
        let reading = json!({"type":"阅读理解","targets":"4","images":[1],"quoted_reading":334,"focus":"概括思路"});
        let stray = json!({"type":"作文其他","images":[],"focus":"段落的作用"});
        let tasks = resolve(&q, vec![stray.clone(), reading.clone()]).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["images"], reading["images"]);
        assert!(s(&tasks[0]["focus"]).contains("段落的作用大概分析成什么样"));

        let mixed = json!({"parts":[
            {"kind":"text","student_text":"还有段落的作用大概分析成什么样"},
            {"kind":"text","student_text":"另外帮我看下作文"}
        ]});
        assert_eq!(resolve(&mixed, vec![stray, reading]).unwrap().len(), 2);
    }

    #[test]
    fn same_delivery_quotes_keep_distinct_current_words_and_verified_options() {
        let q = json!({"student":"同学","parts":[
            {"id":10,"kind":"text","role":"student","text":"第一处怎么想","student_text":"第一处怎么想","quoted":{"source":"answer","question_id":5,"text":"31题的选项顺序","verified_options":["A Topic","C Case"]}},
            {"id":11,"kind":"text","role":"student","text":"@答疑老师"},
            {"id":12,"kind":"text","role":"student","text":"我不懂两个模型","student_text":"我不懂两个模型","quoted":{"source":"answer","question_id":5,"text":"33题的主要内容","verified_options":["B Contrast","D Types"]}},
            {"id":13,"kind":"text","role":"student","text":"对比吗"},
            {"id":14,"kind":"text","role":"student","text":"怎么不对啊"}
        ],"history":[{"id":5,"status":"SENT","partial":true,"delivered":true,"answer":"两题旧讲解"}],"image_catalog":[]});
        let tasks = resolve(
            &q,
            vec![json!({"type":"阅读理解","targets":"31,33","images":[],"focus":"错误混入两条"})],
        )
        .unwrap();
        assert_eq!(tasks[0]["images"], json!([]));
        assert_eq!(
            tasks[0]["quoted_verified_options"],
            json!(["A Topic", "C Case"])
        );
        assert_eq!(tasks[1]["images"], json!([]));
        assert_eq!(
            tasks[1]["quoted_verified_options"],
            json!(["B Contrast", "D Types"])
        );
        assert_eq!(tasks[0]["focus"], "第一处怎么想");
        assert_eq!(tasks[1]["focus"], "我不懂两个模型\n对比吗\n怎么不对啊");
        let first = crate::brain::turns::current_words(&q, &tasks[0], &[], false, 2);
        assert!(first.contains("第一处怎么想"));
        assert!(!first.contains("对比吗") && !first.contains("两个模型"));
        let second = crate::brain::turns::current_words(&q, &tasks[1], &[], false, 2);
        assert!(second.contains("对比吗") && !second.contains("第一处怎么想"));
        let history = crate::brain::turns::history(&q, &tasks[1], &[], false, false, 2, false);
        assert_eq!(history[1]["content"], "33题的主要内容");
        let mut missing = q.clone();
        missing["image_catalog"] = json!([]);
        missing["parts"][0]["quoted"]["verified_options"] = Value::Null;
        let tasks = resolve(&missing, tasks).unwrap();
        assert_eq!(tasks[0]["other_quote_request_ids"], json!([12, 13, 14]));
        assert!(tasks[0]["quoted_verified_options"].is_null());

        // A separately named question in Chinese numerals is not a continuation
        // of the quoted paragraph merely because it starts with “那”.
        let mut independent = q.clone();
        independent["parts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":15,"kind":"text","role":"student","text":"那第六题怎么做"}));
        let tasks = resolve(
            &independent,
            vec![
                json!({"type":"阅读理解","targets":"31,33","images":[]}),
                json!({"type":"阅读理解","targets":"6","images":[]}),
            ],
        )
        .unwrap();
        assert!(!s(&tasks[1]["focus"]).contains("第六题"));
        assert!(!items(&tasks[2]["other_quote_request_ids"]).contains(&json!(15)));
        assert!(
            crate::brain::turns::current_words(&independent, &tasks[2], &[], false, 3)
                .contains("第六题")
        );
    }

    #[test]
    fn quoted_target_prefers_same_students_saved_page_to_same_number_on_another_paper() {
        let plan = json!([{"type":"阅读理解","material":"Saved student paper","images":[1],"targets":"31"}]);
        let q = json!({"parts":[{
            "id":12,"kind":"text","role":"student","student_text":"这一题我还是不懂",
            "quoted":{"source":"answer","question_id":5,"text":"31题请考虑全文主旨","verified_options":["A Shared figure","B Other outcome"]}
        }],"history":[{"id":5,"status":"SENT","plan":plan.to_string(),"context_plan":"{\"catalog_ids\":[51]}"}],
        "image_catalog":[{"id":98,"image_number":1,"question_id":7,"kind":"image"},
                         {"id":51,"image_number":2,"question_id":5,"kind":"image"}]});
        let tasks = resolve(
            &q,
            vec![json!({"type":"阅读理解","targets":"31","images":[]})],
        )
        .unwrap();
        assert_eq!(tasks[0]["images"], json!([2]));
        assert_eq!(tasks[0]["material"], "Saved student paper");
        assert!(tasks[0]["quoted_verified_options"].is_null());
    }
}
pub(crate) fn printed(text: &str) -> Result<BTreeSet<u32>, String> {
    PRINTED
        .captures_iter(text)
        .map(|m| {
            m.map_err(|e| e.to_string()).and_then(|m| {
                m[1].parse()
                    .map_err(|e: std::num::ParseIntError| e.to_string())
            })
        })
        .collect()
}

fn quote_groups(q: &Value) -> BTreeMap<i64, Vec<i64>> {
    static FOLLOW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:那|所以|因为|但|可是|然后|而且|也|就是|这样|对比|怎么|为什么|为啥|不对|还是|是不是)").unwrap()
    });
    static CHINESE_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"第\s*[一二三四五六七八九十]{1,4}\s*(?:道|个|小)?[题空]").unwrap()
    });
    let mut groups = BTreeMap::<i64, Vec<i64>>::new();
    let mut last = None;
    for p in items(&q["parts"]).iter().filter(|p| p["role"] != "context") {
        let Some(id) = p["id"].as_i64() else { continue };
        if truthy(&p["quoted"]) {
            last = Some(id);
            groups.entry(id).or_default().push(id);
            continue;
        }
        let words = s(p.get("student_text").unwrap_or(&p["text"])).trim();
        if p["kind"] == "text" && crate::intake_text::teacher_reminder(words) {
            continue;
        }
        if p["kind"] == "text"
            && p["role"] == "student"
            && FOLLOW.is_match(words)
            && !SPECIFIC.is_match(words)
            && !CHINESE_NUMBER.is_match(words)
            && let Some(group) = last.and_then(|id| groups.get_mut(&id))
        {
            group.push(id);
        } else {
            last = None;
        }
    }
    groups
}

pub fn reading(q: &Value, task: &Value) -> Result<Value, String> {
    let parts = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] != "context")
        .collect::<Vec<_>>();
    if truthy(&task["quoted_rule"])
        || !matches!(s(&task["type"]), "阅读理解" | "客观题方法" | "其他英语问题")
        || parts.iter().any(|p| p["kind"] == "image")
    {
        return Ok(task.clone());
    }
    let asked = named(&field(&task["targets"], ""))?;
    let catalog = items(&q["image_catalog"]);
    let mut found = BTreeMap::new();
    for p in parts {
        let quote = &p["quoted"];
        if quote["source"] != "answer" {
            continue;
        }
        let Some(source) = items(&q["history"])
            .iter()
            .find(|h| h["id"] == quote["question_id"])
        else {
            continue;
        };
        let own = printed(s(&p["student_text"]))?;
        let mentioned = printed(s(&quote["text"]))?;
        if mentioned.is_empty()
            || !asked.is_empty() && asked.is_disjoint(&mentioned)
            || !own.is_empty() && own.is_disjoint(&mentioned)
        {
            continue;
        }
        let plan = serde_json::from_str::<Value>(s(&source["plan"])).unwrap_or_default();
        let context = serde_json::from_str::<Value>(s(&source["context_plan"])).unwrap_or_default();
        if items(&plan).is_empty()
            && mentioned.len() == 1
            && (asked.is_empty() || asked == mentioned)
        {
            let source_kind = s(&source["kind"]);
            if source_kind != "阅读理解"
                && (is_objective(source_kind) || is_writing(source_kind) || source_kind == "听力")
            {
                continue;
            }
            let recovered = (quote["exact"] == true)
                .then(|| {
                    crate::service::question_review::quoted_source_pages(
                        catalog,
                        source,
                        *mentioned.first().unwrap(),
                    )
                })
                .flatten();
            if recovered.is_none()
                && (truthy(&task["images"])
                    || task["type"] != "阅读理解"
                        && source_kind != "阅读理解"
                        && !truthy(&quote["verified_options"]))
            {
                continue;
            }
            let (title, images) =
                recovered.unwrap_or_else(|| (s(&task["material"]).to_owned(), Vec::new()));
            found
                .entry((source["id"].as_i64(), title, images, mentioned.clone()))
                .or_insert_with(|| (task["reading_genre"].clone(), Vec::new()))
                .1
                .push(p["id"].clone());
            continue;
        }
        for t in items(&plan) {
            if !t.is_object() || review_kind(t) != "阅读理解" {
                continue;
            }
            let targets = named(&field(&t["targets"], ""))?;
            if targets.is_empty() && items(&plan).len() != 1
                || !targets.is_empty()
                    && [&asked, &own, &mentioned]
                        .iter()
                        .any(|ns| !ns.is_subset(&targets))
            {
                continue;
            }
            let ids = items(&context["catalog_ids"]);
            let Some(images) = items(&t["images"])
                .iter()
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| n.checked_sub(1))
                        .and_then(|n| ids.get(n as usize))
                        .and_then(|id| catalog.iter().rev().find(|p| p["id"] == *id))
                        .and_then(|p| p["image_number"].as_i64())
                })
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            if images.is_empty()
                || truthy(&task["images"])
                    && !items(&task["images"])
                        .iter()
                        .any(|n| n.as_i64().is_some_and(|i| images.contains(&i)))
            {
                continue;
            }
            found
                .entry((
                    source["id"].as_i64(),
                    s(&t["material"]).to_owned(),
                    images,
                    mentioned.clone(),
                ))
                .or_insert_with(|| (t["reading_genre"].clone(), Vec::new()))
                .1
                .push(p["id"].clone());
        }
    }
    if found.len() != 1 {
        return Ok(task.clone());
    }
    let ((id, material, images, ns), (saved, linked)) = found.pop_first().unwrap();
    let mut out = task.clone();
    out["type"] = "阅读理解".into();
    out["material"] = material.into();
    out["images"] = json!(images);
    out["reading_genre"] = field(&saved, s(&task["reading_genre"])).into();
    if asked.is_empty() {
        out["targets"] = targets(&ns).into();
    }
    out["quoted_reading"] = json!(id);
    out["quoted_messages"] = linked.into();
    Ok(out)
}

#[cfg(test)]
mod manual_photo_tests {
    use super::*;
    #[test]
    fn fs_ticket_012_exact_quote_recovers_owned_pages_without_an_old_plan() {
        let pic = |id: i64, number: i64, qid: i64, text: &str| json!({"id":id,"image_number":number,"question_id":qid,"kind":"image","text":text});
        let first = pic(
            10,
            1,
            5,
            "The volunteers worked together to restore coastal habitat for the birds.",
        );
        let second = pic(
            11,
            2,
            5,
            "17. What can volunteers learn from restoring coastal habitat?",
        );
        let foreign = pic(
            12,
            3,
            8,
            "17. What can volunteers learn from restoring coastal habitat?",
        );
        let request = json!({"id":41,"role":"student","kind":"text","student_text":"怎么找","quoted":{"source":"answer","exact":true,"question_id":5,"text":"第17题，你可以先从句子的主语入手。"}});
        let mut q = json!({"parts":[request],"history":[{"id":5,"parts":[first,second]}],"image_catalog":[first,second,foreign]});
        let t = json!({"type":"阅读理解","targets":"17","images":[]});
        assert_eq!(reading(&q, &t).unwrap()["images"], json!([1, 2]));
        let mut reversed = q.clone();
        let title_page = pic(12, 3, 5, "");
        reversed["image_catalog"] = json!([first, second, title_page]);
        reversed["history"][0]["parts"] = json!([first, second, title_page, {"id":15,"question_id":5,"role":"student","kind":"text","text":"想请教第17题"}]);
        assert_eq!(reading(&reversed, &t).unwrap()["images"], json!([1, 2, 3]));
        reversed["history"][0]["parts"][3]["text"] = "另一篇呢".into();
        assert_eq!(reading(&reversed, &t).unwrap()["images"], json!([1, 2]));
        q["parts"][0]["quoted"]["exact"] = false.into();
        assert_eq!(reading(&q, &t).unwrap()["images"], json!([]));
        q["parts"][0]["quoted"]["exact"] = true.into();
        let mut repeat = second.clone();
        repeat["id"] = 13.into();
        repeat["image_number"] = 4.into();
        q["history"][0]["parts"]
            .as_array_mut()
            .unwrap()
            .extend([json!({"kind":"text","text":"下一篇"}), repeat.clone()]);
        q["image_catalog"].as_array_mut().unwrap().push(repeat);
        assert_eq!(reading(&q, &t).unwrap()["images"], json!([]));

        let grammar = json!({"parts":[{"id":1,"kind":"text","role":"student","student_text":"这里还是不懂",
            "quoted":{"source":"answer","question_id":5,"text":"第17题，填which。","exact":true}}],
            "history":[{"id":5,"kind":"语法填空","status":"SENT"}],"image_catalog":[]});
        let task = json!({"type":"其他英语问题","targets":"17","images":[]});
        assert_eq!(reading(&grammar, &task).unwrap(), task);
        let mut unknown = grammar;
        unknown["history"][0]["kind"] = "".into();
        assert_eq!(reading(&unknown, &task).unwrap(), task);
    }
}
