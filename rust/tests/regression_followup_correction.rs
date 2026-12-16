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
    replay_with(words, quote, delivered, &RecordedThanks)
}

fn replay_with(
    words: &str,
    quote: &str,
    delivered: bool,
    model: &impl LocalModel,
) -> (Value, Value) {
    replay_with_supplement(words, quote, delivered, model, &[])
}

fn replay_with_supplement(
    words: &str,
    quote: &str,
    delivered: bool,
    model: &impl LocalModel,
    supplements: &[&str],
) -> (Value, Value) {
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
    for &text in supplements {
        use answer_autopilot::intake::{StudentMessage, record_student};
        let message = StudentMessage {
            group: "组一",
            sender: "学生甲",
            kind: "text",
            text,
            fingerprint: text,
            image_path: None,
            quoted_json: None,
        };
        let (ticket, _) = record_student(
            store.connection_mut(),
            &message,
            true,
            at + 120.,
            "2026-01-01T09:22:00+09:00",
        )
        .unwrap();
        assert_eq!(ticket, 2);
    }
    let _ = worker::begin(&mut store, &st, &mut row, &mut q, model, at + 121.).unwrap();
    if !supplements.is_empty() {
        worker::review::supplement(&mut store, 2, &RecordedThanks).unwrap();
    }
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
    with_photo["parts"].as_array_mut().unwrap().push(
        json!({"id":3,"kind":"image","role":"student","image_path":"synthetic-page.png","text":"Reading page 3"}),
    );
    let intent =
        answer_autopilot::local_intent::classify(&with_photo, &RecordedThanks, &Value::Null)
            .unwrap();
    assert_eq!(
        intent["category"], 1,
        "new photo must not be treated as an old follow-up"
    );

    // AA-180: a sticker sent with the follow-up (ticket 835: "福") is not a new photo.
    let mut with_sticker = q.clone();
    with_sticker["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":3,"kind":"image","role":"student","text":"福"}));
    let intent =
        answer_autopilot::local_intent::classify(&with_sticker, &RecordedThanks, &Value::Null)
            .unwrap();
    assert_eq!(intent["category"], 2, "a sticker keeps the follow-up a follow-up");
}

/// The local model reads "47这题正确答案是A" as an answer the student already has, as it did
/// for ticket 471, and keeps only 34.
struct SkipsStatedKey;
impl LocalModel for SkipsStatedKey {
    fn model(&self) -> &str {
        "offline"
    }
    fn chat(
        &self,
        body: &Value,
        _: Option<Duration>,
        _: Option<Duration>,
    ) -> Result<Value, String> {
        let candidates =
            &body["format"]["properties"]["number_status"]["items"]["properties"]["n"]["enum"];
        let status = candidates
            .as_array()
            .into_iter()
            .flatten()
            .map(|n| json!({"n":n,"status":if n == 34 {"explain"} else {"skip"}}))
            .collect::<Vec<_>>();
        let response = json!({"number_status":status,"ack_only":false,"writing":false,
            "find_wrong":false,"knows_result":true,"asks_meaning":false});
        Ok(json!({"done":true,"message":{"content": response.to_string()}}))
    }
}

#[test]
fn fs_ticket_027_stated_correct_answer_is_explained_not_skipped() {
    // AA-049, ticket 471.
    let q = |words: &[&str]| {
        json!({"parts": words.iter().enumerate().map(|(i, w)|
            json!({"id": i + 1, "kind": "text", "role": "student", "text": w})).collect::<Vec<_>>()})
    };
    let read = |q: &Value, previous: &Value| {
        answer_autopilot::local_intent::reading::read_request(
            q,
            &SkipsStatedKey,
            previous,
            &Default::default(),
            None,
        )
        .unwrap()
    };
    let asked = q(&["47这题正确答案是A", "老师还要讲一下34题"]);
    let first = read(&asked, &Value::Null);
    assert_eq!(first["explain"], json!([34, 47]), "{first}");
    assert_eq!(first["skip"], json!([]), "{first}");
    assert!(first.get("scoped_skip").is_none(), "{first}");
    // A reading cached before this fix gets the same correction when it is reused.
    let mut old = first.clone();
    old["explain"] = json!([34]);
    old["skip"] = json!([47]);
    let again = read(&asked, &old);
    assert_eq!(again["reused"], true);
    assert_eq!(again["explain"], json!([34, 47]), "{again}");
    // The student can still say a stated answer needs no explanation.
    let declined = read(&q(&["47答案是A，这题不用讲了", "讲一下34题"]), &Value::Null);
    assert_eq!(declined["skip"], json!([47]), "{declined}");
    // Only the number in the clause that names the answer is forced; one the student says
    // is understood stays skipped.
    let mixed = read(&q(&["33我都懂了，47这题正确答案是A"]), &Value::Null);
    assert_eq!(mixed["explain"], json!([47]), "{mixed}");
    assert_eq!(mixed["skip"], json!([33]), "{mixed}");
    assert_eq!(mixed["material_study_only"], false);
}

