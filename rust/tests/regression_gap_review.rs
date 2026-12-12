use answer_autopilot::{answer_flow::options, service::question_review::check_summary};
use serde_json::json;

#[test]
fn fs_verify_gap_chinese_ordinals_and_contrasted_fill_word() {
    let body = "第一空填 happy。第二空答案是 quiet。第十空填 an，不能填 a。";
    let good = check_summary(body, "1 happy，2 quiet，10 an", false);
    assert!(good.contains("相符"), "{good}");
    let bad = check_summary(body, "1 happy，2 quiet，10 a", false);
    assert!(bad.contains("第10题"), "{bad}");
    let withdrawal = check_summary("第十空先填 an，不能填 an。", "10 an", false);
    assert!(withdrawal.contains("没有对应结论"), "{withdrawal}");
    let withdrawal = check_summary("第十空填 to see，不能填 to see。", "10 to see", false);
    assert!(withdrawal.contains("没有对应结论"), "{withdrawal}");
}

#[test]
fn fs_verify_028_two_fills_are_scoped_to_their_numbered_sentence() {
    let body = "第1句，第一空看过去的时间，填 opened。第二空强调延续，填 has grown。\n\
        第2句，第一空用过去完成时，填 had arrived。第二空是被动，填 had been moved。\n\
        第3句，第一空作状语，填 Walking。第二空看主语，填 notices。\n\
        第4句，第一空修饰名词，填 painted。第二空表示正在进行，填 is being cleaned。\n\
        第5句，第一空说明动作更早，填 to have heard。第二空填 has been found。";
    let summary = "1 opened, has grown\n2 had arrived, had been moved\n3 Walking，notices\n\
        4 painted, is being cleaned\n5 to have heard, has been found";
    let note = check_summary(body, summary, false);
    assert_eq!(
        note,
        format!("讲解与汇总相符：{}", summary.replace('，', ", ").replace('\n', "，"))
    );

    for (from, to, missing) in [
        ("第二空填 has been found。", "", "第5题第2空"),
        ("填 had been moved", "不能填 had been moved", "第2题第2空"),
        ("填 painted", "提示词是 painted", "第4题第1空"),
        ("填 has grown", "填 has grown taller", "第1题第2空"),
        ("填 notices", "先看主语。第8题填 notices", "第3题第2空"),
        (
            "填 Walking。第二空看主语，填 notices",
            "填 notices。第二空填 Walking",
            "第3题第1空",
        ),
        (
            "填 has grown。\n第2句",
            "看时态。\n第2句，第二空填 has grown",
            "第1题第2空",
        ),
        ("第4句", "第14句", "第4题"),
    ] {
        let note = check_summary(&body.replace(from, to), summary, false);
        assert!(note.contains(missing), "{from} → {note}");
    }
    let short = check_summary(body, &summary.replace(", has grown", ""), false);
    assert!(short.contains("第1题第2空"), "{short}");
    let ordinary = check_summary(
        "看第2句的时间。第一空填 early。第二空填 slowly。第3题选 C。",
        "1 early，2 slowly，3 C",
        false,
    );
    assert_eq!(ordinary, "讲解与汇总相符：1 early，2 slowly，3C");
}

#[test]
fn fs_verify_gap_rejected_inference_does_not_become_choice() {
    let body = "第12题看原句，说明两件事不同，C却说它们完全相同。故这题落在A。";
    let good = check_summary(body, "12 A", false);
    assert!(good.contains("相符"), "{good}");
    let bad = check_summary(body, "12 C", false);
    assert!(bad.contains("正文选A，汇总选C"), "{bad}");
}

#[test]
fn fs_verify_gap_late_blank_number_owns_its_conclusion() {
    let body = "第12空选A。再看下一段，这一空是 13，选 B。\n14你抓住了关键词，最后选 C。";
    let good = check_summary(body, "12 A，13 B，14 C", false);
    assert!(good.contains("相符"), "{good}");
    let bad = check_summary(body, "12 A，13 C，14 C", false);
    assert!(bad.contains("第13题正文选B，汇总选C"), "{bad}");
}

