use answer_autopilot::{
    config::Settings,
    local_intent::LocalModel,
    question_context,
    store::{Store, rows},
    worker,
};
use rusqlite::params;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

struct RecordedThanks;
impl LocalModel for RecordedThanks {
    fn model(&self) -> &str {
        "offline"
    }
    fn chat(
        &self,
        body: &Value,
        _: Option<Duration>,
        _: Option<Duration>,
    ) -> Result<Value, String> {
        let response = if body["format"]["properties"]["category"].is_object() {
            json!({"category":7})
        } else {
            json!({"ack_only":true,"writing":false,"find_wrong":false,"knows_result":false,
                "asks_meaning":false,"material_study_only":false,"draft_requested":false})
        };
        Ok(json!({"done":true,"message":{"content": response.to_string()}}))
    }
}

fn replay(case: &Value, status: &str) -> (Value, Value) {
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let st = Settings::load(tempfile::tempdir().unwrap().path());
    let prior = &case["prior"];
    let current = &case["current"];
    let db = store.connection();
    db.execute("INSERT INTO questions(id,group_name,student,kind,created_at,sent_at,answer,status) VALUES(?,?,?,?,?,?,?,'SENT')",
        params![prior["id"].as_i64(), prior["group_name"].as_str(),prior["student"].as_str(),prior["kind"].as_str(),prior["created_at"].as_str(),prior["sent_at"].as_str(),prior["answer"].as_str()]).unwrap();
    if prior["answer_messages"].is_array() {
        db.execute(
            "UPDATE questions SET answer_messages=?,sent_segments=? WHERE id=?",
            params![
                prior["answer_messages"].to_string(),
                prior["answer_messages"].as_array().unwrap().len() as i64,
                prior["id"].as_i64()
            ],
        )
        .unwrap();
    }
    for p in prior["parts"].as_array().into_iter().flatten() {
        db.execute("INSERT INTO messages(id,group_name,sender,side,role,kind,text,quote,seen_at,question_id) VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![p["id"].as_i64(),prior["group_name"].as_str(),p["sender"].as_str(),p["side"].as_str(),p["role"].as_str(),p["kind"].as_str(),p["text"].as_str(),p["quote"].as_str(),prior["created_at"].as_str(),prior["id"].as_i64()]).unwrap();
    }
    let id = current["id"].as_i64().unwrap();
    let at =
        answer_autopilot::cursor::ledger::event_timestamp(current["created_at"].as_str().unwrap())
            .unwrap();
    db.execute("INSERT INTO questions(id,group_name,student,created_at,updated_at,status) VALUES(?,?,?,?,?,?)",
        params![id,current["group_name"].as_str(),current["student"].as_str(),current["created_at"].as_str(),at,status]).unwrap();
    for (i, word) in case["words"].as_array().unwrap().iter().enumerate() {
        let quote = (i == 0 && current["quote"].is_object()).then(|| current["quote"].to_string());
        db.execute("INSERT INTO messages(id,group_name,sender,side,role,kind,text,quote,seen_at,question_id) VALUES(?,?,?,'left','student','text',?,?,?,?)",
            params![current["parts"][i]["id"].as_i64(),current["group_name"].as_str(),current["student"].as_str(),word.as_str(),quote,current["created_at"].as_str(),id]).unwrap();
    }
    let mut row = rows(db, "SELECT * FROM questions WHERE id=?", [id])
        .unwrap()
        .pop()
        .unwrap();
    let material = question_context::before_photo_reviews(&store, &row, "助教", 1500).unwrap();
    let mut q = json!({"id":id,"parts":material.parts,"history":material.history,"image_catalog":material.catalog});
    let _ = worker::begin(
        &mut store,
        &st,
        &mut row,
        &mut q,
        &RecordedThanks,
        at + 121.,
    )
    .unwrap();
    (
        q,
        rows(
            store.connection(),
            "SELECT * FROM questions WHERE id=?",
            [id],
        )
        .unwrap()
        .pop()
        .unwrap(),
    )
}

#[test]
fn fs_ticket_010_requested_material_survives_both_thanks_decisions() {
    let mut case = json!({
        "prior":{"id":1,"group_name":"组一","student":"学生甲","kind":"其他英语问题",
            "created_at":"2026-01-01T09:00:00+09:00","sent_at":"2026-01-01T09:15:00+09:00",
            "answer":"我先讲 expand。把剩下想讲的单词发给我，我接着讲。"},
        "current":{"id":2,"group_name":"组一","student":"学生甲","created_at":"2026-01-01T09:40:00+09:00"},
        "words":["retain","remain","@甲老师"]
    });
    case["prior"]["parts"] = json!([
        {"id":10,"side":"left","role":"student","sender":"学生甲","kind":"text","text":"请讲这些词考试里怎么用"},
        {"id":11,"side":"right","role":"self","sender":"","kind":"text","text":"老师讲过的别题"},
        {"id":12,"side":"left","role":"student","sender":"学生乙","kind":"text","text":"另一位同学的请求"},
        {"id":13,"side":"left","role":"record","sender":"学生甲","kind":"text","text":"转发的内容"},
        {"id":14,"side":"left","role":"student","sender":"学生甲","kind":"text","text":"别人的段落","quote":"{}"}
    ]);
    let assert_plan = |fixture: &Value| {
        let (q, row) = replay(fixture, "READY");
        assert_eq!(row["status"], "CLASSIFYING");
        assert_eq!(q["reading"]["ack_only"], false);
        assert_eq!(q["intent"]["category"], 3);
        assert_eq!(q["intent"]["action"], "PLAN");
        let b = &q["intent"]["requested_material"];
        assert_eq!(b["source_question_id"], fixture["prior"]["id"]);
        assert_eq!(b["student_requests"].as_array().unwrap().len(), 1);
        assert!(
            fixture["prior"]["answer"]
                .as_str()
                .unwrap()
                .contains(b["invitation"].as_str().unwrap())
        );
        let stored: Value = serde_json::from_str(row["intent_result"].as_str().unwrap()).unwrap();
        assert_eq!(stored["requested_material"], *b);
        assert_eq!(replay(fixture, "SENT").1["status"], "SENT");
    };
    if let Some(path) = std::env::var_os("AA_REQUESTED_MATERIAL_FIXTURE") {
        let private: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_plan(&private);
    }
    assert_plan(&case);
    let mut quoted = case.clone();
    let invitation = "同学，你现在先把想问的剩下几个单词发给我，我会结合试题语境接着给你讲清楚。";
    let other = "前面这一个单词已经结合具体语境和常见的搭配给你解释过了。";
    quoted["prior"]["answer"] = format!("{invitation}\n\n{other}").into();
    quoted["prior"]["answer_messages"] = json!([format!("＠学生甲 {invitation}"), other]);
    quoted["current"]["quote"] = json!({"sender":"助教","text":invitation});
    let (q, row) = replay(&quoted, "READY");
    assert_eq!(row["status"], "CLASSIFYING");
    assert_eq!(q["intent"]["requested_material"]["source_question_id"], 1);
    assert_eq!(
        q["intent"]["requested_material"]["materials"][0]["text"],
        "retain"
    );
    quoted["current"]["quote"]["text"] = other.into();
    assert!(replay(&quoted, "READY").0["intent"]["requested_material"].is_null());
    quoted["current"]["quote"]["text"] = invitation.into();
    quoted["current"]["student"] = "其他同学".into();
    assert!(replay(&quoted, "READY").0["intent"]["requested_material"].is_null());
    let mut article = case.clone();
    article["prior"]["parts"][0]["text"] = "请结合上图本文解释这两个词在原文中是什么意思。".into();
    for (id, text) in [
        (
            20,
            "The committee decided to retain the old charter. Earlier votes had shown how much the village valued its independence.\nThe final part of their public statement",
        ),
        (
            21,
            "The final part of their public statement described how the charter protected local voting rights.",
        ),
        (
            22,
            "The new team expected to remain in town. The coach had already signed a second contract.",
        ),
        (
            23,
            "A separate article discussed coastal wildlife and fishing permits.",
        ),
    ] {
        article["prior"]["parts"].as_array_mut().unwrap().push(json!({"id":id,"side":"left","role":"student","sender":"学生甲","kind":"image","text":text}));
    }
    let (q, _) = replay(&article, "READY");
    let bound = &q["intent"]["requested_material"];
    assert_eq!(bound["requires_passage"], true);
    assert_eq!(bound["terms_without_source"], json!([]));
    let excerpts = bound["source_passages"].as_array().unwrap();
    assert_eq!(
        excerpts
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        vec![20, 21, 22]
    );
    assert!(
        excerpts[0]["text"]
            .as_str()
            .unwrap()
            .contains("Earlier votes")
    );
    assert!(
        excerpts[1]["text"]
            .as_str()
            .unwrap()
            .contains("protected local voting rights")
    );
    assert!(
        excerpts[2]["text"]
            .as_str()
            .unwrap()
            .contains("signed a second contract")
    );
    let mut pasted = article.clone();
    pasted["prior"]["parts"].as_array_mut().unwrap().push(json!({"id":24,"side":"left","role":"student","sender":"学生甲","kind":"text","text":"Students retain more vocabulary through consistent practice. The class met weekly to review its progress."}));
    let (q, _) = replay(&pasted, "READY");
    let b = &q["intent"]["requested_material"];
    assert_eq!(b["student_requests"].as_array().unwrap().len(), 1);
    assert!(
        b["source_passages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == 24 && p["text"].as_str().unwrap().contains("class met weekly"))
    );
    article["words"] = json!(["retain", "discard", "@甲老师"]);
    let (q, _) = replay(&article, "READY");
    assert_eq!(
        q["intent"]["requested_material"]["terms_without_source"],
        json!(["discard"])
    );
    let mut draft_only = case.clone();
    draft_only["prior"]["answer_messages"] = json!(["已经发出的答案未邀请补词。"]);
    assert_eq!(replay(&draft_only, "READY").1["status"], "IGNORED");
    for goal in [
        "我想知道这些词在考试的熟词生义",
        "我想用这些词写求职邮件，怎样才礼貌",
    ] {
        let mut other_goal = case.clone();
        other_goal["prior"]["parts"][0]["text"] = goal.into();
        let (q, _) = replay(&other_goal, "READY");
        let binding = &q["intent"]["requested_material"];
        assert_eq!(binding["student_requests"], json!([{"id":10,"text":goal}]));
        assert_eq!(binding["materials"][0]["text"], "retain");
        assert_eq!(binding["materials"][1]["text"], "remain");
    }
    for words in [
        json!(["thanks"]),
        json!(["OK", "@甲老师"]),
        json!(["BBC"]),
        json!(["lol"]),
        json!(["Have a lovely day."]),
        json!(["expand"]),
        json!(["retain", "不用讲了，谢谢老师"]),
    ] {
        let mut negative = case.clone();
        negative["words"] = words;
        assert_eq!(replay(&negative, "READY").1["status"], "IGNORED");
    }
    for (key, new) in [("student", "学生乙"), ("group_name", "组二")] {
        let mut negative = case.clone();
        negative["current"][key] = new.into();
        assert_eq!(replay(&negative, "READY").1["status"], "IGNORED");
    }
    let mut late = case.clone();
    late["prior"]["sent_at"] = "2026-01-01T10:00:00+09:00".into();
    assert_eq!(replay(&late, "READY").1["status"], "IGNORED");
    let mut labelled = case.clone();
    labelled["words"] = json!(["单词：convey、portray"]);
    assert_plan(&labelled);
    for answer in [
        "剩下的单词我都已经讲过了。",
        "不用把剩下的词发给我。",
        "把照片发给我，我接着讲。",
    ] {
        let mut negative = case.clone();
        negative["prior"]["answer"] = answer.into();
        assert_eq!(replay(&negative, "READY").1["status"], "IGNORED");
    }
    case["prior"]["answer"] = "请给我举个例子，我看看这处搭配。".into();
    case["words"] = json!(["我的例句是：They adapted swiftly to the change."]);
    assert_plan(&case);
    case["words"] = json!(["Thanks for the help!"]);
    assert_eq!(replay(&case, "READY").1["status"], "IGNORED");
    case["words"] = json!(["They meet every day."]);
    assert_eq!(replay(&case, "READY").1["status"], "IGNORED");
    case["prior"]["answer"] = "请用 adapt 造个句子发给我。".into();
    case["words"] = json!(["They adapt quickly to new conditions."]);
    assert_plan(&case);
}