/// The local model reads the reply as a follow-up and every number in it as understood, as it
/// did for ticket 562; `explain` keeps those numbers to explain, `other` calls those numbers
/// not a question, and `flag` sets one reading flag.
struct UnderstoodThanks {
    explain: &'static [u64],
    other: &'static [u64],
    flag: Option<&'static str>,
}
impl LocalModel for UnderstoodThanks {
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
            json!({"category":2})
        } else {
            let candidates =
                &body["format"]["properties"]["number_status"]["items"]["properties"]["n"]["enum"];
            let status = candidates
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| {
                    let status = match n.as_u64() {
                        Some(n) if self.explain.contains(&n) => "explain",
                        Some(n) if self.other.contains(&n) => "not_question",
                        _ => "skip",
                    };
                    json!({"n":n,"status":status})
                })
                .collect::<Vec<_>>();
            let mut r = json!({"number_status":status,"ack_only":false,"writing":false,
                "find_wrong":false,"knows_result":true,"asks_meaning":false,
                "material_study_only":false,"draft_requested":false});
            if let Some(parts) =
                body["format"]["properties"]["part_roles"]["properties"].as_object()
            {
                for id in parts.keys() {
                    r["part_roles"][id] =
                        json!({"writing":false,"grammar":false,"refers_to_example":false});
                }
            }
            if let Some(flag) = self.flag {
                r[flag] = true.into();
            }
            r
        };
        Ok(json!({"done":true,"message":{"content": response.to_string()}}))
    }
}

