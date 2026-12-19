//! Pages a student sends on after the words "explain this one". Ticket 912: a gap-fill, the words,
//! then a cloze and a grammar page. Only the first was explained, and the student came back an
//! hour later: "there are still two". Of 687 tickets with words three were like this.
use super::*;
use crate::{answer_flow::evidence::runs_on, intake_text::question_numbers};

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

/// Print to work on: not the answers to it, an answer sheet or an essay.
fn workable(page: &Value) -> bool {
    static KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"参考答案|答案[及与和]?解析|答案\s*[:：]\s*[A-Za-z]|解析\s*[:：]|【(?:答案|解析|详解)】|\d\s*[-—–~～]+\s*\d{1,2}\s*[:：]?\s*(?:[A-G]\s*){5}").unwrap());
    static GIVEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b\d{1,2}\s*[.．、]\s*[A-G]\s*[\u{4e00}-\u{9fff}【（(]").unwrap());
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]{2,}").unwrap());
    let text = s(&page["text"]);
    !KEY.is_match(text)
        && GIVEN.find_iter(text).count() < 3
        && WORD.find_iter(text).count() >= 40
        && !crate::worker::marking::writing_page(page)
}

/// The exercises to be worked through on a page; none for a passage whose questions are elsewhere.
fn exercises(q: &Value, page: &Value) -> Vec<&'static str> {
    if !workable(page) {
        return vec![];
    }
    // A handout on how to do gap-fills names them too, but has none to do.
    let blanks = crate::worker::marking::to_do(page);
    let mut kinds = kinds_of(q, page);
    kinds.retain(|k| if *k == "阅读理解" { stems(page) > 0 } else { blanks });
    kinds
}

/// The same print photographed again, closer or wider: most words of one stand on the other.
fn same_print(a: &Value, b: &Value) -> bool {
    static LONG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]{4,}").unwrap());
    let words = |page: &Value| LONG.find_iter(s(&page["text"])).map(|w| w.as_str().to_lowercase()).collect::<BTreeSet<_>>();
    let (a, b) = (words(a), words(b));
    let fewer = a.len().min(b.len());
    fewer >= 15 && a.intersection(&b).count() * 10 >= fewer * 6
}

/// Put a page into the task whose passage it goes on with, its questions among the targets.
fn join(task: &mut Value, page: &Value, number: i64) -> Result<(), String> {
    let mut images: BTreeSet<_> = items(&task["images"]).iter().filter_map(Value::as_i64).collect();
    images.insert(number);
    task["images"] = json!(images);
    let mut targets = question_numbers(s(&task["targets"])).map_err(|e| e.to_string())?;
    if !targets.is_empty() {
        let rows = photo::printed(s(&page["text"]));
        targets.extend(rows.iter().filter(|(_, r)| r.iter().any(|(kind, _)| *kind == "阅读理解")).filter_map(|(n, _)| u32::try_from(*n).ok()));
        task["targets"] = targets.iter().map(u32::to_string).collect::<Vec<_>>().join(",").into();
    }
    Ok(())
}

