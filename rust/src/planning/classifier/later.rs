//! Pages a student sends on after the words "explain this one". Ticket 912: a gap-fill, the words,
//! then a cloze and a grammar page. Only the first was explained, and the student came back an
//! hour later: "there are still two". Of 687 tickets with words three were like this.
use super::*;
use crate::{brain::front, intake_text::question_numbers};

const KINDS: [&str; 4] = ["完形填空", "语法填空", "七选五", "阅读理解"];

const ASK: &str = include_str!("../../../resources/later_pages.txt");
/// How a plan marks questions that are on no photo (classify.txt).
const MISSING: &str = "【缺题目页：";

/// The exercises on a page: what it is headed, or else what the grading found on it.
pub(super) fn kinds_of(q: &Value, page: &Value) -> Vec<&'static str> {
    let text = s(&page["text"]);
    let mut found: BTreeSet<&str> = KINDS.into_iter().filter(|k| text.contains(k)).collect();
    if text.contains("两项为多余选项") {
        found.insert("七选五");
    }
    if found.is_empty() {
        found = items(&q["grading"]["images"])
            .iter()
            .filter(|r| r["message_id"] == page["id"])
            .flat_map(|r| items(&r["materials"]))
            .filter_map(|m| KINDS.into_iter().find(|k| m["type"] == *k))
            .collect();
    }
    if found.is_empty() && !text.contains("听力") && !text.contains("听下面") && stems(page) >= 2 {
        found.insert("阅读理解");
    }
    found.into_iter().collect()
}

fn stems(page: &Value) -> usize {
    photo::printed(s(&page["text"])).values().flatten().filter(|(kind, _)| *kind == "阅读理解").count()
}

/// The pages a student sent after their last words that the plan has no use for. Only where the
/// words name no question and ask for no less than the pages: the planner read the others so.
fn unused(q: &Value, tasks: &[Value], spilled: &BTreeSet<i64>, words: &str) -> Result<Vec<i64>, String> {
    static THANKS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[\s\p{P}]*(?:那就?|就)?(?:麻烦|拜托|劳烦|有劳|辛苦)(?:老师|您|你)*(?:了|啦)*[\s\p{P}\p{S}]*$").unwrap()
    });
    static LESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"只[讲看问要用]|除了|不用|不要|不需要|不必|别讲|先讲|就这|错|圈|划|勾|标|红笔|打叉|[这那]个?(?:[空句词段]|单词|短语)|第.{0,3}[空句词段题]|最后一|倒数|为什么|为啥|什么意思").unwrap()
    });
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]{2,}").unwrap());
    let sent: Vec<_> = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] == "student" && p["question_id"] == q["id"])
        .collect();
    // "Thank you" behind the photos is not what they were sent for.
    let thanks = |p: &Value| crate::intake_text::bare_ack(own(p)) || THANKS.is_match(own(p));
    let Some(last) = sent
        .iter()
        .rposition(|p| p["kind"] == "text" && !thanks(p))
    else {
        return Ok(vec![]);
    };
    // Words in front of all the pages are about all of them, and the planner read them so.
    if !sent[..last].iter().any(|p| p["kind"] == "image") || LESS.is_match(words) || !named(words)?.is_empty() {
        return Ok(vec![]);
    }
    let mut planned = selected(tasks);
    // A page taken for the last option of a gap-fill has not been looked at for the rest of it.
    planned.retain(|n| !spilled.contains(n));
    // A task that names no photo is given all of them.
    if planned.is_empty() {
        return Ok(vec![]);
    }
    let catalog = items(&q["image_catalog"]);
    let used: Vec<_> =
        catalog.iter().filter(|p| p["image_number"].as_i64().is_some_and(|n| planned.contains(&n))).collect();
    Ok(sent[last..]
        .iter()
        .filter(|p| p["kind"] == "image")
        .filter_map(|part| catalog.iter().find(|p| p["id"] == part["id"]))
        .filter(|page| {
            WORD.find_iter(s(&page["text"])).count() >= 40
                && !crate::worker::marking::writing_page(page)
                // The same photo again, or a closer one of a planned page.
                && !used.iter().any(|p| {
                    p["id"] == page["crop_source_id"]
                        || !s(&p["image_path"]).is_empty() && p["image_path"] == page["image_path"]
                })
        })
        .filter_map(|page| page["image_number"].as_i64().filter(|n| !planned.contains(n)))
        .collect())
}