#[test]
fn fs_verify_gap_numbered_rejection_belongs_to_its_own_blank() {
    let body =
        "38 要看转折，所以 38 选 C。\n\n39 抓两个词。前后都在比较数量。\n所以 39 不选 F，选 E。";
    assert!(check_summary(body, "38 C，39 E", false).contains("相符"));
    let wrong = check_summary(body, "38 C，39 F", false);
    assert!(wrong.contains("第39题正文选E，汇总选F"), "{wrong}");
    assert!(!wrong.contains("第38题"), "{wrong}");
}

#[test]
fn fs_verify_gap_repeated_numbers_split_on_unique_article_alias() {
    let body = "第38空选 C。第39空选 E。\n接着讲旧桥这篇。第38空选 B。第39空选 F。";
    let summary = "【早班车】38 C，39 E；【旧桥/河岸 阅读（The old bridge...）】38 B，39 F";
    assert!(check_summary(body, summary, false).contains("相符"));
    let mixed = body.replace("第39空选 F", "第39空选 E");
    assert!(check_summary(&mixed, summary, false).contains("第39题正文选E，汇总选F"));
}

#[test]
fn fs_verify_gap_located_option_rows_take_precedence_over_interleaved_ocr() {
    let paper = json!({"image_catalog":[{"image_number":1,"text":"B. Another path crosses the river.\nE. This route stays on high ground."}]});
    let options = json!({"A":"Choose the early bus.","B":"Use the evening train.",
        "C":"Cross at the bridge.","D":"Follow the blue signs.",
        "E":"Another path crosses the river.","F":"This route stays on high ground.",
        "G":"Return to the station."});
    let task = json!({"type":"七选五","images":[1],"_semantic_items":{
        "37":{"options":options},"39":{"options":options}}});
    let good = "37 E Another path crosses the river，39 F This route stays on high ground";
    let correct = options::issues(&paper, &task, good, "").unwrap();
    assert!(correct.is_empty(), "{correct:?}");
    let swapped = good.replace("37 E", "37 F").replace("39 F", "39 E");
    let wrong = options::issues(&paper, &task, &swapped, "").unwrap();
    assert_eq!(wrong.len(), 2, "{wrong:?}");
    assert!(wrong.iter().all(|issue| issue.3 == "visual"), "{wrong:?}");
}

#[test]
fn fs_verify_016_single_unnumbered_blank_is_checked() {
    // A handout blank printed without a number (AA-046, ticket 453).
    let body = "这一空从句缺主语，先行词place指物，用which或that都可以，答案是which/that。";
    let good = check_summary(body, "Example: a place _ welcomes... 空 which/that", false);
    assert!(
        good.contains("相符") && good.contains("空 which/that"),
        "{good}"
    );
    let wrong = check_summary(body, "Example: a place _ welcomes... 空 where", false);
    assert!(wrong.contains("没有对应结论"), "{wrong}");
    // Two unnumbered blanks cannot be told apart, so the summary stays unrecognised.
    let two = check_summary(body, "空 which，空 that", false);
    assert!(two.contains("汇总格式无法识别"), "{two}");
    // Numbered summaries are unaffected.
    assert!(check_summary("第一空填 happy。", "1 happy", false).contains("相符"));
}

#[test]
fn fs_verify_017_writing_summary_without_numbers_is_not_a_format_error() {
    // AA-048, tickets 462, 463, 465 and 468: writing summaries carry a label and a score or
    // "无", never a numbered answer.
    for summary in [
        "应用文·给Tom回信分享运动 无",
        "图5上半 无",
        "英语作文二：无",
        "应用文：参考分0-3分（内容不完整、字数严重不足）；修改建议及完整范文见正文",
        "写作第一节 应用文 参考分6分（15分制）",
    ] {
        let note = check_summary("这篇作文先看结构。", summary, true);
        assert_eq!(note, "无题号答案（写作或方法类）", "{summary}");
    }
    // Other tasks still report a summary they cannot read.
    let objective = check_summary("这篇作文先看结构。", "图5上半 无", false);
    assert!(objective.contains("汇总格式无法识别"), "{objective}");
}