/// Tasks for the pages of questions a student sent after their last words, where the plan has
/// none for them. The words name no question and ask for no less than the pages, so each page
/// asks for itself; one that goes on with a planned passage joins its task. The rest of the plan
/// stays as it is.
pub(super) fn left_out(q: &Value, tasks: &mut Vec<Value>, coverage: &Value, words: &str) -> Result<(), String> {
    static LESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"只[讲看问要用]|除了|不用|不要|不需要|不必|别讲|先讲|就这|错|圈|划|勾|标|红笔|打叉|[这那]个?(?:[空句词段]|单词|短语)|第.{0,3}[空句词段题]|最后一|倒数|为什么|为啥|什么意思").unwrap()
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
        return Ok(());
    };
    // Words in front of all the pages are about all of them, and the planner read them so.
    if !sent[..last].iter().any(|p| p["kind"] == "image") || LESS.is_match(words) || !named(words)?.is_empty() {
        return Ok(());
    }
    let catalog = items(&q["image_catalog"]);
    // The same photo again, or another one of a page already in the plan.
    let shown = |page: &Value, planned: &BTreeSet<i64>| {
        catalog.iter().filter(|p| p["image_number"].as_i64().is_some_and(|n| planned.contains(&n))).any(|p| {
            p["id"] == page["crop_source_id"]
                || !s(&p["image_path"]).is_empty() && p["image_path"] == page["image_path"]
                || same_print(p, page)
        }) || items(coverage)
            .iter()
            .any(|c| c["image"] == page["image_number"] && ["重复", "重发"].iter().any(|word| s(&c["note"]).contains(word)))
    };
    // The same names tell the owner of a page, as they do when the plan is stored.
    let mut named_so = tasks.clone();
    passage_pages::attach(q, &mut named_so, &mut json!({"scope":"specific","coverage":coverage}));
    for part in sent[last..].iter().filter(|p| p["kind"] == "image") {
        let Some(page) = catalog.iter().find(|p| p["id"] == part["id"]) else {
            continue;
        };
        let planned: BTreeSet<i64> = selected(tasks).into_iter().collect();
        let Some(number) = page["image_number"].as_i64().filter(|n| !planned.contains(n)) else {
            continue;
        };
        if shown(page, &planned) {
            continue;
        }
        let mut kinds = exercises(q, page);
        let mut images = vec![number];
        // The last question of a passage may stand alone on its page.
        let alone = kinds.is_empty() && stems(page) > 0 && workable(page) && kinds_of(q, page).is_empty();
        if alone || kinds == ["阅读理解"] {
            let reads = |t: &Value, n: i64| t["type"] == "阅读理解" && items(&t["images"]).iter().any(|i| *i == n);
            let before = catalog.iter().find(|p| {
                p["image_number"] == number - 1 && p["question_id"] == q["id"] && p["role"] == "student"
                    && runs_on(s(&p["text"]), s(&page["text"]))
            });
            let owner = named_so.iter().position(|t| reads(t, number))
                .or_else(|| before.and_then(|_| tasks.iter().rposition(|t| reads(t, number - 1))));
            if let Some(i) = owner {
                join(&mut tasks[i], page, number)?;
                continue;
            }
            // The passage was sent after the words as well, and has no question of its own.
            if before.is_some_and(|p| stems(p) == 0) && !planned.contains(&(number - 1)) {
                images.insert(0, number - 1);
                kinds = vec!["阅读理解"];
            }
        }
        for kind in kinds {
            // A task that names no photo is given all of them.
            if tasks.iter().any(|t| t["type"] == kind && items(&t["images"]).is_empty()) {
                continue;
            }
            tasks.push(json!({"type":kind,"material":format!("图片{number}的{kind}"),"targets":"全部可见题","images":images,
                "focus":"学生说完话后接着发来的题图，按同样的要求讲这一篇；选项或题目没拍全的，讲能看到的，缺的请学生补。"}));
        }
    }
    Ok(())
}

