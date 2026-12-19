//! Pages a student sends on after the words "explain this one". Ticket 912: a gap-fill, the words,
//! then a cloze and a grammar page. Only the first was explained, and the student came back an
//! hour later: "there are still two". Of 687 tickets with words three were like this.
use super::*;

const KINDS: [&str; 4] = ["完形填空", "语法填空", "七选五", "阅读理解"];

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
    if found.is_empty() && stems(page) >= 2 {
        found.insert("阅读理解");
    }
    found.into_iter().collect()
}

fn stems(page: &Value) -> usize {
    photo::printed(s(&page["text"])).values().flatten().filter(|(kind, _)| *kind == "阅读理解").count()
}

/// A page to be worked through: not the answers to one, an answer sheet, an essay, or a passage
/// whose questions are elsewhere.
fn exercises(q: &Value, page: &Value) -> Vec<&'static str> {
    static KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"参考答案|答案解析|【答案】|【解析】").unwrap());
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]{2,}").unwrap());
    let text = s(&page["text"]);
    if KEY.is_match(text) || WORD.find_iter(text).count() < 40 || crate::worker::marking::writing_page(page) {
        return vec![];
    }
    let mut kinds = kinds_of(q, page);
    kinds.retain(|k| *k != "阅读理解" || stems(page) > 0);
    kinds
}

/// Tasks for the pages of questions a student sent after their last words, where the plan has
/// none for them. The words name no question and ask for no less than the pages, so each page
/// asks for itself. The rest of the plan stays as it is.
pub(super) fn left_out(q: &Value, tasks: &[Value], words: &str) -> Result<Vec<Value>, String> {
    static LESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"只[讲看问要用]|除了|不用|不要|不需要|不必|别讲|先讲|就这|错|圈|划|勾|标|红笔|打叉|[这那]个?[空句词段]|第.{0,3}[空句词段题]|最后一|倒数|为什么|为啥|什么意思").unwrap()
    });
    let sent: Vec<_> = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] == "student" && p["question_id"] == q["id"])
        .collect();
    // "Thank you" behind the photos is not what they were sent for.
    let Some(last) = sent
        .iter()
        .rposition(|p| p["kind"] == "text" && !crate::intake_text::bare_ack(own(p)))
    else {
        return Ok(vec![]);
    };
    // Words in front of all the pages are about all of them, and the planner read them so.
    if !sent[..last].iter().any(|p| p["kind"] == "image") || LESS.is_match(words) || !named(words)?.is_empty() {
        return Ok(vec![]);
    }
    let planned = selected(tasks);
    let catalog = items(&q["image_catalog"]);
    // The same photo again, or a closer one of a planned page.
    let shown = |page: &Value| {
        catalog.iter().filter(|p| p["image_number"].as_i64().is_some_and(|n| planned.contains(&n))).any(|p| {
            p["id"] == page["crop_source_id"] || !s(&p["image_path"]).is_empty() && p["image_path"] == page["image_path"]
        })
    };
    let mut added = vec![];
    for part in sent[last..].iter().filter(|p| p["kind"] == "image") {
        let Some(page) = catalog.iter().find(|p| p["id"] == part["id"]) else {
            continue;
        };
        let Some(number) = page["image_number"].as_i64().filter(|n| !planned.contains(n)) else {
            continue;
        };
        if shown(page) {
            continue;
        }
        for kind in exercises(q, page) {
            added.push(json!({"type":kind,"material":format!("图片{number}的{kind}"),"targets":"全部可见题","images":[number],
                "focus":"学生说完话后接着发来的题图，按同样的要求讲这一篇；选项或题目没拍全的，讲能看到的，缺的请学生补。"}));
        }
    }
    Ok(added)
}

