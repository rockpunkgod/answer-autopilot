use answer_autopilot::{
    answer_flow::{Models, Review, verdict},
    config::Settings,
    segments::summary_items,
    service::question_review::check_summary,
    store::Store,
};
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn replay_summary_cases() {
    let Some(path) = std::env::var_os("AA_SUMMARY_CASES") else {
        return;
    };
    let cases: Vec<Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let notes: Vec<_> = cases
        .into_iter()
        .map(|c| {
            let note = check_summary(
                c["body"].as_str().unwrap(),
                c["summary"].as_str().unwrap(),
                c["writing"].as_bool().unwrap(),
            );
            json!({"id": c["id"], "note": note})
        })
        .collect();
    if let Some(path) = std::env::var_os("AA_SUMMARY_OUT") {
        std::fs::write(path, serde_json::to_vec(&notes).unwrap()).unwrap();
    }
}

#[test]
fn fs_verify_026_question_scoped_conclusions() {
    for (body, summary) in [
        ("第25题，选 B 看起来合理。核对末句，答案是 D。", "25 D"),
        ("第7空，保留 walk 原形。", "7 walk"),
        ("第3题第一空，选 C。", "3 C"),
        ("12 A。13 B。", "12 A；13 B"),
        ("12 落 C。13 落 D。", "12 C；13 D"),
    ] {
        let note = check_summary(body, summary, false);
        assert!(note.starts_with("讲解与汇总相符"), "{body} → {note}");
    }
    for destination in ["是留给 38 的", "属于第38题", "放在 38", "先留到 38"] {
        let body = format!("第36题，所以 D {destination}。所以 36 落 G。");
        assert!(check_summary(&body, "36 G", false).starts_with("讲解与汇总相符"));
    }
    for body in [
        "第26题，这层意思正好对上 C。",
        "第26题，答案就落在 C。",
        "第26题，这个动作直接对应 C。",
        "第26题，你写 C，是对的。",
        "第26题，你说这句难懂，正好对应 C。",
        "第26题，就是 C 项。",
        "第26题，C 项正确。",
    ] {
        assert!(
            check_summary(body, "26 C", false).starts_with("讲解与汇总相符"),
            "{body}"
        );
    }
    for (body, summary) in [
        ("第26题，最后选 B。", "26 D"),
        ("第26题，先看这段话的主语。", "26 C"),
        ("第26题，这层意思正好对上 C 吗？", "26 C"),
        ("第26题，这层意思并非正好对上 C。", "26 C"),
        ("第26题，这个词对应 C，但整项说反了。", "26 C"),
        ("第26题，是否要用复数 maps？", "26 maps"),
        ("第26题，这个词对应 C。", "26 C"),
        ("第26题，这个词对上 C。", "26 C"),
        ("第26题，这个词对回 C。", "26 C"),
        ("第26题，你说这个动作正好对应 C。", "26 C"),
        ("学生认为第26题选 C。", "26 C"),
        ("第26题，要是词义直接对应 C。", "26 C"),
        ("第26题，你想保留 maps 原形。", "26 maps"),
        ("第26题，正好对上的是原文。C 项只涉及地点。", "26 C"),
        ("第26题，先看原文。第27题，正好对上 C。", "26 C"),
        ("第26题，答案是 A。【老师补充】第26题答案就落在 C。", "26 A"),
    ] {
        assert!(
            check_summary(body, summary, false).starts_with("讲解里没有对应结论：第26题"),
            "{body}"
        );
    }
    let body = "第22题，调查人员查明了原因，所以 B 正确。你说后面有从句，就去找表示回忆的词，对应 A 的 recalled。";
    assert!(check_summary(body, "22 B determined", false).starts_with("讲解与汇总相符"));
    let summary = "36 G Practise for 12 minutes a day。37 B";
    let body = "备选句 G Practise for 12 minutes a day。第36题选 G。第37题选 B。";
    assert!(check_summary(body, summary, false).starts_with("讲解与汇总相符"));
    assert!(check_summary(&body.replace("选 G", "选 F"), summary, false).contains("正文选F"));

    let summary = "【Weather（阅读理解）】3 A；【Gardens（完形填空）】3 D";
    let body = "第3题选 A。\n接下来讲完形填空，第3空选 D。\n【老师补充】阅读第3题选 C。";
    let note = check_summary(body, summary, false);
    assert!(
        note.contains("汇总选A") && !note.contains("汇总选D"),
        "{note}"
    );
}

#[cfg(feature = "native-ocr")]
#[test]
fn reading_review_binds_the_printed_passage_and_corrects_adjacent_margin_ink() {
    use answer_autopilot::answer_flow::evidence::{READINGS, VERIFIED};
    use answer_vision::checked_papers::reviewed_ink;
    let sheets = READINGS.as_array().unwrap();
    let dat = sheets
        .iter()
        .find(|s| s["questions"]["30"]["stem"] == "What is an advantage of the DAT?")
        .unwrap();
    let restaurant = sheets
        .iter()
        .find(|s| s["questions"]["21"]["options"]["D"] == "They charge for daily deliveries.")
        .unwrap();
    let gill = sheets
        .iter()
        .find(|s| s["questions"]["24"]["options"]["D"] == "Cooperating with the locals.")
        .unwrap();
    assert_eq!(restaurant["photos"][1], gill["photos"][0]);
    assert_eq!(gill["photos"][1], dat["photos"][0]);
    for (sheet, n) in [(restaurant, "21"), (gill, "24"), (dat, "30")] {
        assert_eq!(sheet["requires_question_scope"], true);
        assert_eq!(
            sheets
                .iter()
                .filter(|s| s["photos"] == sheet["photos"] && s["questions"].get(n).is_some())
                .count(),
            1
        );
    }
    for (photo, n, wrong, right) in [
        (&gill["photos"][0], "24", "A", "D"),
        (&dat["photos"][1], "31", "B", "C"),
    ] {
        let observed = json!({"status":"GRADED","materials":[{"type":"阅读理解","material":"暂未绑定","items":[
            {"number":n,"student":wrong,"mark":"错","correction":"margin note"}]}]});
        let reviewed = reviewed_ink(&VERIFIED, photo.as_str().unwrap(), &observed);
        let rows: Vec<_> = reviewed["materials"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["items"].as_array().unwrap())
            .filter(|row| row["number"] == n)
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["student"], right);
        assert_eq!(rows[0]["mark"], "对");
        assert_eq!(rows[0]["correction"], "");
    }
}

#[test]
fn quoted_reading_restores_only_an_independently_supported_missing_conclusion() {
    use answer_autopilot::answer_flow::followup::finish_reading_choice;
    let task = json!({
        "type":"阅读理解","targets":"18","quoted_reading":12,"_independent_reading":{"18":"B"},
        "_semantic_items":{"18":{"options":{"A":"It guarantees accuracy.","B":"It may reduce errors."},
            "passage":"The method might reduce the number of errors."}}
    });
    let body = "第18题看原文 might reduce the number of errors，表示能减少出错的可能性。";
    let repaired = finish_reading_choice(&task, body, "18 B");
    assert!(repaired.starts_with(body));
    assert!(repaired.ends_with("所以第18题选 B，It may reduce errors。"));
    assert!(check_summary(&repaired, "18 B", false).starts_with("讲解与汇总相符"));
    for (draft, summary) in [
        (body, "18 A"),
        (body, "18 B；19 C"),
        ("同学，我来分析一下。", "18 B"),
        ("原句 might reduce the number of errors，所以选 A。", "18 B"),
        (
            "原句 might reduce the number of errors，但我还不能确定。",
            "18 B",
        ),
        (repaired.as_str(), "18 B"),
    ] {
        assert_eq!(finish_reading_choice(&task, draft, summary), draft);
    }
    let mut article = task.clone();
    article["_independent_reading"]["18"] = json!("A");
    article["_semantic_items"]["18"]["options"]["A"] = json!("It resulted in fewer errors.");
    article["_semantic_items"]["18"]["passage"] =
        json!("A study of the new method found fewer errors.");
    let quoted = "这题的依据是 A study of the new method found fewer errors，研究发现出错减少了。";
    assert!(finish_reading_choice(&article, quoted, "18 A").contains("所以第18题选 A"));
    let rejected = format!("{quoted}但 A 不成立。");
    assert_eq!(finish_reading_choice(&article, &rejected, "18 A"), rejected);
}

