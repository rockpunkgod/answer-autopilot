use answer_autopilot::{
    config::Settings,
    local_intent::{self, LocalModel},
    question_context,
    store::{Store, rows},
    worker::{self, IntakeOutcome},
};
use rusqlite::params;
use serde_json::{Value, json};
use std::{cell::Cell, path::Path, time::Duration};

struct Stub {
    reading: Value,
    category: u8,
    calls: Cell<u8>,
}

impl LocalModel for Stub {
    fn model(&self) -> &str {
        "offline"
    }

    fn chat(
        &self,
        body: &Value,
        _: Option<Duration>,
        _: Option<Duration>,
    ) -> Result<Value, String> {
        self.calls.set(self.calls.get() + 1);
        let fields = &body["format"]["properties"];
        let reply = if fields["category"].is_object() {
            json!({"category":self.category})
        } else {
            assert!(fields["ack_only"].is_object());
            let mut value = json!({"ack_only":false,"writing":false,"asks_meaning":false,
                "find_wrong":false,"knows_result":false,"material_study_only":false,"draft_requested":false});
            value
                .as_object_mut()
                .unwrap()
                .extend(self.reading.as_object().unwrap().clone());
            if let Some(parts) = fields["part_roles"]["properties"].as_object() {
                for id in parts.keys() {
                    value["part_roles"][id] =
                        json!({"writing":false,"grammar":false,"refers_to_example":false});
                }
            }
            value
        };
        Ok(json!({"done":true,"message":{"content":reply.to_string()}}))
    }
}

const GROUP: &str = "合成班甲";
const STUDENT: &str = "样本甲";
const NOW: &str = "2026-01-11T14:00:00+09:00";
const RECENT: &str = "2026-01-11T13:50:00+09:00";
type Prior<'a> = (&'a str, &'a str, &'a str, &'a str);

#[derive(Debug)]
enum Route {
    Plan(u8),
    Ignore(u8),
    Reminder,
}

fn replay(
    parts: &[(&str, &str, &str)],
    prior: Prior,
    reading: Value,
    category: u8,
    expected: Route,
) -> Value {
    replay_with_quote(parts, prior, reading, category, expected, None)
}