#[test]
fn fs_ticket_127_pages_sent_after_the_request_are_explained_too() {
    let prose = "The road went on past the old mill and over the hill where the children used to play every summer after school was out. ".repeat(3);
    let market = "Farmers bring fresh vegetables before sunrise, shopkeepers unlock wooden doors, and travellers stop beside steaming kettles waiting for breakfast. ".repeat(3);
    let studio = "Young designers share paper models, borrow colourful fabric, record mistakes, invite neighbours, and finally display curious inventions downstairs. ".repeat(3);
    let pages = [
        format!("阅读下面短文，从短文后的选项中选出可以填入空白处的最佳选项。选项中有两项为多余选项。\n{prose} 36. ____\nA. Consider it.\nB. Appreciate it."),
        format!("第一节完形填空（共15小题）选出最佳选项，并在答题卡上将该项涂黑。\n{market}\n21. A. ran B. slept C. sang D. read\n22. A. old B. new C. red D. big"),
        format!("第二节 语法填空（共10小题）\n{studio} 36 ____ (build) a district.\n书面表达 写一则通知"),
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
    let bank = "A. The first one here\nB. The second one here\nC. The third one here\nD. The fourth one here";
    for parts in [
        vec![photo(1), words("老师讲下第36题"), photo(2)],
        vec![photo(1), words("只讲这道题"), photo(2)],
        vec![photo(1), words("圈出来的怎么做"), photo(2)],
        vec![photo(1), words("这个空怎么填"), photo(2)],
        vec![photo(1), photo(2), photo(3), ask()],
        vec![ask(), photo(1), photo(2)],
        // The rest of a passage, the answers, a sheet, an essay, the same photo, a closer one.
        vec![photo(1), ask(), text(2, &market)],
        vec![photo(1), ask(), text(2, &format!("阅读理解\n{market}"))],
        vec![photo(1), ask(), text(2, &format!("完形填空 参考答案\n{market}\n21. A. ran B. slept C. sang"))],
        vec![photo(1), ask(), text(2, &format!("答案与解析\n七选五 本文是一篇说明文。{market}\n36. E 37. F 38. ____"))],
        vec![photo(1), ask(), text(2, &format!("七选五 {market}\n36. E 根据空前可知\n37. F（总结）\n38. A 由后文可知 ____"))],
        vec![photo(1), ask(), text(2, &format!("语法填空怎么做\n先看词性，再看时态。{market}"))],
        // Another shot of the planned page, read a little differently, and a phrase asked about.
        vec![photo(1), ask(), text(2, &pages[0].replace("summer", "surnmer").replace("Consider", "Cons1der"))],
        vec![photo(1), words("老师这个短语怎么用"), photo(2)],
        vec![photo(1), ask(), text(2, "完形填空\n21. A 22. B 23. C 24. D")],
        vec![photo(1), ask(), text(2, &format!("第二节 读后续写 阅读下面材料，续写两段\n{prose}"))],
        vec![photo(1), ask(), again],
        vec![photo(1), ask(), closer],
    ] {
        assert_eq!(plan(parts.clone()), three[..1], "{parts:?}");
    }
    // Two shots of a page sent after the words are one exercise too.
    let twice = vec![photo(1), ask(), photo(2), text(3, &pages[1].replace("breakfast", "breokfast"))];
    assert_eq!(plan(twice), three[..2]);

    // A page of reading joins the passage it goes on with, its questions among the targets.
    let reading = |targets: &str, images: Value, kind: &str, parts: Vec<Value>| {
        let first = json!({"needs_answer":true,"type":kind,"targets":targets,"scope":"specific","source_question_ids":[1],
            "tasks":[{"type":kind,"material":"Farmers","targets":targets,"images":images,"focus":"讲下这篇"}]});
        let none = json!({});
        let plan = Planner::classify_catalog(&ticket(parts), &PlanningOrder::default(), &none, &none, None, |_, _, _| Ok(first.to_string())).unwrap();
        items(&plan["tasks"]).iter().map(|t| format!("{}{}{}", s(&t["type"]), t["images"], s(&t["targets"]))).collect::<Vec<_>>()
    };
    let stem = |n: u32| format!("{n}. What can we learn about the third person?\n{bank}\n");
    let questions = format!("高二英语 第4页\n{}{}", stem(28), stem(29));
    let sent = |before: &str, after: &str| vec![text(1, before), words("老师讲下这篇"), text(2, after)];
    let open = format!("{}C\n{market}", stem(27));
    assert_eq!(reading("全部", json!([1]), "阅读理解", sent(&format!("C\n{market}"), &questions)), ["阅读理解[1,2]全部"]);
    assert_eq!(reading("27", json!([1]), "阅读理解", sent(&open, &format!("{studio}\n{}", stem(28)))), ["阅读理解[1,2]27,28"]);
    // One with a heading and a passage of its own is another exercise.
    let own = format!("D\n{studio}\n{}{}", stem(32), stem(33));
    assert_eq!(reading("全部", json!([1]), "阅读理解", sent(&open, &own)), ["阅读理解[1]全部", "阅读理解[2]全部可见题"]);
    // The passage itself came after the words: it goes along with its questions.
    let mut parts = vec![photo(1), words("老师讲下这些"), text(2, &format!("C\n{market}"))];
    parts.push(text(3, &questions));
    assert_eq!(reading("全部", json!([1]), "七选五", parts), ["七选五[1]全部", "阅读理解[2,3]全部可见题"]);
    // A task without photos is given all of them, and a question about method is no request for a page.
    assert_eq!(reading("全部", json!([]), "完形填空", vec![photo(1), ask(), photo(2)]), ["完形填空[]全部"]);
    assert_eq!(reading("全部", json!([1]), "客观题方法", vec![photo(1), words("老师，瞻前顾后怎么用呀"), photo(2)]).len(), 1);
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