#[test]
fn fs_ticket_040_thanks_after_understanding_is_not_a_follow_up() {
    // AA-067, ticket 562: a "收到" went out for this and it was planned as a follow-up.
    let skips = UnderstoodThanks {
        explain: &[],
        other: &[],
        flag: None,
    };
    for quote in ["", "answer", "display"] {
        let (_, row) = replay_with("第3空懂了，谢谢老师", quote, true, &skips);
        assert_eq!(row["status"], "IGNORED", "纯致谢 {quote}");
        for words in [
            "第3题求思路，谢谢老师",
            "第3空懂了，谢谢老师。B篇求思路",
            "B篇求思路，第3空懂了谢谢老师",
            "第3空不是很清楚，谢谢老师",
            "第3空懂了，谢谢老师，我的意思是B篇最后一句",
        ] {
            let (q, row) = replay_with(words, quote, true, &skips);
            assert_ne!(row["status"], "IGNORED", "{words} {quote}");
            assert_eq!(q["intent"]["action"], "PLAN", "{words} {quote}");
        }
    }
    for (supplements, expected) in [
        (vec!["第5空为什么选B？"], "COLLECTING"),
        (vec!["好的", "第5空为什么选B？"], "COLLECTING"),
        (vec!["好的"], "READY"),
    ] {
        let (_, row) =
            replay_with_supplement("第3空懂了，谢谢老师", "", true, &skips, &supplements);
        assert_eq!(row["status"], expected, "{supplements:?}");
    }
    for words in [
        "第3题我刚才只看了前三句，忽略了一些线索，现在弄明白了，多谢老师 [表情]",
        "第3空明白了，感谢老师",
        "谢谢老师，第3空我现在明白了🙏",
        "第3空懂了，谢谢老师\n好的",
        "3懂了 thanks",
    ] {
        let (q, row) = replay_with(words, "", true, &skips);
        assert_eq!(row["status"], "IGNORED", "{words}");
        assert_eq!(row["reason"], "致谢或结束", "{words}");
        assert_ne!(row["ack_state"], "DUE", "{words}");
        assert_eq!(q["reading"]["skip"], json!([3]), "{words}");
    }
    // Still a follow-up: a question, doubt or further request left open, no thanks, or a
    // number the reading keeps to explain.
    for words in [
        "3空懂了，谢谢老师，但是第5空还是不懂",
        "3空懂了，谢谢老师，5空再讲一下",
        "3空懂了谢谢老师，那5空呢",
        "3空懂了谢谢老师，为什么5空不能填it",
        "3空懂了，谢谢老师，麻烦看看5空",
        "3空懂了，谢谢老师，5空填it对么",
        "3空懂了，谢谢老师，我问的是第5空",
        "3空现在理解了",
        "谢谢老师，我把作文改好了",
        // Requests and doubts the number reading cannot see (second independent review).
        "3空懂了，谢谢老师，B篇也讲一下",
        "3空懂了，谢谢老师，四十一空讲一下",
        "3空懂了谢谢老师，作文那句帮我看",
        "3空懂了谢谢老师，作文要批改",
        "3空懂了谢谢老师，5空不太懂",
        "3空懂了谢谢老师，5空没太明白",
        "3空懂了谢谢老师，5填it是不是也对",
        "3空懂了谢谢老师，5有点疑惑",
        "3懂了 thanks, why 5 B",
        "3空不懂了，谢谢老师",
        "3懂了，谢谢老师，这样对么",
    ] {
        let (q, row) = replay_with(words, "", true, &skips);
        assert_ne!(row["status"], "IGNORED", "{words}");
        assert_eq!(q["intent"]["action"], "PLAN", "{words}");
    }
    // A number the reading keeps to explain, or calls not a question, is not understood.
    const FIVE: &[u64] = &[5];
    const NONE: &[u64] = &[];
    for (words, explain, other) in [
        ("3空懂了，谢谢老师，5空", FIVE, NONE),
        ("3空懂了谢谢老师，5我选的C", NONE, FIVE),
    ] {
        let (_, row) = replay_with(
            words,
            "",
            true,
            &UnderstoodThanks {
                explain,
                other,
                flag: None,
            },
        );
        assert_ne!(row["status"], "IGNORED", "{words}");
    }
    // The rule on its own: a reply to the marking question, numbers not all understood.
    let reading = json!({"skip":[3],"explain":[],"candidates":[3],"confirms":null});
    let thanks = answer_autopilot::intake_text::thanks_after_understanding;
    assert!(thanks(&reading, "3空懂了，谢谢老师"));
    let mut answered = reading.clone();
    answered["confirms"] = "no".into();
    assert!(!thanks(&answered, "3空懂了，谢谢老师"));
    let mut resend = reading.clone();
    resend["resend"] = true.into();
    assert!(!thanks(&resend, "3空懂了，谢谢老师"));
    for role in ["general_rule", "writing"] {
        let mut scoped = reading.clone();
        scoped["part_roles"] = json!({"20":role});
        assert!(!thanks(&scoped, "3空懂了，谢谢老师"), "{role}");
    }
    let mut open = reading.clone();
    open["candidates"] = json!([3, 5]);
    assert!(!thanks(&open, "3空懂了，谢谢老师"));
    // A number to explain the reading added on its own (a stated answer) is open too.
    let mut stated = reading.clone();
    stated["explain"] = json!([47]);
    assert!(!thanks(&stated, "3空懂了，谢谢老师"));
    let mut none = reading.clone();
    none["skip"] = json!([]);
    none["candidates"] = json!([]);
    assert!(!thanks(&none, "懂了，谢谢老师"));
    for flag in [
        "find_wrong",
        "asks_meaning",
        "writing",
        "material_study_only",
    ] {
        let (_, row) = replay_with(
            "3空懂了，谢谢老师",
            "",
            true,
            &UnderstoodThanks {
                explain: &[],
                other: &[],
                flag: Some(flag),
            },
        );
        assert_ne!(row["status"], "IGNORED", "{flag}");
    }
}