#[test]
fn fs_verify_018_described_or_other_numbered_options_are_not_conclusions() {
    // AA-048, ticket 467: "38要填 C" in the paragraph about 37 belongs to 38.
    let body = "37和38挨在一起，要先分开。37要用 B，the same 回指前一句。38前一句说很励志，所以38要填 C，however 从励志转到问题。C 若放在37，没有转折对象，因此37填B。";
    let note = check_summary(body, "37 B", false);
    assert!(note.contains("相符") && note.contains("37B"), "{note}");
    // Ticket 458: "用 that 或 which，两可" accepts both forms of a fill-in blank.
    let body = "第40空从句缺宾语，用 that 或 which，两可，取一个就行。不能填 where。";
    let note = check_summary(body, "40 that/which", false);
    assert!(note.contains("相符"), "{note}");
    // Ticket 471: "说明…，A项说…" describes option A on the way to ruling it out.
    let body = "34题回第四段，telling apart对上B项cannot identify，B可以成立。再把A放回这句核：原文说明它恰恰能检测到尝试动作，A项说fails to detect，和原句正相反，排掉。";
    let note = check_summary(body, "34 B", false);
    assert!(note.contains("相符") && note.contains("34B"), "{note}");
    // "可以成立，但…" leaves the choice open, while "所以C说得最全面" concludes C.
    let open = check_summary("34题B可以成立，但C更贴切。", "34 B", false);
    assert!(!open.contains("相符"), "{open}");
    let wins = check_summary("34题回第四段，所以C说得最全面。", "34 C", false);
    assert!(wins.contains("相符"), "{wins}");
    // A real conclusion after "说明" still counts.
    let wrong = check_summary("34题第四段说明能检测到尝试动作，A。", "34 B", false);
    assert!(wrong.contains("正文选A，汇总选B"), "{wrong}");
}

#[test]
fn fs_verify_019_option_printed_with_two_words_run_together_is_on_the_page() {
    // AA-059, ticket 524: the photo's text had "E.Achievingmore no longer holds the answer".
    // The quoted option's words were looked up one by one, "achieving" was not a word on the
    // page, the option was reported missing and the question was answered a second time.
    let page = "The trip leads to a quieter plan. 10 Instead, the day begins to slow down.\n\
        A.She knew a way out of town.\nB.He packed much lighter bags.\n\
        C.Walking faster only makes matters worse.\nD.Yet he disagreed with the plan.\n\
        E.Leavingearly no longer solves the problem.\nF.The mix of all that brought him relief.\n\
        G.By staying longer, you can feel more settled.";
    let paper = json!({"image_catalog":[{"image_number":1,"text":page}]});
    let task = json!({"type":"七选五","images":[1],"targets":"10"});
    let found = options::issues(&paper, &task, "10 E Leaving early no longer", "").unwrap();
    assert!(found.is_empty(), "{found:?}");
    // Words that are nowhere on the page are still reported.
    let absent = options::issues(&paper, &task, "10 E Sleeping early no longer", "").unwrap();
    assert!(absent.iter().any(|issue| issue.3 == "absent"), "{absent:?}");
    // Nor does a quote that only matches from the middle of a printed word.
    let inside = options::issues(&paper, &task, "10 D agreed with the plan", "").unwrap();
    assert!(inside.iter().any(|issue| issue.3 == "absent"), "{inside:?}");
    // Found run together, the option must still carry the letter the reply gave it.
    let letter = options::issues(&paper, &task, "10 D Leaving early no longer", "").unwrap();
    assert!(letter.iter().any(|issue| issue.3 == "letter"), "{letter:?}");
    // A short quote does not pass on a chance run of letters ("a way out" holds "away").
    let short = options::issues(&paper, &task, "10 E Away", "").unwrap();
    assert!(short.iter().any(|issue| issue.3 == "absent"), "{short:?}");
}
