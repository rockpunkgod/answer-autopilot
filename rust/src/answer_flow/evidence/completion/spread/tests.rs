use super::*;
use crate::answer_flow::{evidence, semantic::ballot};

fn sample() -> (Value, Value) {
    let prose="We found 16 tracks along the dark path and counted 15 hills.
During the ___17___ hike, the ____18____ valley suddenly became noisy. A train passed over the bridge.
Everyone 19 to watch it. We waited for the last carriage to leave.
At last the earlier silence returned and we could 20 the water again.";
    let table = "17. A. first B. late C. hard D. short
18.. busy B. uneven C. sunny . quiet
19. A. raced B. stopped  talked D. called
20. A. see B. smell C. taste D. hear";
    let q = json!({"image_catalog":[
        {"image_number":2,"question_id":37,"id":92,"text":table},
        {"image_number":1,"question_id":37,"id":91,"text":prose}],
        "grading":{"images":[
        {"message_id":91,"image":1,"status":"GRADED","materials":[{"type":"完形填空","items":[
            {"number":"18","before":"hike, the","after":"valley suddenly became noisy."}]}]},
        {"message_id":92,"image":2,"status":"GRADED","materials":[{"type":"完形填空","items":[
            {"number":18,"before":"A. busy B. uneven C. sunny","after":"D. quiet","student":"A","mark":"未批改","correction":"unseen_mark"}]}]}]},
        "search_result":{"answer":"private_key_text","analysis":"private_explanation_text"}});
    let t = json!({"type":"完形填空","images":[1,2],"targets":"18、19"});
    (q, t)
}
fn items(q: &Value, t: &Value) -> Value {
    cloze_items(
        q,
        t,
        &BTreeSet::from(["18".to_owned(), "19".to_owned()]),
        false,
    )
    .unwrap()
}
#[test]
fn fs_verify_029_recover_each_printed_blank_from_the_local_run() {
    let (mut q, t) = sample();
    let local = items(&q, &t);
    assert_eq!(
        local["18"]["options"],
        json!({"A":"busy","B":"uneven","C":"sunny","D":"quiet"})
    );
    assert_eq!(local["19"]["options"]["C"], "talked");
    let body = s(&local["18"], "passage");
    assert!(body.contains("earlier silence returned") && !body.contains("16 tracks"));
    assert_eq!(body.matches("____").count(), 1);
    assert!(s(&local["18"], "stem").contains("… hike, the ____ valley"));
    let checked =
        evidence::material_items(&q, &t, &BTreeSet::from(["18".into(), "19".into()])).unwrap();
    assert_eq!(checked, local);
    for rotate in [false, true] {
        let b = ballot::prepare(&checked, "offline", rotate).unwrap();
        let prompt = b.request.to_string();
        assert!(prompt.contains("quiet") && prompt.contains("earlier silence returned"));
        for hidden in [
            "unseen_mark",
            "private_key_text",
            "private_explanation_text",
            "未批改",
        ] {
            assert!(!prompt.contains(hidden));
        }
    }
    assert!(cloze_option_line("A. busy B. uneven C. sunny", "D. quiet"));
    assert!(!cloze_option_line(
        "hike, the",
        "valley suddenly became noisy."
    ));
    q["grading"] = Value::Null;
    assert_eq!(items(&q, &t), local);
    assert_eq!(
        items(&q, &json!({"type":"完形填空","images":[2]})),
        json!({})
    );
    assert_eq!(
        items(&q, &json!({"type":"完形填空","images":[1]})),
        json!({})
    );
}

