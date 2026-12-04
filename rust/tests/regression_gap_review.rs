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