#[test]
fn reading_review_revises_only_the_scoped_factual_assertion() {
    use answer_autopilot::answer_flow::{evidence::READINGS, repairs::repair_reviewed_claims};
    let sheets = READINGS.as_array().unwrap();
    let dat = sheets
        .iter()
        .find(|s| s["questions"]["30"]["stem"] == "What is an advantage of the DAT?")
        .unwrap();
    let restaurants = sheets
        .iter()
        .find(|s| s["questions"]["21"]["options"]["D"] == "They charge for daily deliveries.")
        .unwrap();
    let wanted = |nums: &[&str]| nums.iter().map(|n| n.to_string()).collect();
    let full = wanted(&["28", "29", "30", "31"]);
    let comparison = "A篇是信息块检索，D篇靠的是连贯的叙事线索，C篇要核题干。";
    // Register a synthetic opening so the real conversation stays outside the test fixture.
    use sha2::{Digest, Sha256};
    let mut scoped = dat.clone();
    let opening = format!("第30题问DAT测验。{comparison}");
    scoped["overview_claim_edits"][0]["opening_sha256"] =
        json!(format!("{:x}", Sha256::digest(opening.as_bytes())));
    let fixed = repair_reviewed_claims(&opening, &full, &scoped);
    assert!(fixed.contains("D篇开头用一位用户的经历举例，后文转向AI助手的用途"));
    for other in [
        format!("上周那份卷的{comparison}"),
        format!("下面回顾上周那份卷。{comparison}"),
        format!("先看上周那份卷。{opening}"),
        format!("第30题问DAT测验。上周那份卷的{comparison}"),
    ] {
        assert_eq!(repair_reviewed_claims(&other, &full, &scoped), other);
        assert_eq!(repair_reviewed_claims(&other, &full, dat), other);
    }
    assert_eq!(
        repair_reviewed_claims(&opening, &wanted(&["30"]), &scoped),
        opening
    );
    for allowed in [
        "A篇是信息块检索，D篇开头叙述了一位使用者的经历，C篇引述研究者的话。",
        "如果有人说A篇是信息块检索，D篇是叙事线索连贯，C篇要怎么判断？",
    ] {
        assert_eq!(repair_reviewed_claims(allowed, &full, dat), allowed);
    }
    let first = "第21题先对照两家。D 选项 They charge for daily deliveries 只符合 Xin Rong Ji，Ensue 没提。\n接着做第22题。";
    let repaired = repair_reviewed_claims(first, &wanted(&["21", "22"]), restaurants);
    assert!(repaired.contains("没有说向客人收配送费"));
    assert!(repaired.ends_with("\n接着做第22题。"));
    assert_eq!(
        repair_reviewed_claims(&repaired, &wanted(&["21", "22"]), restaurants),
        repaired
    );
    assert_eq!(
        repair_reviewed_claims(first, &wanted(&["22"]), restaurants),
        first
    );
    let wrong = "人工评分一定会带来偏差；which 指前面的人工评分。";
    let corrected = repair_reviewed_claims(wrong, &wanted(&["30"]), dat);
    assert!(corrected.contains("可能引入偏差；which 指前面的人工评分"));
    for (open, close) in [
        ("『", "』"),
        ("‘", "’"),
        ("「", "」"),
        ("“", "”"),
        ("\"", "\""),
    ] {
        let quote = format!(
            "学生原话是{open}我先想了一下。人工评分一定会带来偏差。{close}我来解释这句话。"
        );
        assert_eq!(repair_reviewed_claims(&quote, &wanted(&["30"]), dat), quote);
        let attributed = format!("第30题，学生原话是{open}我看到第31题。{wrong}{close}我来解释。");
        assert_eq!(
            repair_reviewed_claims(&format!("{attributed}{wrong}"), &full, dat),
            format!("{attributed}{corrected}")
        );
    }
    let nested = format!(
        "第30题。学生原话是『里面写着‘it’s possible’。第31题。{wrong}』回到第31题。{wrong}"
    );
    assert_eq!(repair_reviewed_claims(&nested, &full, dat), nested);
    for text in [
        "人工评分一定会带来偏差吗？",
        "你刚才问，人工评分一定会带来偏差。",
        "原话是“看这里。人工评分一定会带来偏差。”",
        "第31题。人工评分一定会带来偏差。",
    ] {
        assert_eq!(repair_reviewed_claims(text, &wanted(&["30"]), dat), text);
    }
    assert_eq!(
        repair_reviewed_claims(wrong, &wanted(&["30"]), restaurants),
        wrong
    );
}

struct MockModels {
    last_evidence: Value,
    last_fixed: Value,
    verdicts: VecDeque<Result<Value, String>>,
    answers: VecDeque<Result<String, String>>,
    verdict_calls: usize,
    answer_calls: usize,
}

impl MockModels {
    fn new(verdicts: Vec<Result<Value, String>>, answers: Vec<Result<String, String>>) -> Self {
        Self {
            last_evidence: Value::Null,
            last_fixed: Value::Null,
            verdicts: verdicts.into(),
            answers: answers.into(),
            verdict_calls: 0,
            answer_calls: 0,
        }
    }
}

impl Models for MockModels {
    fn answer(
        &mut self,
        _: &Value,
        task: &mut Value,
        _: usize,
        _: usize,
    ) -> Result<String, String> {
        self.last_fixed = task["fixed_answers"].clone();
        self.answer_calls += 1;
        self.answers
            .pop_front()
            .unwrap_or_else(|| Err("no mock answer".into()))
    }
    fn verdict(
        &mut self,
        _: &Value,
        _: &Value,
        _: &Value,
        evidence: &Value,
        _: &str,
        _: &str,
    ) -> Result<Value, String> {
        self.last_evidence = evidence.clone();
        self.verdict_calls += 1;
        self.verdicts
            .pop_front()
            .unwrap_or_else(|| Err("no mock verdict".into()))
    }
    fn classify(&mut self, _: &Value) -> Result<Value, String> {
        Ok(json!({}))
    }
    fn resend_request(&mut self, _: &str, _: &str, fixed: &str) -> Result<String, String> {
        Ok(fixed.to_owned())
    }
    fn human_sentence(&mut self, sentence: &str) -> Result<String, String> {
        Ok(sentence.to_owned())
    }
}

#[test]
fn fs_verify_001_summary_body_mismatch_and_pending_blank_detection() {
    // Summary agrees with body -> check_summary confirms agreement.
    let ok = check_summary(
        "第21题根据第一段选 B。第22题结合转折选 D。",
        "21 B，22 D",
        false,
    );
    assert!(ok.contains("相符"), "expected agreement note, got: {ok}");

    // Summary disagrees with body conclusion -> check_summary flags conflict.
    let bad = check_summary(
        "第21题根据第一段应该选 A。第22题选 D。",
        "21 B，22 D",
        false,
    );
    assert!(
        !bad.contains("相符") && !bad.is_empty(),
        "expected mismatch note, got: {bad}"
    );

    // Scoped grammar/objective items preserve Pending (待定) without dropping blanks.
    let items = summary_items("巩固 1. A 2. 待定 3. taking/to take", true, false, true).unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].0, "巩固1");
    assert_eq!(items[1].2, "待定");
    assert_eq!(items[2].2, "taking/to take");
}

#[test]
fn fs_verify_002_verdict_majority_settles_in_two_votes_and_rewrites_answer() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let cfg = Settings::load(dir.path());
    let row = json!({"id": 101, "group_name": "测试"});
    let ctx = Review {
        cfg: &cfg,
        db: store.connection(),
        row: &row,
        index: 1,
        total: 1,
    };

    let q = json!({
        "image_catalog": [{"id": 10, "image_number": 1}],
        "grading": {
            "images": [{
                "message_id": 10,
                "materials": [{
                    "type": "阅读理解",
                    "items": [{"number": 21, "mark": "错", "correction": "C"}]
                }]
            }]
        },
        "answer_keys": []
    });
    let mut task = json!({"type": "阅读理解", "targets": "21", "images": [1]});
    // Two agreeing ballots settle early without burning a 3rd verdict call.
    let mut models = MockModels::new(
        vec![
            Ok(json!({"21": ["C", "原文直接对应C"]})),
            Ok(json!({"21": ["C", "同上"]})),
            Ok(json!({"21": ["A", "不应调用第三票"]})),
        ],
        vec![Ok("第21题根据原文应选 C。\n【汇总】21 C".into())],
    );

    let revised = verdict::check(
        &ctx,
        &mut models,
        &q,
        &mut task,
        "第21题选 A。",
        "21 A",
        &json!({}),
    )
    .unwrap();
    assert_eq!(
        models.verdict_calls, 2,
        "2 agreeing votes must short-circuit 3rd vote"
    );
    assert_eq!(models.answer_calls, 1);
    assert!(revised.unwrap().contains("【汇总】21 C"));
}

