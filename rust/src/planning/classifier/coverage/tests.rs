use super::*;

fn batch() -> (Value, Value, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut photos=["阅读理解","语法填空","七选五"].into_iter().enumerate().map(|(i,kind)|json!({"id":10+i,"question_id":7,"role":"student","kind":"image","image_number":i+1,"text":kind})).collect::<Vec<_>>();
    for p in &mut photos {
        let path = dir.path().join(format!("page-{}", p["id"]));
        std::fs::write(&path, s(&p["text"])).unwrap();
        p["image_path"] = json!(path);
    }
    let mut parts = photos.clone();
    parts.insert(
        1,
        json!({"id":30,"question_id":7,"role":"student","kind":"text","text":"帮我讲下这几个错题"}),
    );
    let q = json!({"id":7,"parts":parts,"image_catalog":photos,"reading":{"find_wrong":true},
    "grading":{"status":"PARTIAL","images":[
      {"status":"GRADED","message_id":10,"materials":[{"type":"阅读理解","items":[{"number":"8","mark":"对"},{"number":"9","mark":"错"}]}]},
      {"status":"GRADED","message_id":11,"materials":[{"type":"语法填空","items":[{"number":"8","mark":"未批改"},{"number":"11","mark":"错"}]}]},
      {"status":"FAILED","message_id":12}
    ]}});
    let plan = json!({"type":"阅读理解","targets":"9,11","tasks":[
        {"type":"阅读理解","images":[1],"targets":"9","focus":"不泄露答案"},
        {"type":"语法填空","images":[2],"targets":"11"}],
        "context_plan":{"scope":"specific","source_question_ids":[3]}});
    (q, plan, dir)
}

fn check(p: &Value, _: &[u8]) -> Option<Review> {
    let (kind, numbers) = match p["image_number"].as_i64()? {
        1 => ("阅读理解", vec![8, 9]),
        2 => ("语法填空", vec![8, 10, 11]),
        3 => ("七选五", vec![31, 32, 33, 34, 35]),
        _ => panic!("not a current page"),
    };
    Some(Review {
        kind,
        numbers: numbers.into_iter().collect(),
    })
}

#[test]
fn fs_ticket_101_ungraded_last_photo_and_two_corrected_pages_survive_final_plan() {
    let (q, mut plan, _dir) = batch();
    let old = q.clone();
    assert_eq!(complete(&q, &mut plan, check).len(), 3);
    let saved = plan.clone();
    assert!(complete(&q, &mut plan, check).is_empty());
    assert_eq!(plan, saved);
    assert_eq!(q, old);
    assert_eq!(plan["context_plan"]["source_question_ids"], json!([3, 7]));
    assert_eq!(plan["tasks"][0]["targets"], "8,9");
    assert_eq!(plan["tasks"][0]["local_review"], json!([8]));
    assert_eq!(plan["tasks"][1]["targets"], "8,10,11");
    assert_eq!(plan["tasks"][2]["images"], json!([3]));
    assert_eq!(plan["tasks"][2]["type"], "七选五");
    assert_eq!(plan["tasks"][2]["targets"], "31,32,33,34,35");
    assert_eq!(items(&plan["tasks"]).len(), 3);
}