fn replay_with_quote(
    parts: &[(&str, &str, &str)],
    prior: Prior,
    reading: Value,
    category: u8,
    expected: Route,
    quote: Option<&str>,
) -> Value {
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let settings = Settings::load(tmp.path());
    let db = store.connection();
    let (group, student, created, status) = prior;
    db.execute(
        "INSERT INTO questions(id,group_name,student,status,kind,answer,created_at,sent_at)
        VALUES(1,?,?,?,'阅读理解','本段开头介绍了风向。',?,?)",
        params![
            group,
            student,
            status,
            created,
            (status == "SENT").then_some(created)
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO questions(id,group_name,student,status,created_at,updated_at)
        VALUES(2,?,?,'READY',?,42)",
        params![GROUP, STUDENT, NOW],
    )
    .unwrap();
    for &(role, kind, words) in parts {
        db.execute(
            "INSERT INTO messages(group_name,sender,side,role,kind,text,seen_at,question_id,quote)
            VALUES(?,?,'left',?,?,?,?,2,?)",
            params![GROUP, STUDENT, role, kind, words, NOW, quote],
        )
        .unwrap();
    }
    let mut row = rows(db, "SELECT * FROM questions WHERE id=2", [])
        .unwrap()
        .pop()
        .unwrap();
    let evidence = question_context::before_photo_reviews(&store, &row, "模拟助教", 1500).unwrap();
    let mut q = json!({"id":2,"student":STUDENT,"parts":evidence.parts,"history":evidence.history,
        "image_catalog":evidence.catalog});
    let stub = Stub {
        reading,
        category,
        calls: Cell::new(0),
    };
    let at = chrono::DateTime::parse_from_rfc3339(NOW)
        .unwrap()
        .timestamp() as f64;
    let outcome = worker::begin(&mut store, &settings, &mut row, &mut q, &stub, at).unwrap();
    let (status, raw): (String, String) = store
        .connection()
        .query_row(
            "SELECT status,intent_result FROM questions WHERE id=2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let intent: Value = serde_json::from_str(&raw).unwrap();
    let (action, label) = match expected {
        Route::Plan(n) => {
            assert!(matches!(outcome, IntakeOutcome::Plan), "{parts:?} {intent}");
            assert_eq!(status, "CLASSIFYING");
            assert_eq!(q["intent"], intent);
            if intent["material_source_question_id"].is_i64() {
                let prompt = answer_autopilot::materials::material(&q, None, &Value::Null).unwrap();
                assert!(prompt.contains(r#""material_source_question_id":1"#));
                assert!(prompt.contains("批次ID 1"));
            }
            ("PLAN", Some(n))
        }
        Route::Ignore(n) => {
            assert!(matches!(outcome, IntakeOutcome::Stop), "{parts:?} {intent}");
            assert_eq!(status, "IGNORED");
            ("IGNORE", Some(n))
        }
        Route::Reminder => {
            assert!(matches!(outcome, IntakeOutcome::Stop));
            assert_eq!(status, "IGNORED");
            assert_eq!(stub.calls.get(), 0);
            ("WAIT_FOR_REQUEST", None)
        }
    };
    assert_eq!(intent["action"], action, "{parts:?}");
    assert_eq!(intent["category"], json!(label), "{parts:?}");
    assert!(stub.calls.get() <= 2, "{parts:?}");
    intent
}

#[test]
fn fs_ticket_044_material_pointer() {
    use Route::*;
    let sending = (GROUP, STUDENT, RECENT, "SENDING");
    for (words, category) in [
        ("这张是原文。", 8),
        ("续写的答案就在这下面", 9),
        ("我附上题面", 1),
        ("上面是原题", 8),
        ("这个是选项", 9),
        ("补发一下材料", 8),
    ] {
        let intent = replay(
            &[("student", "text", words), ("student", "image", "")],
            sending,
            json!({}),
            category,
            Plan(3),
        );
        assert_eq!(intent["material_source_question_id"], 1);
        assert_eq!(intent["label"], "补充");
        assert_eq!(
            local_intent::recheck(
                &intent,
                &[json!({"type":"应用文"})],
                &[json!({"kind":"阅读理解"})]
            ),
            intent
        );
    }
    let pointer = [("student", "text", "下面是作文原题。")];
    for prior in [
        ("合成班乙", STUDENT, RECENT, "SENDING"),
        (GROUP, "样本乙", RECENT, "SENT"),
        (GROUP, STUDENT, "2026-01-10T13:59:59+09:00", "SENT"),
        (GROUP, STUDENT, "2026-01-11T15:00:00+09:00", "SENT"),
    ] {
        replay(&pointer, prior, json!({}), 9, Ignore(9));
    }
    replay(
        &pointer,
        (GROUP, STUDENT, "2026-01-10T14:00:00+09:00", "SENT"),
        json!({"ack_only":true}),
        8,
        Plan(3),
    );
    for words in ["下面是操场", "听说原文在下面"] {
        replay(
            &[("student", "text", words)],
            sending,
            json!({}),
            9,
            Ignore(9),
        );
    }
    replay(
        &[("student", "text", "参考答案我已收到，多谢您。")],
        sending,
        json!({}),
        7,
        Ignore(7),
    );
    replay(
        &[("student", "text", "题目在下面吗？")],
        sending,
        json!({}),
        1,
        Plan(1),
    );
    replay(
        &[("record", "text", "下面是作文原题。")],
        sending,
        json!({}),
        8,
        Ignore(8),
    );
    replay(
        &[
            ("context", "text", "下面是作文原题。"),
            ("student", "text", "今天有风。"),
        ],
        sending,
        json!({}),
        9,
        Ignore(9),
    );
    replay(
        &[pointer[0], ("student", "text", "我还有另一件事。")],
        sending,
        json!({}),
        8,
        Ignore(8),
    );

    // An empty excerpt can be a quoted photo. Only the student's own words locate it.
    for (sender, excerpt, supplement) in [
        (None, "", true),
        (Some("样本甲"), "", true),
        (Some("样 本甲"), "", true),
        (Some("模拟助教"), "", false),
        (Some("样本乙"), "", false),
        (Some("模拟助教"), "摘录", false),
    ] {
        let quote = sender.map(|name| json!({"sender":name,"text":excerpt}).to_string());
        let intent = replay_with_quote(
            &pointer,
            sending,
            json!({}),
            8,
            if supplement { Plan(3) } else { Ignore(8) },
            quote.as_deref(),
        );
        assert_eq!(
            intent["material_source_question_id"].as_i64(),
            supplement.then_some(1)
        );

        // Before sending, the same bubble follows the review/recollect path.
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO questions(id,group_name,student,status,created_at,updated_at)
            VALUES(1,?,?,'ANSWERING',?,42)",
                params![GROUP, STUDENT, RECENT],
            )
            .unwrap();
        let message = answer_autopilot::intake::StudentMessage {
            group: GROUP,
            sender: STUDENT,
            kind: "text",
            text: "我附上原题。",
            fingerprint: "fixture-pointer",
            image_path: None,
            quoted_json: quote.as_deref(),
        };
        let (id, _) = answer_autopilot::intake::record_student(
            store.connection_mut(),
            &message,
            true,
            43.,
            NOW,
        )
        .unwrap();
        assert_eq!(id, 1);
        let stub = Stub {
            reading: json!({"ack_only":true}),
            category: 8,
            calls: Cell::new(0),
        };
        worker::review::supplement(&mut store, id, &stub).unwrap();
        let status: String = store
            .connection()
            .query_row("SELECT status FROM questions WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            status,
            if supplement {
                "COLLECTING"
            } else {
                "ANSWERING"
            }
        );
        assert_eq!(stub.calls.get(), 1);
    }
    let quoted_pointer = json!({"sender":STUDENT,"text":"我附上原题。"}).to_string();
    replay_with_quote(
        &[("student", "text", "我准备去操场了。")],
        sending,
        json!({}),
        9,
        Ignore(9),
        Some(&quoted_pointer),
    );
}

#[test]
fn fs_ticket_045_routing_corpus() {
    use Route::*;
    // Student's words, stub reading, stub intent, expected persisted route.
    let cases = [
        ("多谢您啦！", json!({"ack_only":true}), 2, Ignore(7)),
        (
            "第六空这下看懂了，多谢您。",
            json!({"number_status":[{"n":6,"status":"skip"}]}),
            2,
            Ignore(7),
        ),
        (
            "多谢指点。再问一句，为什么末段换了时态？",
            json!({"ack_only":true}),
            7,
            Plan(1),
        ),
        ("这页是材料", json!({}), 8, Plan(3)),
        ("读后续写的原文在上边。", json!({}), 9, Plan(3)),
        (
            "能不能讲一讲末段的转折？",
            json!({"ack_only":true}),
            7,
            Plan(1),
        ),
        (
            "麻烦您批改这封邀请信。",
            json!({"writing":true}),
            1,
            Plan(1),
        ),
        ("＠值班助教", json!({}), 9, Reminder),
        (
            "我输错了，应该是 shade。",
            json!({"ack_only":true}),
            7,
            Plan(2),
        ),
    ];
    for (words, reading, category, expected) in cases {
        replay(
            &[("student", "text", words)],
            (GROUP, STUDENT, RECENT, "SENT"),
            reading,
            category,
            expected,
        );
    }
}

#[test]
fn fs_ticket_046_ungraded_routing() {
    use worker::marking::{marking_check, settle};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("worksheet.png");
    image::GrayImage::from_fn(100, 64, |x, y| {
        image::Luma([if (8..88).contains(&x) && matches!(y, 12 | 24 | 36) {
            0
        } else {
            255
        }])
    })
    .save(&path)
    .unwrap();
    let page = json!({"id":1,"question_id":1,"image_number":1,"role":"student","kind":"image",
        "image_path":path,"text":"阅读理解\n12. Where does the path end?\nA. At a hill. B. At a river. C. At a farm. D. At a lake."});
    let grading = json!({"images":[{"status":"GRADED","red_marks":0,"materials":[]}]});
    // Student's question, stub local reading, expected reply at default / explicitly enabled.
    let cases = [
        ("能帮我看一看这页练习吗？", json!({}), [false, true]),
        (
            "第12题为什么应选B而不是D？",
            json!({"number_status":[{"n":12,"status":"explain"}]}),
            [false, false],
        ),
        (
            "做这篇阅读，如何用关键词定位法？",
            json!({}),
            [false, false],
        ),
    ];
    let mut settings = Settings::load(dir.path());
    assert_eq!(settings.values["ungraded_reply"], false);
    for enabled in [false, true] {
        if enabled {
            settings.values["ungraded_reply"] = true.into();
        }
        for (words, reading, expected) in &cases {
            let mut store = Store::open(Path::new(":memory:")).unwrap();
            let db = store.connection();
            db.execute(
                "INSERT INTO questions(id,group_name,student,status,created_at,updated_at)
                VALUES(1,?,?,'READY',?,42)",
                params![GROUP, STUDENT, NOW],
            )
            .unwrap();
            let mut row = rows(db, "SELECT * FROM questions WHERE id=1", [])
                .unwrap()
                .pop()
                .unwrap();
            let mut q = json!({"id":1,"student":STUDENT,"history":[],"image_catalog":[page],"parts":[page,
                {"id":2,"question_id":1,"role":"student","kind":"text","text":words}]});
            let stub = Stub {
                reading: reading.clone(),
                category: 1,
                calls: Cell::new(0),
            };
            let outcome =
                worker::begin(&mut store, &settings, &mut row, &mut q, &stub, 42.).unwrap();
            assert!(matches!(outcome, IntakeOutcome::Plan), "{words}");
            assert_eq!(q["intent"]["category"], 1);
            let check = marking_check(&store, &settings, &row, &q, &mut |p| {
                assert_eq!(p, path);
                Some(false)
            })
            .unwrap();
            let replied = check && settle(&store, &settings, &row, &grading).unwrap();
            assert_eq!(
                replied,
                expected[usize::from(enabled)],
                "enabled={enabled}: {words}"
            );
            let saved = rows(
                store.connection(),
                "SELECT status,kind,answer FROM questions WHERE id=1",
                [],
            )
            .unwrap();
            if replied {
                assert_eq!(saved[0]["status"], "ANSWERED");
                assert_eq!(saved[0]["kind"], "请先批改");
                assert_eq!(saved[0]["answer"], settings.values["ungraded_text"]);
            } else {
                assert_eq!(saved[0]["status"], "CLASSIFYING");
                assert!(saved[0]["answer"].is_null());
            }
        }
    }
}