#[test]
fn fs_verify_030_reject_cross_paper_or_inconsistent_cells() {
    let (q, t) = sample();
    let mut changes = Vec::new();
    let mut other = q.clone();
    other["image_catalog"][0]["question_id"] = json!(51);
    changes.push(other);
    let mut duplicate = q.clone();
    duplicate["image_catalog"]
        .as_array_mut()
        .unwrap()
        .push(q["image_catalog"][0].clone());
    changes.push(duplicate);
    let mut conflicting = q.clone();
    conflicting["grading"]["images"][1]["materials"][0]["items"][0]["after"] = "D. narrow".into();
    changes.push(conflicting);
    for (from, to) in [
        ("B. uneven", "C. uneven"),
        ("C. sunny", "C."),
        ("busy", "busy place"),
        ("quiet", "busy"),
        ("C. sunny . quiet", "C. sunny D. wide"),
        ("19. A.", "29. A."),
        ("18..", "Answer Key\n18.."),
    ] {
        let mut other = q.clone();
        other["image_catalog"][0]["text"] =
            s(&q["image_catalog"][0], "text").replace(from, to).into();
        changes.push(other);
    }
    for (i, invalid) in changes.iter().enumerate() {
        assert!(items(invalid, &t).get("18").is_none(), "case {i}");
    }
    let mut wrong_id = q.clone();
    let record = &mut wrong_id["grading"]["images"][1];
    record["message_id"] = 123.into();
    record["materials"][0]["items"][0]["after"] = "D. narrow".into();
    assert_eq!(items(&wrong_id, &t)["18"]["options"]["D"], "quiet");
}

#[test]
fn fs_verify_031_old_parser_and_damaged_labels_obey_paper_boundaries(){
    let (mut q,t)=sample();
    let first=&mut q["image_catalog"][1]["text"];
    *first=first.as_str().unwrap().split_once('\n').unwrap().1.replace('_',"").into();
    let second=&mut q["image_catalog"][0]["text"];
    *second=second.as_str().unwrap().replace("18.. busy","18. A. busy").replace(". quiet","D. quiet").into();
    assert!(items(&q,&t).get("18").is_some());
    let mut wrong=q.clone();
    wrong["image_catalog"][1]["question_id"]=json!(94);
    assert!(items(&wrong,&t).get("18").is_none());
    let mut named=q.clone();
    named["grading"]["images"][0]["materials"][0]["material"]="第一篇".into();
    named["grading"]["images"][1]["materials"][0]["material"]="第二篇".into();
    assert!(items(&named,&t).get("18").is_none());
    let (mut raw,t)=sample();
    raw["grading"]=Value::Null;
    let old=s(&raw["image_catalog"][0],"text").to_owned();
    for (line,expected)in [
        ("18. A. look B. put C. take off",None),
        ("18. A. look B. put C. take off\nD. move",Some(("take off","move"))),
        ("18. A. look B. put C. take  move",Some(("take","move"))),
        ("18. A. look B. put C. take . move",Some(("take","move"))),
        ("18. A. look B. put C. take D. move\nD. wait",None)
    ]{
        raw["image_catalog"][0]["text"]=old.replace("18.. busy B. uneven C. sunny . quiet",line).into();
        let found=items(&raw,&t);
        if let Some((c,d))=expected{
            assert_eq!(found["18"]["options"]["C"],c);
            assert_eq!(found["18"]["options"]["D"],d);
        }else{assert!(found.get("18").is_none(),"{line}");}
    }
}

#[test]
fn fs_verify_032_split_options_are_not_a_second_sentence(){
    let (mut q,t)=sample();
    let mut rows=items(&q,&t);
    let item=&mut q["grading"]["images"][1]["materials"][0]["items"][0];
    item["located"]=true.into();
    item["options"]=rows["18"]["options"].clone();
    assert_eq!(items(&q,&t),rows);
    let bad=json!({"A":"busy","B":"uneven","C":"sunny","E":"quiet"});
    assert!(!truthy(&options(&bad)));
    q["grading"]["images"][1]["materials"][0]["items"][0]["options"]=bad;
    assert_eq!(items(&q,&t),rows);
    rows["18"]["stem"]="The valley became ____ after the sound.".into();
    rows["18"]["passage"]="The valley became ____ after the sound. The former silence returned later.".into();
    let clue=change_focus(&rows["18"]).unwrap();
    assert!(clue.contains("变化的结果")&&!clue.contains("变化前"));
    assert!(change_focus(&rows["19"]).is_none());
}