#[test]
fn fs_ticket_102_only_general_correction_requests_can_widen_scope() {
    let (q, mut plan, _dir) = batch();
    let original = plan.clone();
    let skip = |_: &Value, _: &[u8]| -> Option<Review> { panic!("should not read a photo") };
    for words in [
        "只讲错题",
        "这俩错题",
        "错题里第9题",
        "我圈出的错题",
        "错的不用讲了",
        "只分析阅读错题",
        "选错的红笔题",
        "那几道错题",
        "帮我讲讲最后那张的错题",
        "《旅行》的错题",
        "这两页的错题",
    ] {
        let mut copy = q.clone();
        copy["parts"][1]["text"] = words.into();
        assert!(complete(&copy, &mut plan, skip).is_empty(), "{words}");
    }
    for flag in [
        json!({"skip":[9]}),
        json!({"writing":true}),
        json!({"explain":[3]}),
        json!({"resend":true}),
        json!({"scoped_skip":{"numbers":[3]}}),
    ] {
        let mut copy = q.clone();
        copy["reading"]
            .as_object_mut()
            .unwrap()
            .extend(flag.as_object().unwrap().clone());
        assert!(complete(&copy, &mut plan, skip).is_empty());
    }
    let mut copy = q.clone();
    copy["parts"][1]["quoted"] = json!({"question_id":1});
    assert!(complete(&copy, &mut plan, skip).is_empty());
    copy = q;
    copy["context_plan"] = json!({"remaining_makeup":true});
    assert!(complete(&copy, &mut plan, skip).is_empty());
    assert_eq!(plan, original);
}

#[test]
fn fs_ticket_103_previous_grades_history_and_full_tasks_keep_their_scope() {
    let (mut q, mut plan, _dir) = batch();
    q["grading"]["images"][0]["materials"][0]["verified_wrong"] = json!(["9"]);
    q["grading"]["images"][1]["original_review"] = true.into();
    let mut older = q["image_catalog"][0].clone();
    older["id"] = 33.into();
    older["question_id"] = 6.into();
    older["image_number"] = 4.into();
    q["image_catalog"].as_array_mut().unwrap().push(older);
    q["image_catalog"].as_array_mut().unwrap().push(json!({"id":10,"question_id":7,"role":"student","kind":"image","image_number":5,"text":"阅读理解"}));
    let mut calls = 0;
    assert_eq!(
        complete(&q, &mut plan, |p, _| {
            calls += 1;
            assert_eq!(p["image_number"], 3);
            Some(Review {
                kind: "七选五",
                numbers: BTreeSet::new(),
            })
        })
        .len(),
        1
    );
    assert_eq!(calls, 1);
    assert_eq!(plan["tasks"][0]["targets"], "9");
    assert_eq!(plan["tasks"][1]["targets"], "11");
    assert_eq!(plan["tasks"][2]["targets"], "全部");
    assert!(
        complete(&q, &mut plan, |_, _| Some(Review {
            kind: "七选五",
            numbers: BTreeSet::new()
        }))
        .is_empty()
    );
}

#[test]
fn fs_ticket_104_a_reposted_photo_keeps_the_planned_copy_and_reviewed_scope() {
    let (mut q, mut plan, dir) = batch();
    let mut later = q["image_catalog"][0].clone();
    let path = dir.path().join("later");
    std::fs::copy(later["image_path"].as_str().unwrap(), &path).unwrap();
    later["image_path"] = json!(path);
    later["id"] = 77.into();
    later["image_number"] = 4.into();
    q["parts"].as_array_mut().unwrap().push(later.clone());
    q["image_catalog"].as_array_mut().unwrap().push(later);
    plan["tasks"][0]["images"] = json!([4]);
    plan["tasks"][0]["targets"] = "8,9".into();
    let saved = plan.clone();
    let probe = |p: &Value, _: &[u8]| {
        assert_ne!(p["image_number"], 1);
        (p["image_number"] == 4).then_some(Review {
            kind: "阅读理解",
            numbers: BTreeSet::from([8]),
        })
    };
    assert!(complete(&q, &mut plan, probe).is_empty());
    assert_eq!(saved, plan);
    plan["tasks"][0]["targets"] = "9".into();
    q["grading"]["images"][0]["original_review"] = true.into();
    assert!(complete(&q, &mut plan, probe).is_empty());
    q["grading"]["images"][0]["original_review"] = false.into();
    plan["context_plan"]["coverage"] = json!([{"image":1,"note":"重复"}]);
    assert_eq!(complete(&q, &mut plan, probe).len(), 1);
    assert_eq!(plan["tasks"][0]["targets"], "8,9");
    assert_eq!(items(&plan["tasks"]).len(), 2);
}