/// Give a task more pages, and the questions on them where it goes by numbers.
fn widen(task: &mut Value, images: &BTreeSet<i64>, numbers: &BTreeSet<u32>) {
    let all: BTreeSet<_> = items(&task["images"]).iter().filter_map(Value::as_i64).chain(images.iter().copied()).collect();
    task["images"] = json!(all);
    // "All of it" covers the new questions as well.
    let targets = s(&task["targets"]);
    let mut own = question_numbers(targets).unwrap_or_default();
    if !own.is_empty() && !targets.contains("全部") {
        own.extend(numbers);
        task["targets"] = if numbers.is_empty() { "全部可见题".into() } else { write(&own).into() };
    }
}

fn write(numbers: &BTreeSet<u32>) -> String {
    numbers.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

/// The first plan may have called the questions missing that stand on the page joined now.
fn no_longer_missing(task: &mut Value, pages: &[&Value]) {
    let Some((before, rest)) = s(&task["focus"]).split_once(MISSING) else { return };
    let Some((scope, after)) = rest.split_once('】') else { return };
    let found: BTreeSet<u32> = pages
        .iter()
        .flat_map(|p| photo::printed(s(&p["text"])).into_keys())
        .filter_map(|n| u32::try_from(n).ok())
        .collect();
    let missing = named(scope).unwrap_or_default();
    let left: BTreeSet<_> = missing.difference(&found).copied().collect();
    if found.is_empty() || left.len() == missing.len() && !missing.is_empty() {
        return;
    }
    let mark = if left.is_empty() { String::new() } else { format!("{MISSING}{}】", write(&left)) };
    task["focus"] = format!("{before}{mark}{after}").into();
}

/// The same exercise listed twice: under one title, or on a shared page with the same questions.
/// A page may end one reading passage and start the next, so there only the numbers tell.
fn same_exercise(task: &Value, kind: &str, title: &str, images: &BTreeSet<i64>, numbers: &BTreeSet<u32>) -> bool {
    let own = question_numbers(s(&task["targets"])).unwrap_or_default();
    task["type"] == kind
        && (!title.is_empty() && s(&task["material"]).trim() == title
            || items(&task["images"]).iter().filter_map(Value::as_i64).any(|n| images.contains(&n))
                && (!own.is_disjoint(numbers) || kind != "阅读理解" && (own.is_empty() || numbers.is_empty())))
}

/// What the planner made of those pages, as changes to the plan. Nothing it was not asked about,
/// and nothing at all from an answer that leaves a page out.
fn settle(reply: &Value, tasks: &[Value], pages: &[i64], catalog: &[Value]) -> Option<(Vec<Value>, Vec<Value>)> {
    let images = |row: &Value| -> Option<BTreeSet<i64>> {
        items(&row["images"]).iter().map(|n| n.as_i64().filter(|n| *n > 0)).collect()
    };
    let numbers = |row: &Value| match row["numbers"].as_array() {
        Some(list) => list.iter().filter_map(Value::as_u64).filter_map(|n| u32::try_from(n).ok()).collect(),
        None => question_numbers(s(&row["numbers"])).unwrap_or_default(),
    };
    let planned = selected(tasks);
    let mut plan = tasks.to_vec();
    let (mut told, mut notes) = (BTreeSet::new(), vec![]);
    let note = |n: &i64, why: &str| json!({"image":n,"materials":[],"note":format!("学生说完话后发来，未讲：{}", front(why.trim(), 60))});
    for row in items(&reply["join"]) {
        let task = plan.get_mut(row["task"].as_u64()?.checked_sub(1)? as usize)?;
        let own: BTreeSet<_> = items(&task["images"]).iter().filter_map(Value::as_i64).collect();
        let mut new = images(row)?;
        // The pages the task has already are named along with the new one.
        new.retain(|n| pages.contains(n) || !own.contains(n));
        if new.is_empty() || !new.iter().all(|n| pages.contains(n)) {
            return None;
        }
        widen(task, &new, &numbers(row));
        let joined: Vec<_> =
            catalog.iter().filter(|p| p["image_number"].as_i64().is_some_and(|n| new.contains(&n))).collect();
        no_longer_missing(task, &joined);
        told.extend(new);
    }
    for row in items(&reply["add"]) {
        let new = images(row)?;
        if !new.iter().any(|n| pages.contains(n)) || !new.iter().all(|n| pages.contains(n) || planned.contains(n)) {
            return None;
        }
        let asked = new.iter().copied().filter(|n| pages.contains(n));
        // An essay task or a listening part on the page is planned elsewhere, or not at all.
        let Some(kind) = KINDS.into_iter().chain(["其他英语问题"]).find(|k| row["type"] == *k) else {
            notes.extend(asked.clone().filter(|n| !told.contains(n)).map(|n| note(&n, s(&row["type"]))));
            told.extend(asked);
            continue;
        };
        told.extend(asked);
        let title = front(s(&row["material"]).trim(), 120);
        // One set of blanks is one exercise: listed by number, the blanks whose options are on no
        // photo were left out. Only reading may have two passages on a page.
        let numbers = if matches!(kind, "完形填空" | "七选五" | "语法填空") { BTreeSet::new() } else { numbers(row) };
        if let Some(task) = plan.iter_mut().find(|t| same_exercise(t, kind, title, &new, &numbers)) {
            widen(task, &new, &numbers);
            continue;
        }
        let targets = if numbers.is_empty() { "全部可见题".to_owned() } else { write(&numbers) };
        let material = match title {
            "" => format!("图片{}的{kind}", new.iter().map(i64::to_string).collect::<Vec<_>>().join("、")),
            title => title.to_owned(),
        };
        plan.push(json!({"type":kind,"material":material,"targets":targets,"images":new,
            "focus":"学生说完话后接着发来的题图，按同样的要求讲这一篇；选项或题目没拍全的，讲能看到的，缺的请学生补。"}));
    }
    for row in items(&reply["skip"]) {
        if let Some(n) = row["image"].as_i64().filter(|n| pages.contains(n) && !told.contains(n)) {
            let mut left = note(&n, s(&row["why"]));
            // Not to be put back for a name it shares with a task.
            left["skipped"] = true.into();
            notes.push(left);
            told.insert(n);
        }
    }
    pages.iter().all(|n| told.contains(n)).then_some((plan, notes))
}

/// Ask the planner once more about pages of print the student sent after their last words and the
/// plan leaves out. What a page is takes reading it: the rest of a passage, its options, another
/// exercise, both, the answers, a listening page, a handout. Rules for that were wrong in eleven
/// ways (AA-208). Without a usable answer the plan stays as it is. `spilled` are pages the plan
/// has only for an option printed on them. Returns whether the plan calls no question missing any
/// more, now that a page has joined it.
pub(super) fn left_out(
    q: &Value,
    tasks: &mut Vec<Value>,
    coverage: &mut Value,
    spilled: &BTreeSet<i64>,
    words: &str,
    ask: impl FnOnce(String) -> Result<String, String>,
) -> Result<bool, String> {
    let pages = unused(q, tasks, spilled, words)?;
    if pages.is_empty() {
        return Ok(false);
    }
    let missing = |tasks: &[Value]| tasks.iter().any(|t| s(&t["focus"]).contains(MISSING));
    let before = missing(tasks);
    let list = |numbers: &[i64]| numbers.iter().map(i64::to_string).collect::<Vec<_>>().join("、");
    let now = tasks.iter().enumerate().map(|(i, t)| {
        let images = items(&t["images"]).iter().filter_map(Value::as_i64).collect::<Vec<_>>();
        format!("{}. {}《{}》，图片{}，{}", i + 1, s(&t["type"]), front(s(&t["material"]).trim(), 80), list(&images), s(&t["targets"]))
    });
    let prompt = ASK.replace("{pages}", &format!("图片{}", list(&pages))).replace("{tasks}", &now.collect::<Vec<_>>().join("\n"));
    let reply = ask(prompt).unwrap_or_default();
    let reply: Value = reply
        .find('{')
        .zip(reply.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str(reply.get(a..=b)?).ok())
        .unwrap_or_default();
    let mut notes = items(coverage).to_vec();
    match settle(&reply, tasks, &pages, items(&q["image_catalog"])) {
        Some((plan, left)) => {
            *tasks = plan;
            notes.extend(left);
        }
        None => notes.extend(pages.iter().map(|n| json!({"image":n,"materials":[],"note":"学生说完话后发来，没有判断出怎么讲，按原来的规划"}))),
    }
    *coverage = notes.into();
    Ok(before && !missing(tasks))
}

#[test]
fn fs_ticket_127_pages_sent_after_the_request_are_explained_too() {
    let text = "The road went on past the old mill and over the hill where the children used to play every summer after school was out. ".repeat(3);
    let rows = "38. A. ran B. slept C. sang D. read\n39. A. old B. new C. red D. big\n40. A. up B. down C. in D. out\n";
    let photo = |i: usize| json!({"id":10+i,"question_id":1,"kind":"image","role":"student","image_number":i,"text":text,"image_path":format!("{i}.jpg")});
    let words = |text: &str| json!({"id":50,"question_id":1,"kind":"text","role":"student","text":text});
    let first = |targets: &str, images: Value| json!({"needs_answer":true,"type":"七选五","targets":targets,"scope":"specific","source_question_ids":[1],
        "tasks":[{"type":"七选五","material":"Modern life","targets":targets,"images":images,"focus":"讲下这道题"}]});
    let plan = |parts: Vec<Value>, first: Value, reply: Result<&str, &str>| {
        let catalog: Vec<_> = parts.iter().filter(|p| p["kind"] == "image").cloned().collect();
        let q = json!({"id":1,"group_name":"合成群","student":"甲","parts":parts,"image_catalog":catalog,"history":[]});
        let none = json!({});
        let mut asked = String::new();
        let plan = Planner::classify_catalog(&q, &PlanningOrder::default(), &none, &none, None, |messages, _, purpose| {
            if purpose.is_none() {
                return Ok(first.to_string());
            }
            assert_eq!((purpose, messages.len()), (Some("later_pages"), 4));
            asked = s(&messages[3]["content"]).to_owned();
            reply.map(str::to_owned).map_err(str::to_owned)
        })
        .unwrap();
        assert_eq!(plan["context_plan"]["scope"], "specific");
        let tasks = items(&plan["tasks"]).iter().map(|t| format!("{}{}{}", s(&t["type"]), t["images"], s(&t["targets"])));
        (tasks.collect::<Vec<_>>(), asked, plan["context_plan"]["coverage"].to_string(), plan["context_missing"].clone())
    };
    let ask = || words("老师讲下这道题");
    let three = || vec![photo(1), ask(), photo(2), photo(3)];
    let all = || first("全部", json!([1]));

    // Ticket 912: each page is an exercise of its own.
    let reply = r#"{"join":[],"add":[{"type":"完形填空","material":"As summer","images":[2],"numbers":"全部可见题"},{"type":"语法填空","images":[3],"numbers":"56-58"}]}"#;
    let (tasks, asked, ..) = plan(three(), all(), Ok(reply));
    assert_eq!(tasks, ["七选五[1]全部", "完形填空[2]全部可见题", "语法填空[3]全部可见题"]);
    assert!(asked.contains("图片2、3") && asked.contains("1. 七选五《Modern life》，图片1，全部"), "{asked}");
    for courtesy in ["谢谢老师", "麻烦老师了", "那就拜托您啦～"] {
        let mut thanks = three();
        thanks.push(json!({"id":51,"question_id":1,"kind":"text","role":"student","text":courtesy}));
        assert_eq!(plan(thanks, all(), Ok(reply)).0.len(), 3, "{courtesy}");
    }

    // The rest of the planned passage, with a new exercise below it; the answers are left alone.
    let reply = r#"好的 {"join":[{"task":1,"images":[2],"numbers":"38-40"}],"add":[{"type":"阅读理解","images":[2],"numbers":"41"}],"skip":[{"image":3,"why":"参考答案"}]}"#;
    let (tasks, _, coverage, _) = plan(three(), first("36,37", json!([1])), Ok(reply));
    assert_eq!(tasks, ["七选五[1,2]36,37,38,39,40", "阅读理解[2]41"]);
    assert!(coverage.contains("未讲：参考答案"), "{coverage}");
    assert_eq!(plan(three(), all(), Ok(reply)).0[0], "七选五[1,2]全部");

    // The task's own page named along, numbers as a list, or none that can be read.
    let join = |row: &str| format!(r#"{{"join":[{{"task":1,{row}}}],"add":[{{"type":"语法填空","images":[3],"numbers":"56"}}]}}"#);
    for (row, targets) in [
        (r#""images":[1,2],"numbers":"38-40""#, "36,37,38,39,40"),
        (r#""images":[2],"numbers":[38,39]"#, "36,37,38,39"),
        (r#""images":[2],"numbers":"全部可见题""#, "全部可见题"),
        (r#""images":[2]"#, "全部可见题"),
    ] {
        let want = [format!("七选五[1,2]{targets}"), "语法填空[3]全部可见题".to_owned()];
        assert_eq!(plan(three(), first("36,37", json!([1])), Ok(&join(row))).0, want, "{row}");
    }
    // One exercise listed page by page, or again after its page has joined, is explained once. Two
    // passages that share a page stay two.
    for (reply, want) in [
        (r#"{"add":[{"type":"完形填空","material":"As summer","images":[2],"numbers":"41-43"},{"type":"完形填空","material":"As summer","images":[3],"numbers":"41-44"}]}"#,
            vec!["七选五[1]36,37", "完形填空[2,3]全部可见题"]),
        (r#"{"join":[{"task":1,"images":[2],"numbers":"38"}],"add":[{"type":"七选五","material":"再来一遍","images":[1,2],"numbers":"36-38"}],"skip":[{"image":3}]}"#,
            vec!["七选五[1,2]全部可见题"]),
        (r#"{"add":[{"type":"阅读理解","material":"B","images":[2],"numbers":"24-25"},{"type":"阅读理解","material":"C","images":[2,3],"numbers":"28-29"}]}"#,
            vec!["七选五[1]36,37", "阅读理解[2]24,25", "阅读理解[2,3]28,29"]),
    ] {
        assert_eq!(plan(three(), first("36,37", json!([1])), Ok(reply)).0, want);
    }
    // Other kinds of exercise are explained too.
    let reply = r#"{"add":[{"type":"其他英语问题","material":"单项选择","images":[2],"numbers":"1-2"}],"skip":[{"image":3,"why":"听力"}]}"#;
    assert_eq!(plan(three(), all(), Ok(reply)).0[1], "其他英语问题[2]1,2");
    // The first plan called questions missing that stand on the page joined now.
    let mut lacking = first("36-40", json!([1]));
    lacking["context_missing"] = true.into();
    let mut parts = vec![photo(1), ask(), photo(2)];
    parts[2]["text"] = format!("{text}\n{rows}").into();
    for (scope, missing) in [("38-40", false), ("本篇", false), ("38-41", true)] {
        lacking["tasks"][0]["focus"] = format!("【缺题目页：{scope}】讲下这道题").into();
        let (tasks, _, _, still) = plan(parts.clone(), lacking.clone(), Ok(r#"{"join":[{"task":1,"images":[2],"numbers":"38-41"}]}"#));
        assert_eq!((tasks[0].starts_with("七选五[1,2]"), still), (true, json!(missing)), "{scope}");
    }
    // A page that is in the plan for its one spilled option is looked at for the rest of it.
    let bank = "A. Take it slow.\nB. Keep a list.\nC. Ask a friend.\nD. Go outside.\nE. Start again.\nF. Read it twice.";
    let mut parts = three();
    parts[0]["text"] = format!("{text}\n{bank}").into();
    parts[2]["text"] = format!("G. People come together.\n{text}\n{rows}").into();
    let reply = r#"{"add":[{"type":"完形填空","images":[2],"numbers":"38-40"}],"skip":[{"image":3,"why":"听力"}]}"#;
    let (tasks, asked, ..) = plan(parts, all(), Ok(reply));
    assert!(asked.contains("图片2、3"), "{asked}");
    assert_eq!(tasks, ["七选五[1,2]全部", "完形填空[2]全部可见题"]);
    // An essay task below the exercise takes nothing from it.
    let reply = r#"{"add":[{"type":"完形填空","images":[2],"numbers":"41-43"},{"type":"应用文","images":[3],"numbers":"全部"}]}"#;
    assert_eq!(plan(three(), all(), Ok(reply)).0, ["七选五[1]全部", "完形填空[2]全部可见题"]);

    // An answer that cannot be used changes nothing.
    for reply in [
        Err("HTTP_500"),
        Ok("看不出来"),
        Ok(r#"{"add":[{"type":"完形填空","images":[2]}]}"#),
        Ok(r#"{"join":[{"task":2,"images":[2,3]}]}"#),
        Ok(r#"{"join":[{"task":0,"images":[2,3]}]}"#),
        Ok(r#"{"join":[{"task":1,"images":[2,7]}],"skip":[{"image":3}]}"#),
        Ok(r#"{"add":[{"type":"听力","images":[2]}]}"#),
        Ok(r#"{"add":[{"type":"完形填空","images":[1]}],"skip":[{"image":2},{"image":3}]}"#),
        Ok(r#"{"add":[{"type":"完形填空","images":[2,9]}],"skip":[{"image":3}]}"#),
    ] {
        let (tasks, asked, coverage, _) = plan(three(), all(), reply);
        assert_eq!(tasks, ["七选五[1]全部"], "{reply:?}");
        assert!(!asked.is_empty() && coverage.contains("按原来的规划"), "{reply:?}");
    }

    // Words that name a question or ask for less, pages in front of the words, the same photo, a
    // closer one, an essay, a page hardly read: the planner is not asked again.
    let change = |key: &str, value: Value| {
        let mut page = photo(2);
        page[key] = value;
        page
    };
    for parts in [
        vec![photo(1), words("老师讲下第36题"), photo(2)],
        vec![photo(1), words("只讲这道题"), photo(2)],
        vec![photo(1), words("圈出来的怎么做"), photo(2)],
        vec![photo(1), words("这个空怎么填"), photo(2)],
        vec![photo(1), words("老师这个短语怎么用"), photo(2)],
        vec![photo(1), photo(2), photo(3), ask()],
        vec![ask(), photo(1), photo(2)],
        vec![photo(1), ask(), change("image_path", "1.jpg".into())],
        vec![photo(1), ask(), change("crop_source_id", 11.into())],
        vec![photo(1), ask(), change("text", format!("第二节 读后续写 阅读下面材料，续写两段\n{text}").into())],
        vec![photo(1), ask(), change("text", "21. A 22. B 23. C 24. D".into())],
    ] {
        let (tasks, asked, ..) = plan(parts.clone(), all(), Err("not to be asked"));
        assert_eq!((tasks.len(), asked.as_str()), (1, ""), "{parts:?}");
    }
    let mut method = all();
    method["type"] = "客观题方法".into();
    method["tasks"][0]["type"] = "客观题方法".into();
    assert_eq!(plan(vec![photo(1), words("老师，瞻前顾后怎么用呀"), photo(2)], method, Err("not to be asked")).1, "");
}

/// A listening page has questions like a reading one, but nothing to read.
#[test]
fn fs_ticket_129_a_listening_page_is_no_reading() {
    let stems = "1. What will the man probably do next?\nA. Call a taxi.\n2. Where does the conversation take place?\nA. At home.\n";
    let page = |head: &str| json!({"id":1,"text":format!("{head}\n{stems}")});
    assert_eq!(kinds_of(&json!({}), &page("")), ["阅读理解"]);
    assert!(kinds_of(&json!({}), &page("第一部分 听力（共两节）")).is_empty());
    assert!(kinds_of(&json!({}), &page("听下面5段对话")).is_empty());
}

/// A paper without listening numbers its cloze 21 to 35 and its grammar 36 to 45. Planned from
/// their pages, they were taken for reading, gap-fill and cloze by those numbers.
#[test]
fn fs_ticket_128_exercises_planned_from_their_pages_keep_their_kind() {
    let task = |kind: &str, targets: &str, material: &str| json!({"type":kind,"targets":targets,"material":material,"images":[1],"focus":""});
    let tasks = [task("完形填空", "21-35", "As summer arrives"), task("语法填空", "36-45", "The studio")];
    assert_eq!(place_numbers(&tasks, &BTreeSet::new(), &[1, 2]).unwrap(), tasks);
    // Without a passage to go by the number still tells the section.
    let bare = [task("完形填空", "41-55", ""), task("语法填空", "36", "")];
    assert!(place_numbers(&bare, &BTreeSet::new(), &[1]).unwrap().iter().any(|t| t["type"] == "七选五"));
}