#[test]
fn fs_ticket_127_pages_sent_after_the_request_are_explained_too() {
    let prose = "The road went on past the old mill and over the hill where the children used to play every summer after school was out. ".repeat(3);
    let pages = [
        format!("阅读下面短文，从短文后的选项中选出可以填入空白处的最佳选项。选项中有两项为多余选项。\n{prose} 36. ____\nA. Consider it.\nB. Appreciate it."),
        format!("第一节完形填空（共15小题）选出最佳选项，并在答题卡上将该项涂黑。\n{prose}\n21. A. ran B. slept C. sang D. read\n22. A. old B. new C. red D. big"),
        format!("第二节 语法填空（共10小题）\n{prose} 36 ____ (build) a district.\n书面表达 写一则通知"),
    ];
    let photo = |i: usize| json!({"id":10+i,"question_id":1,"kind":"image","role":"student","image_number":i,"text":pages[i-1],"image_path":format!("{i}.jpg")});
    let words = |text: &str| json!({"id":50,"question_id":1,"kind":"text","role":"student","text":text});
    let ticket = |parts: Vec<Value>| {
        let catalog: Vec<_> = parts.iter().filter(|p| p["kind"] == "image").cloned().collect();
        json!({"id":1,"group_name":"合成群","student":"甲","parts":parts,"image_catalog":catalog,"history":[]})
    };
    let first = json!({"needs_answer":true,"type":"七选五","targets":"全部","scope":"specific","source_question_ids":[1],
        "tasks":[{"type":"七选五","material":"Modern life","targets":"全部","images":[1],"focus":"讲下这道题"}]});
    let plan = |parts: Vec<Value>| {
        let none = json!({});
        let mut calls = 0;
        let plan = Planner::classify_catalog(&ticket(parts), &PlanningOrder::default(), &none, &none, None, |_, _, _| {
            calls += 1;
            Ok(first.to_string())
        })
        .unwrap();
        assert_eq!((calls, &plan["context_plan"]["scope"]), (1, &json!("specific")));
        items(&plan["tasks"]).iter().map(|t| (s(&t["type"]).to_owned(), t["images"][0].as_i64().unwrap())).collect::<Vec<_>>()
    };
    let three = [("七选五", 1), ("完形填空", 2), ("语法填空", 3)].map(|(kind, n)| (kind.to_owned(), n));
    let ask = || words("老师讲下这道题");
    assert_eq!(plan(vec![photo(1), ask(), photo(2), photo(3)]), three);
    assert_eq!(plan(vec![photo(1), ask(), photo(2), photo(3), json!({"id":51,"question_id":1,"kind":"text","role":"student","text":"谢谢老师"})]), three);
    // Words that name a question or ask for less, and pages sent before the words, stay as planned.
    let text = |i: usize, text: &str| {
        let mut page = photo(i);
        page["text"] = text.into();
        page
    };
    let mut again = photo(2);
    again["image_path"] = "1.jpg".into();
    let mut closer = photo(2);
    closer["crop_source_id"] = 11.into();
    for parts in [
        vec![photo(1), words("老师讲下第36题"), photo(2)],
        vec![photo(1), words("只讲这道题"), photo(2)],
        vec![photo(1), words("圈出来的怎么做"), photo(2)],
        vec![photo(1), words("这个空怎么填"), photo(2)],
        vec![photo(1), photo(2), photo(3), ask()],
        vec![ask(), photo(1), photo(2)],
        // The rest of a passage, the answers, a sheet, an essay, the same photo, a closer one.
        vec![photo(1), ask(), text(2, &prose)],
        vec![photo(1), ask(), text(2, &format!("阅读理解\n{prose}"))],
        vec![photo(1), ask(), text(2, &format!("完形填空 参考答案\n{prose}"))],
        vec![photo(1), ask(), text(2, "完形填空\n21. A 22. B 23. C 24. D")],
        vec![photo(1), ask(), text(2, &format!("第二节 读后续写 阅读下面材料，续写两段\n{prose}"))],
        vec![photo(1), ask(), again],
        vec![photo(1), ask(), closer],
    ] {
        assert_eq!(plan(parts.clone()), three[..1], "{parts:?}");
    }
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