#[test]
fn fs_verify_033_cloze_change_blind_read_reorders_and_rewrites_only_the_dispute() {
    use answer_autopilot::{
        answer_flow::{evidence, semantic},
        local_intent::LocalModel,
    };
    use std::{cell::Cell, time::Duration};
    struct Blind(Cell<usize>);
    impl LocalModel for Blind {
        fn model(&self) -> &str {
            "synthetic-cloze-change"
        }
        fn chat(
            &self,
            body: &Value,
            _: Option<Duration>,
            _: Option<Duration>,
        ) -> Result<Value, String> {
            let prompt = body["messages"][1]["content"].as_str().unwrap();
            for secret in [
                "previous_guess",
                "model_answer",
                "marked_answer",
                "reference_answer",
                "outside_text",
            ] {
                assert!(!prompt.contains(secret));
            }
            let data: Value = serde_json::from_str(prompt).unwrap();
            let row = &data["questions"][0];
            let focus = row["check"].as_str().unwrap();
            assert!(focus.contains("变化前") && focus.contains("silence returned"));
            let letter = if self.0.get() == 0 { "D" } else { "C" };
            assert_eq!(row["options"][letter], "quiet");
            self.0.set(self.0.get() + 1);
            let answer = json!({"items":[{"id":"12","choice":letter,"line":3,"quote":"the earlier silence returned to the valley","reason":"后来恢复宁静，表明之前安静。"}]});
            Ok(json!({"done":true,"message":{"content":answer.to_string()}}))
        }
    }
    with_review(|ctx| {
        let mut q = json!({"image_catalog":[
          {"id":8,"question_id":6,"image_number":1,"text":"We ___11___ the hill just as the ____12____ valley became noisy. A bus sped past us. At last the earlier silence returned to the valley and the birds 13 again."},
          {"id":9,"question_id":6,"image_number":2,"text":"11. A. left B. saw C. crossed D. climbed\n12.. narrow B. busy C. wide . quiet\n13. A. sang B. played C. heard D. spoke"},
          {"id":10,"question_id":19,"image_number":3,"text":"outside_text"}],
           "answer":"model_answer","summary":"previous_guess","search_result":{"answer":"reference_answer"}});
        let mut t = json!({"type":"完形填空","targets":"12","images":[1,2]});
        let source = evidence::material_items(&q, &t, &["12".into()].into()).unwrap();
        assert_eq!(source["12"]["options"]["D"], "quiet");
        assert!(evidence::source_text(&source).contains("变化前"));
        t["_semantic_items"] = source;
        let local = Blind(Cell::new(0));
        let result = semantic::check(&local, ctx.cfg, &q, &mut t, "12 B busy").unwrap();
        assert_eq!(local.0.get(), 2);
        assert_eq!(result.disputes["12"]["letter"], "D");
        assert_eq!(result.disputes["12"]["confirmed"], true);
        assert!(result.unchecked.is_empty());
        let vote = json!({"12":["D","后来恢复宁静，说明此前很安静。","the earlier silence returned to the valley"]});
        for marked in [false, true] {
            if marked {
                q["grading"] = json!({"images":[{"message_id":9,"image":2,"status":"GRADED","materials":[{"type":"完形填空","items":[{"number":"12","mark":"错","student":"C","correction":"D","cloze_margin_verified":true,"evidence":"marked_answer"}]}]}]});
                assert_eq!(verdict::corrections(&q, &t, false)["12"], "D");
            }
            let mut service = MockModels::new(
                vec![Ok(vote.clone()), Ok(vote.clone()), Ok(vote.clone())],
                vec![Ok("第12题原本安静，选 D quiet。\n【汇总】12 D quiet".into())],
            );
            let changed = verdict::check(
                ctx,
                &mut service,
                &q,
                &mut t,
                "第12题选 B。",
                "12 B busy",
                &result.disputes,
            )
            .unwrap()
            .unwrap();
            assert!(changed.ends_with("【汇总】12 D quiet"));
            // The correction on the paper ends the count at two; an opinion alone needs all three.
            assert_eq!(service.verdict_calls, if marked { 2 } else { 3 });
            assert_eq!(service.answer_calls, 1);
            assert_eq!(service.last_fixed["12"][0], "D");
        }
    });
}

#[test]
fn fs_verify_003_split_verdict_and_failed_rewrite_preserve_original_with_warn() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let cfg = Settings::load(dir.path());
    let row = json!({"id": 102, "group_name": "测试"});
    let ctx = Review {
        cfg: &cfg,
        db: store.connection(),
        row: &row,
        index: 1,
        total: 1,
    };

    let q = json!({
        "image_catalog": [{"id": 11, "image_number": 1}],
        "grading": {
            "images": [{
                "message_id": 11,
                "materials": [{
                    "type": "阅读理解",
                    "items": [{"number": 22, "mark": "错", "correction": "B"}]
                }]
            }]
        },
        "answer_keys": []
    });
    let mut task = json!({"type": "阅读理解", "targets": "22", "images": [1]});

    // A three-way split cannot override a located key that contradicts the paper mark.
    let mut split_q = q.clone();
    split_q["answer_keys"] = json!([{"image":1,"key":"22. A","student_key":{"22":"A"}}]);
    let mut split_models = MockModels::new(
        vec![
            Ok(json!({"22": ["A", "票1"]})),
            Ok(json!({"22": ["B", "票2"]})),
            Ok(json!({"22": ["D", "票3"]})),
        ],
        vec![],
    );
    let out = verdict::check(
        &ctx,
        &mut split_models,
        &split_q,
        &mut task,
        "第22题选 A。",
        "22 A",
        &json!({}),
    )
    .unwrap();
    assert!(out.is_none());
    assert_eq!(split_models.verdict_calls, 3);
    assert_eq!(split_models.answer_calls, 0);
    assert!(warning(&ctx).contains("意见不一"));

    // Majority rules B, but model ignores fixed_answers twice -> preserves original & sets _verdict_issue.
    let mut stubborn = MockModels::new(
        vec![
            Ok(json!({"22": ["B", "依据1"]})),
            Ok(json!({"22": ["B", "依据2"]})),
        ],
        vec![
            Ok("第22题还是选 A。\n【汇总】22 A".into()),
            Ok("第22题依然选 A。\n【汇总】22 A".into()),
        ],
    );
    let out2 = verdict::check(
        &ctx,
        &mut stubborn,
        &q,
        &mut task,
        "第22题选 A。",
        "22 A",
        &json!({}),
    )
    .unwrap();
    assert!(out2.is_none());
    assert_eq!(stubborn.answer_calls, 2);
    assert!(
        task["_verdict_issue"]
            .as_str()
            .unwrap_or("")
            .contains("重写未落实复核判定")
    );
}

#[test]
fn fs_verify_004_seven_five_duplicate_option_guard_blocks_invalid_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let cfg = Settings::load(dir.path());
    let row = json!({"id": 103, "group_name": "测试"});
    let ctx = Review {
        cfg: &cfg,
        db: store.connection(),
        row: &row,
        index: 1,
        total: 1,
    };

    let q = json!({"image_catalog": [], "grading": {}, "answer_keys": []});
    let passage = "A lamp shines inside the cabin.";
    let mut task = json!({"type": "七选五", "targets": "36-37", "images": [],
        "_semantic_items":{"37":{"passage":passage}}});
    let disputes = json!({"37": {"letter": "A", "quote": passage, "reason": "semantic match"}});

    // Semantic verdict wants blank 37 -> A, which collides with blank 36 = A.
    let vote = || Ok(json!({"37": ["A", "语义一致", passage]}));
    let mut models = MockModels::new(vec![vote(), vote(), vote()], vec![]);
    let out = verdict::check(
        &ctx,
        &mut models,
        &q,
        &mut task,
        "第36题选 A，第37题选 B。",
        "36 A，37 B",
        &disputes,
    )
    .unwrap();
    assert!(out.is_none());
    assert_eq!(models.answer_calls, 0);
    assert!(
        task["_verdict_issue"]
            .as_str()
            .unwrap_or("")
            .contains("同一选项填入两个空")
    );
}

