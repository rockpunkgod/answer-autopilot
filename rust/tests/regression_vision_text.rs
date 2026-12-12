use answer_autopilot::{
    answer_flow::{
        evidence::{READINGS, VERIFIED, missing_targets, same_stem, supporting_quote},
        grammar_review::conflicts,
        keys::{answer_fits, answer_same, for_task, parse_key},
    },
    segments::{split_unclear, without_retake_requests},
};
use serde_json::json;

#[test]
fn fs_vision_049_task_material_limits_local_grammar_review() {
    use answer_autopilot::answer_flow::evidence::{task_grading, task_grammar_evidence};
    let mut q = json!({"id":5,"image_catalog":[{"id":99,"image_number":3}],
    "grading":{"images":[{"status":"GRADED","message_id":99,"materials":[
        {"type":"语法填空","material":"North","items":[{"number":18,
            "print_anchor":{"source":"article","hint":"be","before":"to become","after":"an artist in town"}}]},
        {"type":"语法填空","material":"South","items":[{"number":18,
            "print_anchor":{"source":"article","hint":"be","before":"sounded like","after":"a visitor abroad"}}]}
    ]}]}});
    let task = json!({"type":"语法填空","material":"North","targets":"18","images":[3]});
    let locate = |q: &serde_json::Value| {
        task_grammar_evidence(
            q,
            &q["image_catalog"],
            &task["images"],
            &["18".into()].into_iter().collect(),
            "North",
        )
    };
    let mut first = q.clone();
    first["grading"] = task_grading(&q, &task);
    let anchors = locate(&q);
    assert_eq!(locate(&first), anchors);
    assert_eq!(anchors["18"]["after"], "an artist in town");
    let ok = conflicts(
        "第18空，artist 前面不用加冠词，因为原文已经有 an。",
        "18 to be",
        &anchors,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(ok, json!({}));
    for quoted in ["“an”", "‘an’", "「an」", "\"an\""] {
        let correct = format!("第18空，artist 前面不用加冠词，因为原文已经有{quoted}。");
        assert_eq!(
            conflicts(&correct, "18 to be", &anchors, &Default::default()).unwrap(),
            json!({})
        );
    }
    q["grading"]["images"][0]["materials"][0]["items"][0]["number"] = json!(19);
    assert!(locate(&q)["18"].is_null());
    q["grading"]["images"][0]["materials"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    assert!(locate(&q)["18"].is_null());
}

#[cfg(feature = "native-ocr")]
#[test]
fn fs_vision_047_mixed_photos_keep_unmentioned_reading_corrections_in_their_passage() {
    use answer_autopilot::{model_prompts::PlanningOrder, planning::classifier::Planner};
    use serde_json::Value;
    let passage = "The pilot returned to the valley before the afternoon wind changed direction.";
    let mut pages = vec![];
    for (i, body) in [
        "We watched 7. (she) sail away.",
        passage,
        passage,
        "14. Why did the runner stop? 15. Where was the coach?",
    ]
    .into_iter()
    .enumerate()
    {
        pages.push(json!({"kind":"image","question_id":5,"id":i+1,"image_number":i+1,"role":"student","text":body}));
    }
    let mut q = json!({"id":5,"image_catalog":pages,"parts":pages,"grading":{"images":[
        {"status":"GRADED","message_id":1,"materials":[{"type":"语法填空","material":"Sailing","items":[{"number":"7","mark":"错"}]}]},
        {"status":"GRADED","message_id":2,"materials":[{"type":"阅读理解","material":"Pilot","items":[{"number":"18","mark":"未批改"}]}]},
        {"status":"GRADED","message_id":3,"materials":[{"type":"阅读理解","material":"Valley","items":[{"number":"18","mark":"对","margin_correction":true},{"number":"19","mark":"对"}]}]},
        {"status":"GRADED","message_id":4,"materials":[{"type":"阅读理解","material":"Track","items":[{"number":"14","mark":"未批改","margin_correction":true},{"number":"15","mark":"错"}]}]}
    ]}});
    let plan = json!({"scope":"specific","type":"语法填空","targets":"7,15","tasks":[
        {"type":"语法填空","targets":"7","material":"Sailing","images":[1]},
        {"type":"阅读理解","targets":"15","material":"Track","images":[4]}
    ]});
    let classify = |q: &Value, proposed: &Value| {
        Planner::classify_catalog(
            q,
            &PlanningOrder::default(),
            &Value::Null,
            &Value::Null,
            None,
            |_, _, _| Ok(proposed.to_string()),
        )
        .unwrap()
    };
    let out = classify(&q, &plan);
    assert_eq!(out["tasks"][0]["targets"], "7");
    assert_eq!(out["tasks"][1]["targets"], "14,15", "{out}");
    assert_eq!(out["tasks"][2]["targets"], "18");
    assert_eq!(out["tasks"][2]["images"], json!([2, 3]));
    assert_eq!(out["targets"], "7,14,15,18");
    let again = classify(&q, &out);
    assert_eq!(again["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(again["targets"], out["targets"]);
    for refs in [json!([2, 3]), json!([2]), json!([3])] {
        let mut earlier = out.clone();
        earlier["tasks"][2]["material"] = json!("Pilot");
        earlier["tasks"][2]["images"] = refs;
        let continued = classify(&q, &earlier);
        assert_eq!(
            continued["tasks"].as_array().unwrap().len(),
            3,
            "{continued}"
        );
        assert_eq!(continued["tasks"][2]["images"], json!([2, 3]));
    }
    let mut different = q.clone();
    different["grading"]["images"][1]["materials"][0]["material"] = json!("A: Pilot");
    different["grading"]["images"][2]["materials"][0]["material"] = json!("B: Valley");
    assert_eq!(
        classify(&different, &plan)["tasks"][2]["images"],
        json!([3])
    );
    q["image_catalog"][1]["text"] = json!("A different article on another exam.");
    assert_eq!(classify(&q, &plan)["tasks"][2]["images"], json!([3]));
    q["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"student","question_id":5,"kind":"text","text":"只讲7和15题"}));
    assert_eq!(classify(&q, &plan)["targets"], "7,15");
}

#[test]
fn fs_vision_045_grammar_print_anchors_guide_both_draft_and_review() {
    use answer_autopilot::answer_flow::evidence::task_grammar_evidence;
    let mut q = json!({"id":1,"image_catalog":[{"id":9,"image_number":2,
    "text":"He offered to help us 18_ He then went away."}],
    "grading":{"images":[{"status":"GRADED","message_id":9,"materials":[{"type":"语法填空","items":[
        {"number":16,"print_anchor":{"hint":"be","before":"she wanted","after":"an artist in town","source":"article"}},
        {"number":"17","correction":"secret-1","print_anchor":{"hint":"they","before":"joining","after":"summer trip","source":"hint","student":"secret-2","verified":true}},
        {"number":18,"print_anchor":{"hint":"","before":"Push this button,","after":"the lights will turn on.","source":"detached"}}
    ]}]}]}});
    let read = |q: &serde_json::Value| {
        task_grammar_evidence(
            q,
            &q["image_catalog"],
            &json!([2]),
            &["16".into(), "17".into(), "18".into()]
                .into_iter()
                .collect(),
            "",
        )
    };
    let bounds = read(&q);
    assert_eq!(bounds["18"]["before"], "Push this button,");
    assert_eq!(bounds["17"]["hint"], "they");
    assert!(!bounds.to_string().contains("secret"));
    assert!(bounds["17"]["verified"].is_null());
    let wrong=conflicts("先说词形。16 空在 wanted 后面，artist 前面不加冠词。\n再看后面，17 就是第一个，填 the。\n18 这个空夹在主语 He 和谓语 went 中间。","16 to be，17 the，18 often",&bounds,&Default::default()).unwrap();
    for n in ["16", "17", "18"] {
        assert!(wrong[n].is_string(), "{n} {wrong}");
    }
    let correct = conflicts(
        "第16空，artist 前面已经有 an。\n第17空用形容词性物主代词。\n第18空连接两部分。",
        "16 to be，17 their，18 and",
        &bounds,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(correct, json!({}));
    let others = q["grading"]["images"][0]["materials"][0].clone();
    q["grading"]["images"][0]["materials"]
        .as_array_mut()
        .unwrap()
        .push(others);
    assert!(read(&q)["18"]["row_source"].is_null());
    q["grading"]["images"][0]["message_id"] = json!(77);
    assert!(read(&q)["17"]["row_source"].is_null());
}

#[cfg(feature = "native-ocr")]
#[test]
fn fs_vision_039_reading_question_continues_on_next_photo() {
    use answer_autopilot::{model_prompts::PlanningOrder, planning::classifier::Planner};
    use serde_json::Value;

    const STEM: &str = "Why does the guide recommend a short walk?";
    const AB: &str = "A. It helps visitors relax.\nB. It saves time.";
    const CD: &str = "C. It avoids steep steps.\nD. It offers a better view.";
    const NEXT: &str = "C 31. Which title best fits this text? A. A Quiet WalkB. A Busy Day";
    let fixture = |stem: &str, top: &str, graded: bool| {
        let first =
            format!("C. The entrance was closed.\nD The old path was narrow.\n{stem}\n{AB}\n4");
        let second = format!("合成市高三英语试卷\nC\n{top}");
        let pages = [
            json!({"kind":"image","role":"student","question_id":7,"id":11,"image_number":1,"text":first}),
            json!({"kind":"image","role":"student","question_id":7,"id":12,"image_number":2,"text":second}),
        ];
        let mut q = json!({"id":7,"image_catalog":pages,"parts":[pages[0],pages[1],
            {"kind":"text","role":"student","text":"老师，请讲讲这篇。","id":13}]});
        if graded {
            q["grading"] = json!({"images":[{"image":1,"message_id":11,"materials":[{
                "type":"阅读理解","items":[{"number":"30","before":"Why does the guide",
                "after":"recommend a short walk?"}]}]}]});
        }
        q
    };
    let classify = |q: &Value, kind: &str, focus: &str| {
        let proposed = json!({"type":kind,"targets":"28-31","context_missing":true,"scope":"specific",
            "tasks":[{"type":kind,"material":"C篇","targets":"28-31","images":[1,2],"focus":focus}]});
        Planner::classify_catalog(
            q,
            &PlanningOrder::default(),
            &Value::Null,
            &Value::Null,
            None,
            |_, _, _| Ok(proposed.to_string()),
        )
        .unwrap()
    };
    let check = |kind: &str, focus: &str, stem: &str, top: &str, graded: bool| {
        classify(&fixture(stem, top, graded), kind, focus)
    };
    let focus = "【缺题目页：30】讲错因";
    let top = format!("{CD}\n{NEXT}");
    let expected = format!("{STEM}\n{AB}\n{CD}");
    for (stem, graded) in [
        ("".into(), true),
        (format!("30. {STEM}"), false),
        (
            "28. What did the guide see?\nC. A bird.\nD. A deer.".into(),
            true,
        ),
    ] {
        let plan = check("阅读理解", focus, &stem, &top, graded);
        let task = &plan["tasks"][0];
        assert_eq!(task["focus"], "【无需补题目页】讲错因", "{plan}");
        assert_eq!(plan["context_missing"], false);
        assert_eq!(task["recovered"]["30"]["sentence"], expected);
    }
    let partial = check("阅读理解", "【缺题目页：29、30】讲错因", "", &top, true);
    assert_eq!(partial["tasks"][0]["focus"], "【缺题目页：29】讲错因");
    assert_eq!(partial["context_missing"], true);
    let last = check("阅读理解", focus, "", CD, true);
    assert_eq!(last["tasks"][0]["recovered"]["30"]["sentence"], expected);
    let other_stem = check(
        "阅读理解",
        focus,
        "29. What caused the path to close?",
        &top,
        true,
    );
    assert_eq!(other_stem["tasks"][0]["focus"], focus);
    let base = fixture("", &top, true);
    let split = |q: &Value| {
        answer_vision::reading_print::split_question(
            &q["image_catalog"][0],
            &q["image_catalog"][1],
            &q["grading"],
            30,
        )
    };
    assert_eq!(split(&base).as_deref(), Some(expected.as_str()));

    // Keep the complete option bank and vary only the evidence for its ownership.
    let mut other_batch = base.clone();
    other_batch["image_catalog"][1]["question_id"] = json!(8);
    other_batch["parts"][1]["question_id"] = json!(8);
    let mut two_words = base.clone();
    two_words["grading"]["images"][0]["materials"][0]["items"][0]["before"] = json!("Why");
    two_words["grading"]["images"][0]["materials"][0]["items"][0]["after"] = json!("walk");
    let mut one_word = two_words.clone();
    one_word["grading"]["images"][0]["materials"][0]["items"][0]["after"] = json!("");
    for (name, q) in [
        ("different batch", other_batch),
        (
            "skipped next number",
            fixture("", &format!("{CD}\n32. What is the main idea?"), true),
        ),
        (
            "restarted numbering",
            fixture("", &format!("{CD}\n1. What is the main idea?"), true),
        ),
        (
            "previous number exceeds target",
            fixture(
                "32. What did the guide see?\nC. A bird.\nD. A deer.",
                &top,
                true,
            ),
        ),
        ("two-word U2 stem", two_words),
        ("one-word U2 stem", one_word),
    ] {
        assert!(split(&q).is_none(), "{name}");
        let plan = classify(&q, "阅读理解", focus);
        assert_eq!(plan["tasks"][0]["focus"], focus, "{name}: {plan}");
        assert_eq!(plan["context_missing"], true, "{name}: {plan}");
        assert!(plan["tasks"][0].get("recovered").is_none(), "{name}");
    }
    for (kind, lines, graded) in [
        (
            "阅读理解",
            format!("C. It avoids steep steps.\n{NEXT}"),
            true,
        ),
        (
            "阅读理解",
            format!("1. What did the artist see?\n{CD}\n{NEXT}"),
            true,
        ),
        (
            "阅读理解",
            "C. It avoids steep steps. 31. What is next?\nD. Another question's choice.".to_owned(),
            true,
        ),
        ("阅读理解", top.clone(), false),
        ("七选五", top.clone(), true),
        ("完形填空", top, true),
    ] {
        let plan = check(kind, focus, "", &lines, graded);
        assert_eq!(plan["tasks"][0]["type"], kind);
        assert_eq!(plan["tasks"][0]["focus"], focus);
        assert_eq!(plan["context_missing"], true);
        assert!(plan["tasks"][0].get("recovered").is_none());
    }
}

#[test]
fn fs_vision_001_embedded_verified_papers_and_reading_transcripts_integrity() {
    assert!(
        VERIFIED["sections"].is_object() && !VERIFIED["sections"].as_object().unwrap().is_empty(),
        "verified_papers.json must contain non-empty sections"
    );
    assert!(
        READINGS.is_array() && !READINGS.as_array().unwrap().is_empty(),
        "reading_transcripts.json must contain non-empty transcript entries"
    );

    // Mixed-page evidence binding must isolate distinct passages on the same photo.
    let evidence = json!({
        "mixed_page": true,
        "paper_kind": "阅读理解",
        "passage": "Solar powered desalination stations reduced coastal freshwater shortages across Mediterranean islands."
    });
    let matching_task = json!({
        "type": "阅读理解",
        "material": "阅读A（Solar powered desalination stations）",
        "images": [1]
    });
    let other_task = json!({
        "type": "阅读理解",
        "material": "阅读B（Alpine glacier retreat monitoring）",
        "images": [1]
    });
    assert!(for_task(&evidence, &matching_task, true));
    assert!(!for_task(&evidence, &other_task, true));
}

#[test]
fn fs_vision_007_separates_cross_page_marks_and_restarted_exam_numbers() {
    use answer_autopilot::answer_flow::evidence::grammar_blank_evidence;
    let page = json!([{"image_number":2,"text":"Visitors enter the old observatory. The silver telescope 61 (stand) beside the window.\n3.2025 学年秋季质量联考\nVisitors in the new library 57 (read) quietly among the shelves."}]);
    let wanted = ["57".to_owned(), "61".to_owned()].into_iter().collect();
    let by_title = |title| grammar_blank_evidence(&page, &json!([]), &json!([2]), &wanted, title);
    let first = by_title("the old observatory");
    assert_eq!(first["61"]["hint"], "stand");
    assert!(first.get("57").is_none());
    let second = by_title("the new library");
    assert_eq!(second["57"]["hint"], "read");
    assert!(second.get("61").is_none());
    assert_eq!(by_title("visitors"), json!({}));

    #[cfg(feature = "native-ocr")]
    {
        use answer_vision::checked_papers::page_grade;
        let graded = |digest| {
            let grade = page_grade(&VERIFIED, digest).unwrap();
            let numbers: Vec<_> = grade["materials"][0]["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["number"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(grade["red_marks"], numbers.len());
            numbers
        };
        assert_eq!(
            graded("2737c294a68064cc5f1e879eb5e5cb0fc729b9cb8f6e8c639377dfb13bcff45c"),
            ["56", "57", "58", "60"]
        );
        assert_eq!(
            graded("1a7fb752878dd43e65b8a41ff991f8eab9632b39ed827b285f93dcea819d672d"),
            ["61", "65"]
        );
    }
}

#[test]
fn fs_vision_002_unclear_markers_and_essay_retake_protection() {
    let raw = "第1题选A。\n【看不清】第2空、3空\n第4题选C。\n【看不清】5";
    let (clean, unclear) = split_unclear(raw);
    assert_eq!(unclear, vec!["2", "3", "5"]);
    assert!(!clean.contains("【看不清】"));

    // Retake phrases in ordinary commentary are stripped when verified readable,
    // but text inside 【范文开始】…【范文结束】 must NEVER be altered.
    let mixed = "分析完毕，麻烦再拍一张清晰版，选项一起带上。\n【范文开始】Please take another photo of the notice. 麻烦再拍一张。【范文结束】";
    let stripped = without_retake_requests(mixed);
    assert!(stripped.contains(
        "【范文开始】Please take another photo of the notice. 麻烦再拍一张。【范文结束】"
    ));
    assert!(!stripped.starts_with("分析完毕，麻烦再拍一张"));
}

#[test]
fn fs_vision_003_stem_matching_and_verbatim_quote_verification() {
    assert!(same_stem(
        "What does the author imply in paragraph 3?",
        "What does the author imply in paragraph 3 ?"
    ));
    assert!(!same_stem(
        "What does the author imply in paragraph 3?",
        "Why did the researcher cancel the field trip?"
    ));

    let item = json!({
        "passage": "During the 2024 survey, volunteers recorded sixty migrating birds near the coastal wetland every morning."
    });
    let matched = supporting_quote(&item, "volunteers recorded sixty migrating birds");
    assert_eq!(matched, "volunteers recorded sixty migrating birds");

    // Fabricated quote not present in the printed passage must be rejected.
    let fabricated = supporting_quote(&item, "volunteers built a permanent research tower");
    assert!(fabricated.is_empty());
}

#[test]
fn fs_vision_004_reference_key_parsing_and_grammar_alternatives() {
    let key = parse_key("21-25: ABDCA\n26. taking / to take; 27. was built");
    assert_eq!(key["21"], "A");
    assert_eq!(key["25"], "A");
    assert_eq!(key["26"], "taking / to take");
    assert_eq!(key["27"], "was built");

    assert!(answer_same("【答案】B", "b"));
    assert!(answer_fits("which", "which/that", true));
    assert!(answer_fits("that", "which 或 that", true));
    assert!(!answer_fits("what", "which/that", true));

    // Missing targets detects requested blanks omitted from draft summary.
    let missing = missing_targets("第21-23题", "21 A，23 C");
    assert_eq!(missing.len(), 1);
    assert!(missing.iter().any(|m| m == "22"));
}

#[test]
fn fs_vision_006_verified_grammar_blank_detects_adjacent_sentence_as_wrong_evidence() {
    let mut bounds = json!({"18":{
        "before":"Guests arrived at the station,",
        "after":"volunteers handed out maps beside the entrance.",
        "verified":true
    }});
    let wrong = "第18空先看结构，空后面 the guide announced 也有主语和谓语。";
    let right = "第18空的空后面是 volunteers handed out maps，结合下一句看过去发生的动作。";
    let comparison = "第18空的空后面是 volunteers handed out maps。有人说空后面 the guide announced 的说法不对，那是下一句。";
    let unchecked = Default::default();
    let issue = conflicts(wrong, "18 and", &bounds, &unchecked).unwrap();
    assert!(
        issue["18"]
            .as_str()
            .is_some_and(|text| text.contains("volunteers handed"))
    );
    assert_eq!(
        conflicts(right, "18 and", &bounds, &unchecked).unwrap(),
        json!({})
    );
    assert_eq!(
        conflicts(comparison, "18 and", &bounds, &unchecked).unwrap(),
        json!({})
    );
    bounds["18"]["verified"] = false.into();
    assert_eq!(
        conflicts(wrong, "18 and", &bounds, &unchecked).unwrap(),
        json!({})
    );
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_vision_005_local_paper_bank_fts_lookup_and_reliability_ranking() {
    use answer_autopilot::worker::search_native::bank;
    use std::path::Path;

    let dir = tempfile::tempdir().unwrap();
    let verified =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../helpdesk/autopilot/verified_papers.json");
    let mut db = bank::open(dir.path(), &verified).unwrap();

    // Store a synthetic ZYB paper with an explicit answer key and photo hash.
    let candidate = json!({
        "text": "Synthetic Passage: Coastal engineers restored salt marshes across three estuaries to protect nesting cranes from autumn storms. 31. What helped protect the cranes? A. Restoring salt marshes B. Building seawalls",
        "passage": "Coastal engineers restored salt marshes across three estuaries to protect nesting cranes from autumn storms.",
        "questions": [{"number":"31","stem":"What helped protect the cranes?","options":{"A":"Restoring salt marshes","B":"Building seawalls"}}]
    });
    let photo_hash = "synthetic_photo_sha256_0001";
    let paper_id = bank::remember(
        &mut db,
        &candidate,
        "31. A",
        "Restoring salt marshes protected nesting cranes.",
        photo_hash,
        "synthetic_test",
    )
    .unwrap();
    assert!(paper_id > 0);

    // Lookup by photo hash and FTS keywords recovers exact photo match & original_key standing.
    let found = bank::find(
        &db,
        "Coastal engineers restored salt marshes across three estuaries to protect nesting cranes",
        photo_hash,
        None,
        false,
    )
    .unwrap();
    assert!(
        found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["exact_photo"] == true),
        "expected exact_photo match in {found}"
    );
    let hint = format!("bank:{paper_id}");
    assert_eq!(found["keys"][&hint], "31.A");
    assert_eq!(found["levels"][&hint], json!(["original_key"]));
}
