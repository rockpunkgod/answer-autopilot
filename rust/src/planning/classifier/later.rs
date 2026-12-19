//! Pages a student sends on after the words "explain this one". Ticket 912: a gap-fill, the words,
//! then a cloze and a grammar page. Only the first was explained, and the student came back an
//! hour later: "there are still two". Of 687 tickets with words three were like this.
use super::*;

/// Whether the plan leaves out a page of questions the student sent after their last words. The
/// words name no question and ask for nothing less than the pages, so each page asks for itself.
pub(super) fn left_out(q: &Value, tasks: &Value, words: &str) -> Result<bool, String> {
    static LESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"只[讲看问要用]|除了|不用|不要|不需要|不必|别讲|先讲|就这|错").unwrap()
    });
    let own: Vec<_> = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] == "student" && p["question_id"] == q["id"])
        .collect();
    let Some(last) = own.iter().rposition(|p| p["kind"] == "text") else {
        return Ok(false);
    };
    // Words in front of all the pages are about all of them, and the planner read them so.
    if !own[..last].iter().any(|p| p["kind"] == "image")
        || LESS.is_match(words)
        || !named(words)?.is_empty()
    {
        return Ok(false);
    }
    let planned = selected(items(tasks));
    let number = |id: &Value| {
        items(&q["image_catalog"]).iter().find(|p| p["id"] == *id).and_then(|p| p["image_number"].as_i64())
    };
    Ok(own[last..].iter().any(|p| {
        p["kind"] == "image"
            && crate::worker::marking::exercise(p)
            && number(&p["id"]).is_some_and(|n| !planned.contains(&n))
    }))
}

/// The kind of exercise on a page: what it is headed, or what the grading found on it. None
/// where there are several, or none to be seen.
pub(super) fn kind_of(q: &Value, page: &Value) -> Option<&'static str> {
    const KINDS: [&str; 4] = ["完形填空", "语法填空", "七选五", "阅读理解"];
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
    let mut found = found.into_iter();
    found.next().filter(|_| found.next().is_none())
}

#[test]
fn fs_ticket_127_pages_sent_after_the_request_are_explained_too() {
    let pages = [
        "阅读下面短文，从短文后的选项中选出可以填入空白处的最佳选项。选项中有两项为多余选项。\nModern life rewards speed. 36. ____\nA. Consider it.\nB. Appreciate it.\nC. A cake takes time.",
        "第一节完形填空（共15小题）\nAs summer arrives, I think of a week years ago.\n41. A. ran B. slept C. sang D. read\n42. A. old B. new C. red D. big",
        "第二节 语法填空（共10小题）\nThe studio is 56 ____ (build) a district.\n57 ____ (it) roof is green.",
    ];
    let photo = |i: usize| json!({"id":10+i,"question_id":1,"kind":"image","role":"student","image_number":i,"text":pages[i-1],"image_path":""});
    let words = |text: &str| json!({"id":50,"question_id":1,"kind":"text","role":"student","text":text});
    let ticket = |parts: Vec<Value>| {
        let catalog: Vec<_> = parts.iter().filter(|p| p["kind"] == "image").cloned().collect();
        json!({"id":1,"group_name":"合成群","student":"甲","parts":parts,"image_catalog":catalog,"history":[]})
    };
    let first = json!({"needs_answer":true,"type":"七选五","targets":"全部","scope":"specific","source_question_ids":[1],
        "tasks":[{"type":"七选五","material":"Modern life","targets":"全部","images":[1],"focus":"讲下这道题"}]});
    // The second look still forgets the grammar page: the program adds it, as what it is.
    let review = json!({"source_question_ids":[1],"tasks":[first["tasks"][0],
        {"type":"完形填空","material":"As summer arrives","targets":"41,42","images":[2],"focus":""}],"coverage":[]});
    let plan = |q: &Value| {
        let mut asked = vec![];
        let none = json!({});
        let plan = Planner::classify_catalog(q, &PlanningOrder::default(), &none, &none, None, |_, _, purpose| {
            asked.push(purpose.unwrap_or("classify").to_owned());
            Ok(if asked.len() == 1 { first.to_string() } else { review.to_string() })
        })
        .unwrap();
        let tasks = items(&plan["tasks"]).iter().map(|t| (s(&t["type"]).to_owned(), t["images"].clone())).collect::<Vec<_>>();
        (tasks, asked.len())
    };
    let (tasks, calls) = plan(&ticket(vec![photo(1), words("老师讲下这道题"), photo(2), photo(3)]));
    let expected = [("七选五", json!([1])), ("完形填空", json!([2])), ("语法填空", json!([3]))];
    assert_eq!(tasks, expected.map(|(kind, images)| (kind.to_owned(), images)));
    assert_eq!(calls, 2);
    // Words that name a question or ask for less, and pages sent before the words, stay as planned.
    for parts in [
        vec![photo(1), words("老师讲下第36题"), photo(2)],
        vec![photo(1), words("只讲这道题"), photo(2)],
        vec![photo(1), photo(2), photo(3), words("老师讲下这道题")],
        vec![words("老师讲下这道题"), photo(1), photo(2)],
    ] {
        assert_eq!(plan(&ticket(parts.clone())).1, 1, "{parts:?}");
    }
    // What follows may be the rest of the passage.
    let mut passage = photo(2);
    passage["text"] = "He walked on through the rain and thought about the bridge his father had built.".into();
    assert_eq!(plan(&ticket(vec![photo(1), words("老师讲下这道题"), passage])).1, 1);
}