fn with_review(run: impl FnOnce(&Review<'_>)) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("review.db")).unwrap();
    run(&Review {
        cfg: &Settings::load(dir.path()),
        db: store.connection(),
        row: &json!({"id":120,"group_name":"合成群"}),
        index: 1,
        total: 1,
    });
}

fn warning(ctx: &Review) -> String {
    ctx.db
        .query_row(
            "SELECT text FROM events WHERE level='WARN' ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

fn marked(kind: &str, mark: &str) -> (Value, Value) {
    (
        json!({"image_catalog":[{"id":310,"image_number":1}],
        "grading":{"images":[{"message_id":310,"materials":[{"type":kind,
            "items":[{"number":39,"mark":"错","correction":mark}]}]}]}}),
        json!({"type":kind,"targets":"39","images":[1]}),
    )
}

#[test]
fn fs_verify_020_semantic_quote() {
    use answer_autopilot::{
        answer_flow::evidence::supporting_quote,
        brain::verdict::{messages, parse},
    };
    let printed = "The keeper’s lamp glowed “remark-\r\nably bright” after sunset";
    let quote = "the keeper's lamp glowed \"remarkably bright\" after sunset";
    let ours = [(39, "B".to_owned()), (40, "D".to_owned())].into();
    for kind in ["阅读理解", "七选五"] {
        let mut t = json!({"type":kind,"targets":"39","semantic_numbers":[39],
            "_semantic_items":{"39":{"passage":printed}}});
        let (prompt, quoted) = messages("", &json!({}), &t, &ours, &[], "", "", "");
        let content = prompt[1]["content"].as_str().unwrap();
        let example = content
            .split_once("只输出 JSON：")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        let template: Value = serde_json::from_str(example).unwrap();
        assert_eq!(template["39"]["quote"], "原文逐字引用");
        assert!(template["40"].get("quote").is_none());
        assert_eq!(template["39"].get("before").is_some(), kind == "七选五");
        assert!(content.contains("4 至 48") && content.contains("对学生说话"));
        let one = [(39, "B".to_owned())].into();
        let ballot = |reply: &str| parse(reply, &t, &one, &quoted, supporting_quote);
        let valid = ballot(
            &json!({"39":{"answer":"C","reason":"灯在日落后仍然明亮。","quote":quote}}).to_string(),
        );
        assert_eq!(valid["39"][2], printed);
        assert_eq!(supporting_quote(&json!({"passage":quote}), printed), quote);
        assert!(
            supporting_quote(
                &json!({"passage":printed}),
                &quote.replace("bright", "quiet")
            )
            .is_empty()
        );
        let missing = ballot(r#"{"39":{"answer":"C","reason":"灯依然亮着。"}}"#);
        for (reply, cause) in [
            ("文字", "没有 JSON"),
            ("{", "JSON 无效"),
            (r#"{"39":{"reason":"依据"}}"#, "没给答案"),
            (
                r#"{"39":{"answer":"C","quote":"four other unrelated words"}}"#,
                "引文在原文里找不到",
            ),
        ] {
            assert_eq!(ballot(reply)["_dropped"], json!([cause]));
        }
        assert_eq!(
            ballot(&json!({"39":{"answer":"C","quote":quote}}).to_string())["_dropped"],
            json!(["缺理由"])
        );
        with_review(|ctx| {
            let dispute = json!({"39":{"letter":"C","reason":"灯仍然亮着。","quote":printed}});
            // Thrown out twice, it leaves the answer alone and says why.
            let mut failed =
                MockModels::new(vec![Ok(missing.clone()), Ok(missing.clone())], vec![]);
            assert!(
                verdict::check(
                    ctx,
                    &mut failed,
                    &json!({}),
                    &mut t,
                    "选 B。",
                    "39 B",
                    &dispute
                )
                .unwrap()
                .is_none()
            );
            assert!(warning(ctx).contains("复核没给出判定（缺原文引文）"));
            assert_eq!((failed.verdict_calls, failed.answer_calls), (2, 0));
            // Thrown out once, it is cast again: three valid votes still have to agree.
            let against = json!({"39":["B","灯早就灭了。",printed]});
            for (last, calls, changed) in [(valid.clone(), 4, true), (against, 4, false)] {
                let mut model = MockModels::new(
                    vec![
                        Ok(missing.clone()),
                        Ok(valid.clone()),
                        Ok(valid.clone()),
                        Ok(last),
                    ],
                    vec![Ok("应选 C。\n【汇总】39 C".into())],
                );
                let out = verdict::check(
                    ctx,
                    &mut model,
                    &json!({}),
                    &mut t.clone(),
                    "选 B。",
                    "39 B",
                    &dispute,
                )
                .unwrap();
                assert_eq!((model.verdict_calls, out.is_some()), (calls, changed));
            }
            let mut model = MockModels::new(
                vec![Ok(valid.clone()), Ok(valid.clone()), Ok(valid)],
                vec![Ok("应选 C。\n【汇总】39 C".into())],
            );
            assert_eq!(
                verdict::check(
                    ctx,
                    &mut model,
                    &json!({}),
                    &mut t,
                    "选 B。",
                    "39 B",
                    &dispute
                )
                .unwrap()
                .as_deref(),
                Some("应选 C。\n【汇总】39 C")
            );
            assert_eq!((model.verdict_calls, model.answer_calls), (3, 1));
            let mut delivered = "应选 C。".to_owned();
            verdict::explain_paper_conflicts(ctx, &mut delivered, "39 C", &t).unwrap();
            assert_eq!(delivered, "应选 C。");
        });
    }
}

#[test]
fn fs_verify_027_vote_number_and_source_are_independent_requirements() {
    use answer_autopilot::{answer_flow::evidence::supporting_quote, brain::verdict::parse};

    let printed = "The birds flew south before winter";
    let other = "The boats sailed east at sunrise";
    let mut task = json!({"type":"阅读理解","targets":"39","images":[1],
        "_semantic_items":{"39":{"passage":printed},"40":{"passage":other}}});
    let ours = [(39, "B".to_owned())].into();
    let quoted = [39].into();
    let row = json!({"answer":"C","reason":"synthetic_reason","quote":printed});
    let ballot = |reply: Value| parse(&reply.to_string(), &task, &ours, &quoted, supporting_quote);
    for label in ["39", "第39题", "Q39", "第３９题", "第３9题"] {
        let vote = ballot(json!({(label):row}));
        assert_eq!(vote["39"][0], "C");
        assert_eq!(vote["39"][2], printed);
    }
    for label in ["3、9", "3-9", "第3题第9空", "40", "３39", "３、39", "٣、39"] {
        assert_eq!(
            ballot(json!({(label):row})),
            json!({"_dropped":["缺所问题号"]})
        );
    }
    for answer in [json!(["C"]), json!({"choice":"C"}), json!(true)] {
        let mut invalid = row.clone();
        invalid["answer"] = answer;
        assert_eq!(
            ballot(json!({"39":invalid})),
            json!({"_dropped":["答案格式无效"]})
        );
    }
    assert_eq!(
        ballot(json!({"39":{"reason":"synthetic_reason"}})),
        json!({"_dropped":["没给答案"]})
    );
    for quote in [other, "The birds flew", "The birds south before winter"] {
        let mut invalid = row.clone();
        invalid["quote"] = json!(quote);
        assert_eq!(
            ballot(json!({"39":invalid})),
            json!({"_dropped":["引文在原文里找不到"]})
        );
    }
    let expanded = "word ".repeat(49);
    assert!(supporting_quote(&json!({"passage":expanded}), &expanded).is_empty());
    assert!(
        supporting_quote(
            &json!({"passage":"The birds […] flew south before winter"}),
            printed
        )
        .is_empty()
    );

    let wrong_number = ballot(json!({"3、9":row}));
    with_review(|ctx| {
        let dispute = json!({"39":{"letter":"C","reason":"鸟群向南飞。","quote":printed}});
        let mut model = MockModels::new(vec![Ok(wrong_number.clone()), Ok(wrong_number)], vec![]);
        assert!(
            verdict::check(
                ctx,
                &mut model,
                &json!({}),
                &mut task,
                "选 B。",
                "39 B",
                &dispute
            )
            .unwrap()
            .is_none()
        );
        assert_eq!((model.verdict_calls, model.answer_calls), (2, 0));
        let message = warning(ctx);
        assert!(message.contains("复核没给出判定（缺所问题号）"));
        assert!(!message.contains("synthetic_reason"));
    });
}

#[test]
fn fs_verify_021_correction_majority() {
    for (kind, answer, quoted, reason, usable) in [
        (
            "阅读理解",
            "B",
            true,
            "鸟群飞向南方，A 却说它们留下了",
            true,
        ),
        ("七选五", "F", true, "鸟群飞向南方，A 却说它们留下了", true),
        (
            "完形填空",
            "C",
            true,
            "鸟群飞向南方，A 却说它们留下了",
            true,
        ),
        ("七选五", "F", false, "鸟群飞向南方，A 却说它们留下了", true),
        ("阅读理解", "B", false, "资料中的判定", false),
        ("阅读理解", "B", false, "", false),
    ] {
        with_review(|ctx| {
            let (q, mut t) = marked(kind, "A");
            let printed = "The birds flew south before winter";
            t["_semantic_items"] = json!({"39":{"passage":printed}});
            let vote = if quoted {
                answer_autopilot::brain::verdict::parse(
                    &json!({"39":{"answer":answer,"reason":reason,"quote":printed.to_lowercase()}})
                        .to_string(),
                    &t,
                    &[(39, answer.to_owned())].into(),
                    &[39].into(),
                    answer_autopilot::answer_flow::evidence::supporting_quote,
                )
            } else {
                json!({"39":[answer,reason]})
            };
            let mut model = MockModels::new(vec![Ok(vote.clone()), Ok(vote)], vec![]);
            let summary = format!("39 {answer}");
            let mut body = format!("鸟群迁徙，所以选 {answer}。");
            assert!(
                verdict::check(ctx, &mut model, &q, &mut t, &body, &summary, &json!({}))
                    .unwrap()
                    .is_none()
            );
            assert_eq!((model.verdict_calls, model.answer_calls), (2, 0));
            let original_warn = warning(ctx);
            verdict::explain_paper_conflicts(ctx, &mut body, &summary, &t).unwrap();
            let (_, last) = body.rsplit_once("\n\n").unwrap();
            assert!(last.starts_with(&format!("第39题你订正的是 A，我上面讲的是 {answer}。")));
            assert!(last.contains(&format!("还是 {answer} 更说得通")));
            assert!(!last.contains("拿不太准"));
            assert_eq!(last.contains(printed), quoted);
            if usable {
                assert!(last.contains(reason));
            } else {
                assert!(last.contains("理由就是上面讲的那几句。"));
            }
            assert!(last.contains(if quoted {
                "可以把这句原文拿去问问老师"
            } else {
                "可以拿这题去问问老师"
            }));
            assert_eq!(body.matches("你订正的是").count(), 1);
            for forbidden in [
                "待定",
                "复核",
                "投票",
                "判定",
                "模型",
                "系统",
                "程序",
                "作业帮",
                "资料",
                "你卷面上的订正",
                "现有依据还不能定论",
                "【汇总】",
            ] {
                assert!(!body.contains(forbidden));
            }
            let delivered = format!("{body}\n【汇总】{summary}");
            assert_eq!(
                answer_autopilot::segments::split_summary(&delivered),
                (body.as_str(), summary.as_str())
            );
            assert_eq!(
                warning(ctx),
                format!("答案核对：已向学生说明与订正不同：第39题（订正 A，讲 {answer}）")
            );
            let warnings: Vec<String> = ctx
                .db
                .prepare("SELECT text FROM events WHERE level='WARN' ORDER BY id")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(warnings, [original_warn, warning(ctx)]);
        });
    }
}

#[test]
fn fs_verify_022_uncertain_correction() {
    let vote = |letter| Ok(json!({"39":[letter,"这一句说的是先后顺序。"]}));
    for (ballots, final_letter) in [
        (vec![vote("B"), vote("C"), vote("D")], "B"),
        (vec![Err("离线".into()); 3], "B"),
        (vec![vote("B"), vote("B")], "D"),
    ] {
        with_review(|ctx| {
            let (q, mut t) = marked("阅读理解", "A");
            let all_failed = ballots.iter().all(Result::is_err);
            let mut model = MockModels::new(ballots, vec![]);
            let mut body = format!("这题选 {final_letter}。");
            assert!(
                verdict::check(
                    ctx,
                    &mut model,
                    &q,
                    &mut t,
                    "这题选 B。",
                    "39 B",
                    &json!({})
                )
                .unwrap()
                .is_none()
            );
            if all_failed {
                assert!(warning(ctx).contains("复核没给出判定（离线）"));
            }
            verdict::explain_paper_conflicts(ctx, &mut body, &format!("39 {final_letter}"), &t)
                .unwrap();
            assert!(body.contains(&format!("你订正的是 A，我上面是按 {final_letter} 讲的。")));
            assert!(body.contains("我拿不太准") && body.ends_with("以老师讲的为准。"));
            assert!(!body.contains("资料") && !body.contains("我又对着原文"));
            assert_eq!(
                warning(ctx),
                format!("答案核对：已向学生说明与订正不同：第39题（订正 A，讲 {final_letter}）")
            );
        });
    }
}

#[test]
fn fs_verify_023_private_conflicts() {
    for (source, final_letter) in [("key", "B"), ("semantic", "B"), ("correction", "A")] {
        with_review(|ctx| {
            let (mut q, mut t) = marked("阅读理解", "A");
            let mut disputes = json!({});
            if source != "correction" {
                q["grading"] = json!({});
            }
            if source == "key" {
                q["answer_keys"] = json!([{"image":1,"key":"39. A","student_key":{"39":"A"}}]);
            } else if source == "semantic" {
                disputes = json!({"39":{"letter":"A","reason":"另一种解读"}});
            }
            let vote = Ok(json!({"39":[final_letter,"这一句限定了方向。"]}));
            let mut model =
                MockModels::new(vec![vote; 2], vec![Ok("这题选 A。\n【汇总】39 A".into())]);
            let revised =
                verdict::check(ctx, &mut model, &q, &mut t, "这题选 B。", "39 B", &disputes)
                    .unwrap();
            assert_eq!(revised.is_some(), source == "correction");
            assert_eq!(
                model.verdict_calls,
                if source == "semantic" { 1 } else { 2 }
            );
            let draft = revised.as_deref().unwrap_or("这题选 B。\n【汇总】39 B");
            let (original, summary) = answer_autopilot::segments::split_summary(draft);
            let mut body = original.to_owned();
            verdict::explain_paper_conflicts(ctx, &mut body, summary, &t).unwrap();
            assert_eq!(body, original);
            assert!(!warning(ctx).contains("已向学生说明"));
        });
    }
}

#[test]
fn fs_verify_024_correction_chapter() {
    with_review(|ctx| {
        for (index, total, prefix) in [
            (1, 1, ""),
            (1, 2, "第一篇"),
            (2, 2, "第二篇"),
            (10, 11, "第十篇"),
            (11, 11, "第11篇"),
        ] {
            let review = Review {
                index,
                total,
                ..*ctx
            };
            for (vote, expected) in [
                (
                    json!(["A", "原句强调时间顺序"]),
                    "第2题你订正的是 C，我上面讲的是 A。我又对着原文看了一遍，还是 A 更说得通：原句强调时间顺序。如果老师讲的是 C，可以拿这题去问问老师，看看是哪里理解不一样。",
                ),
                (
                    json!(null),
                    "第2题你订正的是 C，我上面是按 A 讲的。这题我拿不太准，你把这段原文和 C、A 两个选项拿去问问老师，以老师讲的为准。",
                ),
            ] {
                let task = json!({"_paper_conflicts":{"2":{"mark":"C","vote":vote}}});
                let mut body = "这题选 A。".to_owned();
                verdict::explain_paper_conflicts(&review, &mut body, "2 A", &task).unwrap();
                assert_eq!(body, format!("这题选 A。\n\n{prefix}{expected}"));
                assert_eq!(
                    warning(&review),
                    format!("答案核对：已向学生说明与订正不同：{prefix}第2题（订正 C，讲 A）")
                );
            }
        }
    });
}

#[test]
fn fs_verify_025_unsettled_paper_rewrite() {
    let vote = |letter| Ok(json!({"39":[letter,"末句把范围缩小到了一个地点。"]}));
    let offline = || vec![Err("离线".to_owned()); 3];
    let original = "这题选 C。";
    let rewritten = "末句限定了地点，选 D。\n【汇总】39 D";

    for (votes, cause) in [
        (offline(), "复核没给出判定"),
        (vec![vote("C"), vote("D"), vote("B")], "意见不一"),
    ] {
        with_review(|ctx| {
            let (q, mut task) = marked("阅读理解", "D");
            let mut model = MockModels::new(votes, vec![Ok(rewritten.into())]);
            let result =
                verdict::check(ctx, &mut model, &q, &mut task, original, "39 C", &json!({}))
                    .unwrap();
            assert_eq!(result.as_deref(), Some(rewritten));
            assert_eq!(model.answer_calls, 1);
            assert_eq!(model.last_fixed["39"][0], "D");
            assert!(task["_paper_conflicts"].get("39").is_none());
            assert!(warning(ctx).contains(&format!("{cause}，按卷面红笔订正 D 重写讲解")));
        });
    }

    for (kind, mark, key, votes, attempts) in [
        ("阅读理解", "D", false, vec![vote("C"); 2], 0),
        ("阅读理解", "D", true, offline(), 0),
        ("完形填空", "D", false, offline(), 2),
        ("语法填空", "D", false, offline(), 0),
        ("阅读理解", "G", false, offline(), 0),
    ] {
        with_review(|ctx| {
            let (mut q, mut task) = marked(kind, mark);
            if key {
                q["answer_keys"] = json!([{"image":1,"key":"39. C","student_key":{"39":"C"}}]);
            }
            let mut model = MockModels::new(votes, vec![Ok("仍选 C。\n【汇总】39 C".into()); 2]);
            assert!(
                verdict::check(ctx, &mut model, &q, &mut task, original, "39 C", &json!({}))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(model.answer_calls, attempts);
            if attempts == 2 {
                assert_eq!(model.last_fixed["39"][0], "D");
                assert!(warning(ctx).contains("保留原讲解"));
            }
            let mut body = original.to_owned();
            verdict::explain_paper_conflicts(ctx, &mut body, "39 C", &task).unwrap();
            if kind == "语法填空" {
                assert_eq!(body, original);
            } else {
                assert!(body.contains(&format!("你订正的是 {mark}")));
                if model.verdict_calls == 2 {
                    assert!(body.contains("末句把范围缩小到了一个地点"));
                } else {
                    assert!(body.contains("我拿不太准"));
                }
            }
        });
    }

    // One located key and one majority must not mask a different question's empty ballot.
    with_review(|ctx| {
        let (mut q, mut task) = marked("七选五", "F");
        let items = q["grading"]["images"][0]["materials"][0]["items"]
            .as_array_mut()
            .unwrap();
        for n in [38, 40] {
            items.push(json!({"number":n,"mark":"错","correction":"A"}));
        }
        task["targets"] = json!("38,39,40");
        q["answer_keys"] = json!([{"image":1,"key":"38. B","student_key":{"38":"B"}}]);
        let final_text = "按三个空前后的指代依次选择。\n【汇总】38 B，39 F，40 D";
        let mut model = MockModels::new(
            vec![Ok(json!({"40":["D","指代相同。"]})); 3],
            vec![Ok(final_text.into())],
        );
        assert_eq!(
            verdict::check(
                ctx,
                &mut model,
                &q,
                &mut task,
                "",
                "38 B，39 C，40 D",
                &json!({})
            )
            .unwrap()
            .as_deref(),
            Some(final_text)
        );
        assert_eq!(model.last_fixed["39"][0], "F");
        assert!(task["_paper_conflicts"].get("39").is_none());
        assert_eq!(task["_paper_conflicts"]["38"]["mark"], "A");
        assert_eq!(task["_paper_conflicts"]["40"]["vote"][0], "D");
    });
}

#[test]
fn fs_verify_034_long_vote_reason_ends_at_a_complete_clause() {
    use answer_autopilot::brain::verdict::parse;

    let t = json!({"type":"完形填空","targets":"21"});
    let ours = [(21, "A".to_owned())].into();
    let reason = |text: &str| {
        let vote = parse(
            &json!({"21":{"answer":"A","reason":text}}).to_string(),
            &t,
            &ours,
            &Default::default(),
            |_, _| String::new(),
        );
        vote["21"][1].as_str().unwrap().to_owned()
    };
    let basis = "前文说他没有钱继续读书，".repeat(10);
    // The old limit of 120 characters stopped right before the meaning of D.
    let whole = format!("{basis}而 live out 表示实现梦想，和处境相反。");
    assert!(whole.chars().count() > 120);
    assert_eq!(reason(&whole), whole);
    let long = format!("{}；后一句{}", basis, "补充说明这个处境".repeat(30));
    assert_eq!(reason(&long), basis);
    let commas = format!("{}{}", basis, "补充说明这个处境".repeat(30));
    assert_eq!(reason(&commas), basis.trim_end_matches('，'));
}

#[test]
fn fs_verify_036_a_photo_reading_changes_the_answer_only_when_every_vote_agrees() {
    let dispute = json!({"39":{"letter":"A","quote":"a printed sentence","reason":"另一种解读","picture":true,"confirmed":true}});
    let votes = |letters: &[&str]| {
        letters
            .iter()
            .map(|l| Ok(json!({"39":[l,"这一句限定了方向。"]})))
            .collect::<Vec<_>>()
    };
    // Two votes for the answer settle it; anything short of three against keeps it.
    for (letters, calls, changed, upheld) in [
        (["A", "A", "A"], 3, true, false),
        (["A", "B", "A"], 3, false, false),
        (["B", "A", "B"], 3, false, true),
        (["B", "B", "A"], 2, false, true),
    ] {
        with_review(|ctx| {
            let (mut q, mut t) = marked("阅读理解", "A");
            q["grading"] = json!({});
            let mut model =
                MockModels::new(votes(&letters), vec![Ok("这题选 A。\n【汇总】39 A".into())]);
            let revised =
                verdict::check(ctx, &mut model, &q, &mut t, "这题选 B。", "39 B", &dispute)
                    .unwrap();
            assert_eq!(revised.is_some(), changed, "{letters:?}");
            assert_eq!(model.verdict_calls, calls, "{letters:?}");
            assert_eq!(model.answer_calls, usize::from(changed));
            assert_eq!(t["_picture_upheld"]["39"] == true, upheld, "{letters:?}");
        });
    }
    // A corrected question is judged on the correction alone.
    with_review(|ctx| {
        let (q, mut t) = marked("阅读理解", "C");
        let mut model = MockModels::new(votes(&["B", "B", "B"]), vec![]);
        verdict::check(ctx, &mut model, &q, &mut t, "这题选 B。", "39 B", &dispute).unwrap();
        let evidence = model.last_evidence.to_string();
        assert!(evidence.contains("手写订正为第39题 C"), "{evidence}");
        assert!(!evidence.contains("另一种原文解读"), "{evidence}");
    });
}

// AA-193, ticket 611: the matched key, the student and the draft all said D. The local
// review preferred B and a single vote rewrote the explanation.
#[test]
fn fs_verify_040_an_opinion_cannot_reopen_an_answer_the_paper_supports() {
    let passage = "Some bubbles act similarly, moving freely in broad regions";
    let dispute =
        json!({"3":{"letter":"B","quote":passage,"reason":"另一种解读","confirmed":true}});
    let vote = |letter: &str| Ok(json!({"3":[letter,"这一句说明了目的。",passage]}));
    let task = || json!({"type":"阅读理解","targets":"3","images":[1],"_semantic_items":{"3":{"passage":passage}}});
    with_review(|ctx| {
        for q in [
            json!({"answer_keys":[{"image":1,"key":"1.B；2.A；3.D；4.C","student_key":{"3":"D"},"passage":passage}]}),
            json!({"image_catalog":[{"id":8,"image_number":1}],"grading":{"images":[{"message_id":8,"image":1,"status":"GRADED",
                "materials":[{"type":"阅读理解","items":[{"number":"3","mark":"错","student":"A","correction":"D"}]}]}]}}),
        ] {
            let mut t = task();
            let mut model = MockModels::new(vec![vote("B"), vote("B"), vote("B")], vec![]);
            let out =
                verdict::check(ctx, &mut model, &q, &mut t, "这题选 D。", "3 D", &dispute).unwrap();
            assert!(out.is_none());
            assert_eq!((model.verdict_calls, model.answer_calls), (0, 0), "{q}");
            assert_eq!(t["_picture_upheld"]["3"], "source");
        }
        // Without such support every vote must agree, and the first one against ends it.
        for (votes, calls, changed) in [
            (["B", "B", "B"], 3, true),
            (["B", "D", "B"], 2, false),
            (["D", "B", "B"], 1, false),
        ] {
            let mut t = task();
            let mut model = MockModels::new(
                votes.iter().map(|l| vote(l)).collect(),
                vec![Ok("这题选 B。\n【汇总】3 B".into())],
            );
            let out = verdict::check(
                ctx,
                &mut model,
                &json!({}),
                &mut t,
                "这题选 D。",
                "3 D",
                &dispute,
            )
            .unwrap();
            assert_eq!(
                (model.verdict_calls, out.is_some()),
                (calls, changed),
                "{votes:?}"
            );
        }
    });
}

// AA-192, tickets 455 and 731: the red word beside a grammar blank never reached the check.
#[test]
fn fs_verify_041_a_readable_red_word_questions_a_grammar_answer() {
    let sheet = |red: &str, hint: &str| {
        json!({"image_catalog":[{"id":8,"image_number":1}],"grading":{"images":[{"message_id":8,"image":1,"status":"GRADED",
        "materials":[{"type":"语法填空","items":[{"number":"63","mark":"错","student":"which","correction":red,"hint":hint}]}]}]}})
    };
    let vote = || Ok(json!({"63":["and","祈使句加 and，后接结果。"]}));
    with_review(|ctx| {
        let task = || json!({"type":"语法填空","targets":"63","images":[1]});
        let mut model = MockModels::new(
            vec![vote(), vote(), vote()],
            vec![Ok("第63空填 and。\n【汇总】63 and".into())],
        );
        let out = verdict::check(
            ctx,
            &mut model,
            &sheet("and", ""),
            &mut task(),
            "第63空填 also。",
            "63 also",
            &json!({}),
        )
        .unwrap();
        assert_eq!(out.as_deref(), Some("第63空填 and。\n【汇总】63 and"));
        assert!(
            model
                .last_evidence
                .to_string()
                .contains("手写订正为第63题 and")
        );
        // Nothing to ask when the answer already fits, or when the handwriting is no answer.
        for (q, answer) in [
            (sheet("that", ""), "63 that/which"),
            (sheet("hwv", ""), "63 how"),
            (sheet("Which", "deliver"), "63 delivered"),
        ] {
            let mut model = MockModels::new(vec![], vec![]);
            assert!(
                verdict::check(
                    ctx,
                    &mut model,
                    &q,
                    &mut task(),
                    "讲解。",
                    answer,
                    &json!({})
                )
                .unwrap()
                .is_none()
            );
            assert_eq!(model.verdict_calls, 0, "{answer}");
        }
    });
}

// AA-194, tickets 592, 609 and 781: the grading pass reads a crossed-out letter as the
// correction about as often as the real one. Two further readings of the page decide.
/// Ticket 903, question 31: B in black crossed out, C in blue beside it, no red on the page. The
/// letter is an opinion for the judge; confirmed by solving the question from its print alone, it
/// stands like a red one. Either way a red letter or the judge can overrule it.
#[test]
fn fs_verify_047_another_pen_is_an_opinion_until_an_independent_solution_agrees() {
    let q = json!({"image_catalog":[{"id":8,"image_number":1}],"grading":{"images":[]}});
    let task = |seen: Value, pens: Value| json!({"type":"阅读理解","targets":"31","images":[1],"_red_seen":seen,"_pen_seen":pens});
    let vote = |letter: &str| Ok(json!({"31":[letter,"这一句给出了依据。"]}));
    let rewritten = || vec![Ok("这题选 C。\n【汇总】31 C".to_owned())];
    with_review(|ctx| {
        // Confirmed: no vote, the explanation follows the paper.
        let mut t = task(json!({"31":"C"}), json!({}));
        let mut model = MockModels::new(vec![], rewritten());
        let out = verdict::check(
            ctx,
            &mut model,
            &q,
            &mut t,
            "这题选 A。",
            "31 A",
            &json!({}),
        );
        assert!(out.unwrap().is_some());
        assert_eq!((model.verdict_calls, model.answer_calls), (0, 1));
        // An opinion: one vote for our answer ends it, and only three against change it. The
        // student is not told that they corrected it.
        for (votes, calls, changed) in [
            (vec!["A"], 1, false),
            (vec!["C", "A"], 2, false),
            (vec!["C", "C", "C"], 3, true),
        ] {
            let mut t = task(json!({}), json!({"31":"C"}));
            let mut model = MockModels::new(votes.iter().map(|l| vote(l)).collect(), rewritten());
            let out = verdict::check(
                ctx,
                &mut model,
                &q,
                &mut t,
                "这题选 A。",
                "31 A",
                &json!({}),
            );
            assert_eq!(
                (model.verdict_calls, out.unwrap().is_some()),
                (calls, changed),
                "{votes:?}"
            );
            assert!(model.last_evidence.to_string().contains("换了另一支笔"));
            assert!(t["_paper_conflicts"].is_null());
        }
        // The matched original key says C as well: its ordinary majority is enough. Where it backs
        // our answer, the judge is told so.
        let keyed = |letter: &str| {
            let mut q = q.clone();
            q["answer_keys"] = json!([{"image":1,"key":"1.B；2.X","student_key":{"31":letter},"passage":"a synthetic passage"}]);
            q
        };
        for (votes, changed) in [(["C", "C", "A"], true), (["C", "A", "A"], false)] {
            let mut t = task(json!({}), json!({"31":"C"}));
            let mut model = MockModels::new(votes.iter().map(|l| vote(l)).collect(), rewritten());
            let out = verdict::check(
                ctx,
                &mut model,
                &keyed("C"),
                &mut t,
                "这题选 A。",
                "31 A",
                &json!({}),
            );
            assert_eq!(out.unwrap().is_some(), changed, "{votes:?}");
        }
        let mut t = task(json!({}), json!({"31":"C"}));
        let mut model = MockModels::new(vec![vote("A")], vec![]);
        verdict::check(
            ctx,
            &mut model,
            &keyed("A"),
            &mut t,
            "这题选 A。",
            "31 A",
            &json!({}),
        )
        .unwrap();
        assert!(model.last_evidence.to_string().contains("原题第31题也是 A"));
        // Two opinions in one ballot: the question it lost is asked again, what it said on the
        // other is kept, and a failed call in between loses neither.
        let pair = |a: &str, b: &str| {
            Ok(json!({"30":[a,"这一句给出了依据。"],"31":[b,"这一句给出了依据。"]}))
        };
        let lost =
            || Ok(json!({"30":["D","这一句给出了依据。"],"_dropped":["引文在原文里找不到"]}));
        for (votes, calls, want) in [
            (
                vec![lost(), pair("B", "C"), pair("D", "C"), pair("D", "C")],
                4,
                "30 B，31 C",
            ),
            (
                vec![
                    lost(),
                    Err("HTTP_500".into()),
                    pair("D", "C"),
                    pair("D", "C"),
                ],
                4,
                "30 D，31 A",
            ),
        ] {
            let mut t = json!({"type":"阅读理解","targets":"30,31","images":[1],"_pen_seen":{"30":"D","31":"C"}});
            let mut model = MockModels::new(votes, vec![Ok(format!("讲解。\n【汇总】{want}"))]);
            verdict::check(
                ctx,
                &mut model,
                &q,
                &mut t,
                "讲解。",
                "30 B，31 A",
                &json!({}),
            )
            .unwrap();
            assert_eq!(model.verdict_calls, calls);
            let fixed = format!(
                "30 {}，31 {}",
                model.last_fixed["30"][0].as_str().unwrap(),
                model.last_fixed["31"][0].as_str().unwrap()
            );
            assert_eq!(fixed, want);
        }
        // It is never among the verified corrections, and a red letter goes before it.
        let t = task(json!({"31":"D"}), json!({"31":"C"}));
        assert_eq!(verdict::corrections(&q, &t, false), json!({"31":"D"}));
        let t = task(json!({}), json!({"31":"C"}));
        assert_eq!(verdict::corrections(&q, &t, true), json!({}));
        assert_eq!(verdict::corrections(&q, &t, false), json!({"31":"C"}));
    });
}

/// Ticket 903, question 31: passage C starts at the foot of one page and its questions stand on
/// the next. Only the second half was handed to the judge and the quotation check.
#[test]
fn fs_verify_048_a_passage_started_on_the_page_before_is_whole() {
    use answer_autopilot::answer_flow::evidence::{self, supporting_quote};
    let bank = "A. The first choice here\nB. The second choice here\nC. The third choice here\nD. The fourth choice here";
    let start = "Researchers found old bones beside a quiet river in the north. They cleaned every piece with care, and then the team";
    let rest = "compared the marks with teeth kept in the museum. The marks came from two hunters, and the second one arrived after the first had left the place.";
    let items = |before: &str, after: &str, images: Value| {
        let q = json!({"image_catalog":[{"id":1,"image_number":2,"text":before},{"id":2,"image_number":4,"text":after}]});
        let t = json!({"type":"阅读理解","targets":"28,29","images":images,"material":"old bones"});
        evidence::material_items(&q, &t, &["28".into(), "29".into()].into()).unwrap()
    };
    let page = |number: u32, passage: &str| {
        format!(
            "{number}. What is the writer like according to the text?\n{bank}\nC\n{passage}\n高二英语 第3页（共17页）"
        )
    };
    let next = |top: &str| {
        format!(
            "{top}\n28. What can we learn about the old bones?\n{bank}\n29. Which is the best title for the text?\n{bank}"
        )
    };
    // The questions run on: both questions get the passage from its first word.
    let whole = format!("{start}\n{rest}");
    let found = items(&page(27, start), &next(rest), json!([2, 4]));
    assert_eq!(found["28"]["passage"], json!(whole));
    assert_eq!(found["29"]["passage"], json!(whole));
    assert_eq!(found["29"].as_object().unwrap().len(), 3);
    // A sentence copied from the first half is in the print now.
    assert!(!supporting_quote(&found["29"], "old bones beside a quiet river").is_empty());
    // A few lines at the top of the page are a passage too once the rest is known.
    let found = items(
        &page(27, start),
        &next("compared the marks with teeth."),
        json!([2, 4]),
    );
    assert!(
        found["28"]["passage"]
            .as_str()
            .unwrap()
            .starts_with("Researchers")
    );
    // The number before the heading misread: the sentence cut in two still ties the halves.
    let found = items(&page(21, start), &next(rest), json!([2, 4]));
    assert_eq!(found["28"]["passage"], json!(whole));
    // Another passage altogether: other numbers and a finished sentence, or its own heading.
    let closed =
        "Researchers found old bones beside a quiet river in the north. They cleaned every piece.";
    let other = "Walking to school is good for children, and many parents now agree with it. The town has built wide paths, so nobody has to cross a busy road any more.";
    for (before, top) in [
        (page(21, closed), other.to_owned()),
        (page(21, start), other.to_owned()),
        (page(21, closed), rest.to_owned()),
        (page(27, start), format!("D\n{other}")),
    ] {
        let found = items(&before, &next(&top), json!([2, 4]));
        let passage = found["28"]["passage"].as_str().unwrap();
        assert!(!passage.contains("Researchers"), "{passage}");
    }
    // The student's letter beside the last question is no heading, and its options no passage.
    let marked = format!(
        "{bank}\n26. Why did the author leave the city?\nC\n{bank}\n高二英语 第3页（共17页）"
    );
    let found = items(&marked, &next("高二英语 第4页（共17页）"), json!([2, 4]));
    assert!(
        found.get("28").is_none() && found.get("27").is_none(),
        "{found}"
    );
    let marked = marked.replace("26. Why", "27. Why");
    assert!(
        items(&marked, &next("高二英语 第4页"), json!([2, 4]))
            .get("28")
            .is_none()
    );
    // Both cut a sentence in two, but the numbers say otherwise: sent in reverse, the same page
    // again, a page left out between them.
    for (last, sure) in [(31, false), (29, false), (21, true)] {
        let before = match sure {
            true => format!("{}. What is it?\n{bank}\n{}", last - 1, page(last, start)),
            false => page(last, start),
        };
        let found = items(&before, &next(rest), json!([2, 4]));
        assert_eq!(found["28"]["passage"], json!(rest), "{last}");
    }
    // With a line or two on its own page the question waits for a better source: the cleaned
    // text of the same page reads an option differently, and neither is thrown out for it.
    let q = json!({"image_catalog":[{"id":1,"image_number":2,"text":page(27, start)},{"id":2,"image_number":4,"text":next("compared the marks with teeth.")}],
        "cleaned_images":[{"image":4,"text":next("compared the marks with teeth.").replace("first choice", "flrst choice")}]});
    let t = json!({"type":"阅读理解","targets":"28","images":[2,4],"material":"old bones"});
    let found = evidence::material_items(&q, &t, &["28".into()].into()).unwrap();
    assert!(
        found["28"]["passage"]
            .as_str()
            .unwrap()
            .starts_with("Researchers")
    );
    // The number of the first question was not read: 27, then 29.
    let found = items(
        &format!("26. What is it?\n{bank}\n{}", page(27, start)),
        &next(rest).replace("28. What", "What"),
        json!([2, 4]),
    );
    assert!(
        found["29"]["passage"].as_str().unwrap().starts_with(&whole),
        "{found}"
    );
    // A page the task does not name is left alone.
    let found = items(&page(27, start), &next(rest), json!([4]));
    assert_eq!(found["28"]["passage"], json!(rest));
}

#[test]
fn fs_verify_044_a_correction_read_twice_decides_and_a_misreading_is_dropped() {
    let q = json!({"image_catalog":[{"id":8,"image_number":1}],"grading":{"images":[{"message_id":8,"image":1,"status":"GRADED",
        "materials":[{"type":"阅读理解","items":[{"number":"2","mark":"错","student":"A","correction":"C"}]}]}]}});
    let task = |seen: Value| json!({"type":"阅读理解","targets":"2","images":[1],"_red_seen":seen});
    let vote = |letter: &str| Ok(json!({"2":[letter,"这一句给出了原因。"]}));
    let rewritten = || vec![Ok("这题选 C。\n【汇总】2 C".to_owned())];
    with_review(|ctx| {
        // Both readings see C: the explanation follows the paper and no judge is asked.
        let mut t = task(json!({"2":"C"}));
        let mut model = MockModels::new(vec![], rewritten());
        let out =
            verdict::check(ctx, &mut model, &q, &mut t, "这题选 A。", "2 A", &json!({})).unwrap();
        assert_eq!(out.as_deref(), Some("这题选 C。\n【汇总】2 C"));
        assert_eq!((model.verdict_calls, model.answer_calls), (0, 1));
        assert_eq!(model.last_fixed["2"][0], "C");
        assert!(warning(ctx).contains("两次看原图都读到订正 C"));
        // Both readings see our own letter, or no rewritten letter: nothing to settle.
        for seen in ["A", "-"] {
            let mut t = task(json!({"2":seen}));
            let mut model = MockModels::new(vec![], vec![]);
            assert!(
                verdict::check(ctx, &mut model, &q, &mut t, "这题选 A。", "2 A", &json!({}))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(model.verdict_calls, 0, "{seen}");
            assert!(
                t["_paper_conflicts"].is_null(),
                "the student is not told of a correction nobody saw"
            );
        }
        // A matched key decides which way the paper counts.
        let keyed = |student: &str| {
            let mut q = q.clone();
            q["answer_keys"] = json!([{"image":1,"key":"1.B；2.X","student_key":{"2":student},"passage":"a synthetic passage"}]);
            q
        };
        // The key backs our A against the red C: the judge is asked, and two votes keep A.
        let mut t = task(json!({"2":"C"}));
        let mut model = MockModels::new(vec![vote("A"), vote("A")], vec![]);
        let out = verdict::check(
            ctx,
            &mut model,
            &keyed("A"),
            &mut t,
            "这题选 A。",
            "2 A",
            &json!({}),
        )
        .unwrap();
        assert_eq!(
            (model.verdict_calls, model.answer_calls, out.is_some()),
            (2, 0, false)
        );
        // The key and the red C agree against our A: rewritten without a vote.
        let mut t = task(json!({"2":"C"}));
        let mut model = MockModels::new(vec![], rewritten());
        let out = verdict::check(
            ctx,
            &mut model,
            &keyed("C"),
            &mut t,
            "这题选 A。",
            "2 A",
            &json!({}),
        )
        .unwrap();
        assert_eq!((model.verdict_calls, out.is_some()), (0, true));
        // Beside a firm correction, another question's second opinion still needs every vote.
        let both = json!({"image_catalog":[{"id":8,"image_number":1}],"grading":{"images":[{"message_id":8,"image":1,"status":"GRADED",
            "materials":[{"type":"阅读理解","items":[{"number":"2","mark":"错","student":"A","correction":"C"},{"number":"4","mark":"错","student":"B","correction":"D"}]}]}]}});
        let opinion = json!({"3":{"letter":"B","quote":"a printed sentence","reason":"另一种解读","confirmed":true}});
        let mut t = json!({"type":"阅读理解","targets":"2-4","images":[1],"_red_seen":{"2":"C"},"_semantic_items":{"3":{"passage":"a printed sentence"}}});
        let ballot = |three: &str, four: &str| {
            Ok(
                json!({"3":[three,"这一句给出了原因。","a printed sentence"],"4":[four,"这一句给出了原因。"]}),
            )
        };
        let mut model = MockModels::new(
            vec![ballot("B", "D"), ballot("B", "D"), ballot("D", "D")],
            vec![Ok("讲解。\n【汇总】2 C，3 D，4 D".into())],
        );
        verdict::check(
            ctx,
            &mut model,
            &both,
            &mut t,
            "讲解。",
            "2 A，3 D，4 A",
            &opinion,
        )
        .unwrap();
        assert_eq!(
            model.verdict_calls, 3,
            "two votes do not settle the opinion on question 3"
        );
        assert_eq!(
            (
                &model.last_fixed["2"][0],
                &model.last_fixed["3"][0],
                &model.last_fixed["4"][0]
            ),
            (&json!("C"), &json!("D"), &json!("D"))
        );
        // The readings differ: the first one is an opinion, and every vote must back it.
        for (votes, changed) in [(["C", "C", "A"], false), (["C", "C", "C"], true)] {
            let mut t = task(json!({"2":""}));
            let mut model = MockModels::new(votes.iter().map(|l| vote(l)).collect(), rewritten());
            let out = verdict::check(ctx, &mut model, &q, &mut t, "这题选 A。", "2 A", &json!({}))
                .unwrap();
            assert_eq!(
                (model.verdict_calls, out.is_some()),
                (3, changed),
                "{votes:?}"
            );
            assert!(t["_paper_conflicts"].is_null());
        }
    });
}

// AA-194, ticket 588: the judge reads text only and upheld a blank the photo shows elsewhere.
#[test]
fn fs_verify_045_two_readings_of_the_photo_settle_a_grammar_blank() {
    let dispute = json!({"1":{"letter":"and","quote":"study the local culture and create","reason":"横线在两个动词之间","picture":true,"confirmed":true,"twice":true,"direct":true}});
    with_review(|ctx| {
        let mut t = json!({"type":"语法填空","targets":"1","images":[1]});
        let mut model = MockModels::new(vec![], vec![Ok("第1空填 and。\n【汇总】1 and".into())]);
        let out = verdict::check(
            ctx,
            &mut model,
            &json!({}),
            &mut t,
            "第1空填 study。",
            "1 study",
            &dispute,
        )
        .unwrap();
        assert_eq!(out.as_deref(), Some("第1空填 and。\n【汇总】1 and"));
        assert_eq!((model.verdict_calls, model.answer_calls), (0, 1));
        assert_eq!(model.last_fixed["1"][0], "and");
    });
}
