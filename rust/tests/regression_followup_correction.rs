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

/// The local model reads every short reply as thanks, as it did for the recorded ticket.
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

const ANSWER: &str =
    "同学，先看第3空。你说的后面那个end，是may end up里的end，它和这一空给的make不是同一个词。";

/// One delivered grammar-fill answer, then the student's reply. `quote` is "" for none,
/// "answer" for a quote tied to the delivered answer, or "display" for one shown under the
/// teacher's display name and cut short, which intake cannot tie to that answer.
fn replay(words: &str, quote: &str, delivered: bool) -> (Value, Value) {
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let st = Settings::load(tempfile::tempdir().unwrap().path());
    let db = store.connection();
    let status = if delivered { "SENT" } else { "ANSWERING" };
    db.execute("INSERT INTO questions(id,group_name,student,kind,targets,created_at,sent_at,answer,answer_messages,sent_segments,status) VALUES(1,'组一','学生甲','语法填空','3','2026-01-01T09:00:00+09:00',?,?,?,1,?)",
        params![delivered.then_some("2026-01-01T09:15:00+09:00"), ANSWER, json!([format!("＠学生甲 {ANSWER}")]).to_string(), status]).unwrap();
    db.execute("INSERT INTO messages(id,group_name,sender,side,role,kind,text,seen_at,question_id) VALUES(10,'组一','学生甲','left','student','text','第3题中后面不是有end了吗？怎么能连用两个end啊？','2026-01-01T09:00:00+09:00',1)", []).unwrap();
    let at =
        answer_autopilot::cursor::ledger::event_timestamp("2026-01-01T09:20:00+09:00").unwrap();
    db.execute("INSERT INTO questions(id,group_name,student,created_at,updated_at,status) VALUES(2,'组一','学生甲','2026-01-01T09:20:00+09:00',?,'READY')", params![at]).unwrap();
    let quote = match quote {
        "answer" => Some(json!({"sender":"助教","text":format!("@学生甲同学，{}", &ANSWER[9..])})),
        "display" => Some(json!({"sender":"答疑助教晨晨老师","text":"@学生甲同学，先看第3空。你说的后面那个end，是may end..."})),
        _ => None,
    }
    .map(|v| v.to_string());
    db.execute("INSERT INTO messages(id,group_name,sender,side,role,kind,text,quote,seen_at,question_id) VALUES(20,'组一','学生甲','left','student','text',?,?,'2026-01-01T09:20:00+09:00',2)",
        params![words, quote]).unwrap();
    let mut row = rows(db, "SELECT * FROM questions WHERE id=2", [])
        .unwrap()
        .pop()
        .unwrap();
    let material = question_context::before_photo_reviews(&store, &row, "助教", 1500).unwrap();
    let mut q = json!({"id":2,"parts":material.parts,"history":material.history,"image_catalog":material.catalog});
    let _ = worker::begin(
        &mut store,
        &st,
        &mut row,
        &mut q,
        &RecordedThanks,
        at + 121.,
    )
    .unwrap();
    let row = rows(store.connection(), "SELECT * FROM questions WHERE id=2", [])
        .unwrap()
        .pop()
        .unwrap();
    (q, row)
}

#[test]
fn fs_ticket_017_typo_correction_after_a_delivered_answer_is_a_follow_up() {
    for (words, quote) in [
        ("哦哦，对不起老师，我打错字了，是and", "display"),
        ("哦哦，对不起老师，我打错字了，是and", "answer"),
        ("老师我打错字了，是and", ""),
        ("不好意思打成end了，我问的是and", ""),
        ("老师我打错了，我想打的是and", ""),
    ] {
        let (q, row) = replay(words, quote, true);
        assert_ne!(row["status"], "IGNORED", "{words} {quote}");
        if q["reading"].is_object() {
            assert_eq!(q["reading"]["ack_only"], false, "{words} {quote}");
        }
        assert_eq!(q["intent"]["category"], 2, "{words} {quote}");
        assert_eq!(q["intent"]["action"], "PLAN", "{words} {quote}");
    }
    for (words, quote) in [
        ("哦哦，谢谢老师，我懂了", "display"),
        ("哦哦我写错了，谢谢老师", "display"),
        ("我说错了，是我没看清", ""),
        ("我写错了，是因为没看清，谢谢老师", "display"),
        ("老师我写错了，是自己没注意", ""),
        ("我写错了，不是这样", ""),
    ] {
        let (_, row) = replay(words, quote, true);
        assert_eq!(row["status"], "IGNORED", "{words} {quote}");
    }
    // Without a delivered answer there is nothing the typo could have misled.
    let (q, _) = replay("老师我打错字了，是and", "", false);
    assert_ne!(q["intent"]["category"], 2);

    // A previously persisted reading and category from before this fix may be reused
    // on a retry. Both cached outputs must still apply the deterministic override.
    let q = json!({"parts":[{"id":2,"kind":"text","role":"student","text":"老师我打错字了，是and"}],
        "history":[{"id":1,"status":"SENT","answer":ANSWER,"targets":"3"}]});
    let mut old_read = answer_autopilot::local_intent::reading::read_request(
        &q,
        &RecordedThanks,
        &Value::Null,
        &Default::default(),
        None,
    )
    .unwrap();
    old_read["ack_only"] = true.into();
    let read = answer_autopilot::local_intent::reading::read_request(
        &q,
        &RecordedThanks,
        &old_read,
        &Default::default(),
        None,
    )
    .unwrap();
    assert_eq!(read["reused"], true);
    assert_eq!(read["ack_only"], false);
    let mut old_intent =
        answer_autopilot::local_intent::classify(&q, &RecordedThanks, &Value::Null).unwrap();
    old_intent["category"] = 7.into();
    old_intent["label"] = "致谢或结束".into();
    old_intent["action"] = "IGNORE".into();
    let intent =
        answer_autopilot::local_intent::classify(&q, &RecordedThanks, &old_intent).unwrap();
    assert_eq!(intent["reused"], true);
    assert_eq!(intent["category"], 2);
    assert_eq!(intent["action"], "PLAN");

    let mut with_photo = q.clone();
    with_photo["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":3,"kind":"image","role":"student"}));
    let intent =
        answer_autopilot::local_intent::classify(&with_photo, &RecordedThanks, &Value::Null)
            .unwrap();
    assert_eq!(
        intent["category"], 1,
        "new photo must not be treated as an old follow-up"
    );
}
