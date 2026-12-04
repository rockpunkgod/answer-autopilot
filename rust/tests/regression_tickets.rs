use answer_autopilot::{
    brain::turns,
    intake::{StudentMessage, record_student},
    local_intent::{LocalModel, classify},
    store::{Store, rows},
};
use rusqlite::params;
use serde_json::{Value, json};
use std::time::Duration;

#[test]
fn fs_ticket_006_verified_reply_preserves_choice_disputes_and_questions() {
    struct RecordedIntent(usize);
    impl LocalModel for RecordedIntent {
        fn model(&self) -> &str {
            "fixture"
        }

        fn chat(
            &self,
            _: &Value,
            _: Option<Duration>,
            _: Option<Duration>,
        ) -> Result<Value, String> {
            Ok(json!({"done":true,"message":{"content":json!({"category":self.0}).to_string()}}))
        }
    }

    let payload = |words: &str, source: &str| {
        json!({
            "history": [{"id":1,"status":"SENT","targets":"12","answer":"第12空用 walk。"}],
            "parts": [{
                "kind":"text","text":words,"student_text":words,
                "quoted":{"source":source,"question_id":1,"text":"第12空用 walk。"}
            }]
        })
    };
    for (words, source, recorded, expected) in [
        ("老师这空选drive", "answer", 1, 6),
        ("老师为什么不选 drive？", "answer", 2, 6),
        ("老师这里可以用别的动词吗", "answer", 9, 2),
        ("好的谢谢老师", "answer", 7, 7),
        ("老师这空选drive", "student", 1, 1),
    ] {
        let p = payload(words, source);
        let fresh = classify(&p, &RecordedIntent(recorded), &Value::Null).unwrap();
        assert_eq!(fresh["category"], expected, "{words}");
        let old = json!({"category":recorded,"input_sha256":fresh["input_sha256"],"action":if recorded <= 6 {"PLAN"} else {"IGNORE"}});
        let reused = classify(&p, &RecordedIntent(recorded), &old).unwrap();
        assert_eq!(reused["category"], expected, "{words}");
        assert_eq!(
            reused["action"],
            if expected <= 6 { "PLAN" } else { "IGNORE" }
        );
        assert_eq!(reused["reused"], true);
    }
    let mut mixed = payload("老师这里可以用别的动词吗", "answer");
    mixed["parts"].as_array_mut().unwrap().push(json!({
        "kind":"text","text":"还有第13题帮我讲一下"
    }));
    let routed = classify(&mixed, &RecordedIntent(9), &Value::Null).unwrap();
    assert_eq!(routed["category"], 5);
    let reused = classify(&mixed, &RecordedIntent(9), &routed).unwrap();
    assert_eq!(reused["category"], 5);

    let q = json!({"student":"同学","history":[
        {"id":1,"status":"SENT","answer":"旧结论","summary":"12 B","parts":[
            {"id":3,"kind":"image","text":"印刷原题和上下文"}
        ]}
    ]});
    let t = json!({"quoted_reading":1,"images":[]});
    let evidence = turns::history(&q, &t, &[], false, false, 1, true);
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0]["role"], "user");
    assert!(
        evidence[0]["content"]
            .as_str()
            .unwrap()
            .contains("印刷原题和上下文")
    );
}

fn msg<'a>(group: &'a str, sender: &'a str, kind: &'a str, text: &'a str) -> StudentMessage<'a> {
    StudentMessage {
        group,
        sender,
        kind,
        text,
        image_path: (kind == "image").then_some("thumbs/synthetic_page.jpg"),
        fingerprint: text,
        quoted_json: None,
    }
}

#[test]
fn fs_ticket_007_teacher_mentions_preserve_pending_work_and_isolate_unresolved_reminders() {
    use answer_autopilot::{
        config::Settings, cursor::reader_roles::TeacherMemory, intake_text::teacher_reminder,
        question_context, worker,
    };

    // Replay both local replies which originally discarded the reminder (no network).
    struct Thanks;
    impl LocalModel for Thanks {
        fn model(&self) -> &str {
            "offline"
        }
        fn chat(
            &self,
            body: &Value,
            _: Option<Duration>,
            _: Option<Duration>,
        ) -> Result<Value, String> {
            let content = if body["format"]["properties"]["category"].is_object() {
                json!({"category":7})
            } else {
                json!({"ack_only":true,"writing":false,"find_wrong":false,"knows_result":false,
                    "asks_meaning":false,"material_study_only":false,"draft_requested":false})
            };
            Ok(json!({"done":true,"message":{"content":content.to_string()}}))
        }
    }
    for text in [
        "@甲老师",
        "＠英语答疑助教乙老师",
        "@甲老师 ＠乙老师",
        "@甲老师@乙老师",
        "@甲老师\x1e＠乙助教",
    ] {
        assert!(teacher_reminder(text), "{text}");
    }
    for text in [
        "谢谢老师",
        "@同桌",
        "@甲老师 谢谢",
        "@甲老师谢谢老师",
        "@甲助教谢谢助教",
        "@甲老师，第12题怎么选？",
    ] {
        assert!(!teacher_reminder(text), "{text}");
    }
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut st = Settings::load(dir.path());
    st.values.insert("local_intent_enabled".into(), true.into());
    let at = "2026-12-01T10:00:00+09:00";
    let now = answer_autopilot::cursor::ledger::event_timestamp(at).unwrap();
    let add = |store: &mut Store, student: &str, kind: &str, text: &str, time: f64| {
        record_student(
            store.connection_mut(),
            &msg("测试", student, kind, text),
            true,
            time,
            at,
        )
        .unwrap()
        .0
    };
    let row = |store: &Store, id| {
        rows(
            store.connection(),
            "SELECT * FROM questions WHERE id=?",
            [id],
        )
        .unwrap()
        .pop()
        .unwrap()
    };
    for (student, kind, body) in [
        ("学生甲", "text", "请帮忙讲解这句话"),
        ("学生乙", "image", ""),
    ] {
        let id = add(&mut store, student, kind, body, now);
        assert_eq!(
            add(&mut store, student, "text", "@甲老师 ＠乙老师", now + 60.),
            id
        );
        assert_eq!(row(&store, id)["updated_at"], now);
        store
            .connection()
            .execute("UPDATE questions SET status='READY' WHERE id=?", [id])
            .unwrap();
        let mut current = row(&store, id);
        let evidence =
            question_context::before_photo_reviews(&store, &current, "老师", 1500).unwrap();
        let mut q = json!({"id":id,"parts":evidence.parts,"history":evidence.history,"image_catalog":evidence.catalog});
        assert!(matches!(
            worker::begin(&mut store, &st, &mut current, &mut q, &Thanks, now + 130.).unwrap(),
            worker::IntakeOutcome::Plan
        ));
        assert_eq!(q["parts"].as_array().unwrap().len(), 1);
        assert_eq!(q["parts"][0]["text"], body);
        assert_eq!(q["intent"]["action"], "PLAN");
        if kind == "image" {
            assert_eq!(q["parts"][0]["image_path"], "thumbs/synthetic_page.jpg");
        }
    }
    let id = add(&mut store, "学生丙", "text", "请讲第21题", now);
    let mut teacher = TeacherMemory::default();
    teacher
        .reply(
            store.connection(),
            "测试",
            "＠学生丙 稍等",
            &Value::Null,
            None,
            now + 1.,
            at,
        )
        .unwrap();
    assert_eq!(row(&store, id)["ack_state"], "SENT");
    assert_eq!(add(&mut store, "学生丙", "text", "＠甲老师", now + 15.), id);
    teacher
        .reply(
            store.connection(),
            "测试",
            "＠学生丙 这里应当用过去分词。",
            &Value::Null,
            None,
            now + 20.,
            at,
        )
        .unwrap();
    assert_eq!(row(&store, id)["status"], "HUMAN");
    let waiting = add(&mut store, "学生丙", "text", "＠甲老师", now + 21.);
    assert_ne!(waiting, id);
    assert_eq!(row(&store, waiting)["status"], "IGNORED");
    assert!(
        row(&store, waiting)["reason"]
            .as_str()
            .unwrap()
            .contains("未定位")
    );
    assert_eq!(
        add(&mut store, "学生丙", "text", "＠乙老师", now + 22.),
        waiting
    );
    assert_eq!(
        add(&mut store, "学生丙", "text", "请看另一题", now + 23.),
        waiting
    );
    assert_eq!(row(&store, waiting)["status"], "COLLECTING");
    assert_eq!(row(&store, waiting)["updated_at"], now + 23.);
    for status in ["ANSWERED", "SENDING"] {
        store
            .connection()
            .execute(
                "UPDATE questions SET status=?,answer='已拟好的讲解',sent_segments=1 WHERE id=?",
                params![status, waiting],
            )
            .unwrap();
        store
            .put(&format!("incomplete:{waiting}"), &true.into())
            .unwrap();
        let before = row(&store, waiting);
        assert_eq!(
            add(&mut store, "学生丙", "text", "＠乙老师", now + 25.),
            waiting
        );
        assert_eq!(row(&store, waiting), before);
        assert_eq!(store.get(&format!("review:{waiting}")).unwrap(), None);
        assert_eq!(store.get(&format!("interrupt:{waiting}")).unwrap(), None);
    }
    for status in ["SENT", "SKIPPED", "IGNORED"] {
        let student = format!("同学{status}");
        let before = add(&mut store, &student, "text", "旧消息", now);
        store
            .connection()
            .execute(
                "UPDATE questions SET status=?,reason='致谢或结束' WHERE id=?",
                params![status, before],
            )
            .unwrap();
        let waiting = add(&mut store, &student, "text", "＠乙老师", now + 30.);
        assert_ne!(before, waiting);
        assert_eq!(row(&store, before)["status"], status);
        assert_eq!(
            row(&store, waiting)["reason"],
            "仅提醒老师，未定位到该学生的未答题"
        );
    }
    // Neither an older open ticket hidden by a later unrelated conversation nor an anonymous
    // original, another student's request, or the namesake's other group proves ownership.
    let older = add(&mut store, "学生丁", "text", "帮我看第17题", now);
    store.connection().execute("INSERT INTO questions(group_name,student,status,created_at,updated_at,reason) VALUES('测试','学生丁','IGNORED',?,?,'无关消息')",params![at,now+1.]).unwrap();
    store.connection().execute("INSERT INTO messages(group_name,side,sender,kind,text,image_path,role) VALUES('测试','left','','image','题面','original.png','unattributed')",[]).unwrap();
    let elsewhere = record_student(
        store.connection_mut(),
        &msg("另群", "学生戊", "text", "请讲解第22题"),
        true,
        now,
        at,
    )
    .unwrap()
    .0;
    for student in ["学生丁", "学生戊"] {
        let reminder = add(&mut store, student, "text", "＠乙老师", now + 3.);
        assert_ne!(reminder, older);
        assert_ne!(reminder, elsewhere);
        assert_eq!(
            row(&store, reminder)["reason"],
            "仅提醒老师，未定位到该学生的未答题"
        );
    }
    let anonymous: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM messages WHERE role='unattributed' AND question_id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(anonymous, 1);
    // An old mistaken classification can be recovered only from the ticket's own request
    // before any substantive answer, confirmed delivery, withdrawal or later conversation.
    for (student, response, delivery) in [
        ("待解", "稍等", ""),
        ("人工已解", "选B", ""),
        ("已送达", "", "ledger"),
        ("已归档送达", "", "archive"),
        ("途中", "", "pending"),
        ("已懂", "", "thanks"),
        ("已撤回", "", "recall"),
        ("已过期", "", "expired"),
        ("后续闲聊", "", "chat"),
    ] {
        let id = add(&mut store, student, "image", "原始试卷", now);
        add(&mut store, student, "text", "请帮我讲解第18题", now + 1.);
        if matches!(delivery, "thanks" | "chat") {
            add(
                &mut store,
                student,
                "text",
                if delivery == "thanks" {
                    "谢谢老师，已经懂了"
                } else {
                    "周末见"
                },
                now + 2.,
            );
        }
        store
            .connection()
            .execute(
                "UPDATE questions SET status='IGNORED',reason='致谢或结束' WHERE id=?",
                [id],
            )
            .unwrap();
        if !response.is_empty() {
            store.connection().execute("INSERT INTO messages(group_name,side,kind,text,role,seen_at) VALUES('测试','right','text',?,'human',?)",params![response,at]).unwrap();
        }
        match delivery {
            "ledger" => {
                store.put("send_ledger:测试",&json!([{"kind":"answer","question_id":id,"index":0,"text":"第18题选B","at":at}])).unwrap();
            }
            "archive" => {
                store
                    .put(
                        &format!("sent_answer_receipts:测试:{id}"),
                        &json!([{"kind":"answer","text":"第18题选B"}]),
                    )
                    .unwrap();
            }
            "pending" => {
                store
                    .put(
                        &format!("delivery_pending:{id}"),
                        &json!({"kind":"answer","phase":"submitting"}),
                    )
                    .unwrap();
            }
            "recall" => {
                store.connection().execute("UPDATE messages SET role='recalled',question_id=NULL WHERE question_id=? AND kind='text'",[id]).unwrap();
            }
            _ => {}
        }
        let reminder = add(
            &mut store,
            student,
            "text",
            "＠乙老师",
            now + if delivery == "expired" { 90000. } else { 60. },
        );
        if student == "待解" {
            assert_eq!(reminder, id);
            assert_eq!(row(&store, id)["status"], "READY");
            assert_eq!(row(&store, id)["updated_at"], now + 1.);
        } else {
            assert_ne!(reminder, id, "{student}");
            assert_eq!(row(&store, id)["status"], "IGNORED");
        }
    }
    for status in ["ANSWERED", "SENDING"] {
        let id = add(&mut store, status, "text", "请讲解第12题", now);
        store
            .connection()
            .execute(
                "UPDATE questions SET status=? WHERE id=?",
                params![status, id],
            )
            .unwrap();
        assert_eq!(
            add(&mut store, status, "text", "＠甲老师", now + 90000.),
            id
        );
        assert_eq!(row(&store, id)["status"], status);
        assert_eq!(row(&store, id)["updated_at"], now);
    }
    let photo = dir.path().join("synthetic.png");
    image::RgbImage::new(12, 12).save(&photo).unwrap();
    for (student, words) in [
        ("询问甲", "老师第18题怎么定位"),
        ("询问乙", "第18题是不是不用翻译全文？"),
        ("询问丙", "请讲第18题"),
    ] {
        let id = add(&mut store, student, "text", words, now);
        store
            .connection()
            .execute(
                "UPDATE questions SET status='IGNORED',reason='致谢或结束' WHERE id=?",
                [id],
            )
            .unwrap();
        assert_eq!(
            add(&mut store, student, "text", "＠乙老师", now + 5.),
            id,
            "{words}"
        );
        assert_eq!(row(&store, id)["status"], "READY");
    }
    for (student, words, expected) in [
        ("看这题", "还有这一题", true),
        ("撤销请求", "这个不用讲", false),
        ("缺照片", "还有这一题", false),
        ("多收件人", "还有这一题", false),
    ] {
        let id = add(&mut store, student, "image", "题面", now);
        if student != "缺照片" {
            store
                .connection()
                .execute(
                    "UPDATE messages SET image_path=? WHERE question_id=?",
                    params![photo.to_str(), id],
                )
                .unwrap();
        }
        add(&mut store, student, "text", words, now + 1.);
        store
            .connection()
            .execute(
                "UPDATE questions SET status='IGNORED',reason='致谢或结束' WHERE id=?",
                [id],
            )
            .unwrap();
        let other = add(&mut store, "另一同学", "text", "请讲解第15题", now + 2.);
        let addressed = if student == "多收件人" {
            "＠另一同学 ＠多收件人 选B"
        } else {
            "＠另一同学 选B"
        };
        store.connection().execute("INSERT INTO messages(group_name,side,kind,text,role,seen_at) VALUES('测试','right','text',?,'human',?)",params![addressed,at]).unwrap();
        store.connection().execute("INSERT INTO messages(group_name,side,kind,text,role,seen_at) VALUES('测试','right','text','接下来看第15题','self',?)",[at]).unwrap();
        store
            .put(
                "send_ledger:测试",
                &json!([{"question_id":other,"kind":"answer","text":"接下来看第15题","at":at}]),
            )
            .unwrap();
        let actual = add(&mut store, student, "text", "＠乙老师", now + 5.);
        assert_eq!(actual == id, expected, "{student}");
        if expected {
            let mut current = row(&store, id);
            let evidence =
                question_context::before_photo_reviews(&store, &current, "老师", 1500).unwrap();
            let mut q = json!({"id":id,"parts":evidence.parts,"history":evidence.history,"image_catalog":evidence.catalog});
            assert!(matches!(
                worker::begin(&mut store, &st, &mut current, &mut q, &Thanks, now + 6.).unwrap(),
                worker::IntakeOutcome::Plan
            ));
            assert_eq!(q["intent"]["action"], "PLAN");
            assert_eq!(q["parts"][0]["image_path"], photo.to_str().unwrap());
        }
    }
}

#[test]
fn fs_ticket_001_consecutive_messages_merge_and_isolate_across_students_and_groups() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (q1, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-hash-001"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    let (q1_followup, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "老师帮我讲一下第24题"),
        false,
        1015.0,
        "2026-12-01T10:00:15+09:00",
    )
    .unwrap();
    assert_eq!(
        q1, q1_followup,
        "same student consecutive messages must merge"
    );

    // Different student in same group gets a distinct ticket.
    let (q2, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生乙", "text", "我也想问第24题"),
        false,
        1020.0,
        "2026-12-01T10:00:20+09:00",
    )
    .unwrap();
    assert_ne!(q1, q2);

    // Same student name in a different group must never link to the first group's ticket.
    let (q3, _) = record_student(
        store.connection_mut(),
        &msg("测试2群", "学生甲", "text", "老师第24题"),
        false,
        1025.0,
        "2026-12-01T10:00:25+09:00",
    )
    .unwrap();
    assert_ne!(q1, q3);
}

#[test]
fn fs_ticket_002_supplement_during_answering_resets_stale_plan_while_bare_ack_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (qid, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "帮看阅读A篇"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();

    // Simulate ticket already answered before delivery starts.
    store
        .connection()
        .execute(
            "UPDATE questions SET status='ANSWERED', kind='阅读理解', answer='旧讲解', plan='[{\"type\":\"阅读理解\"}]', sent_segments=0 WHERE id=?",
            [qid],
        )
        .unwrap();

    // Bare acknowledgement must not reset the answered ticket.
    let (qid_ack, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "好的谢谢老师"),
        false,
        1050.0,
        "2026-12-01T10:00:50+09:00",
    )
    .unwrap();
    assert_eq!(qid_ack, qid);
    let status: String = store
        .connection()
        .query_row("SELECT status FROM questions WHERE id=?", [qid], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "ANSWERED");

    // Supplementing a new photo before send starts must reset back to COLLECTING and clear stale draft/plan.
    let (qid_img, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-hash-002"),
        false,
        1080.0,
        "2026-12-01T10:01:20+09:00",
    )
    .unwrap();
    assert_eq!(qid_img, qid);
    let row = rows(
        store.connection(),
        "SELECT status, kind, answer, plan FROM questions WHERE id=?",
        [qid],
    )
    .unwrap()
    .pop()
    .unwrap();
    assert_eq!(row["status"], "COLLECTING");
    assert!(row["kind"].is_null());
    assert!(row["answer"].is_null());
    assert!(row["plan"].is_null());
}

#[test]
fn fs_ticket_003_local_intent_queues_text_review_without_discarding_in_progress_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (qid, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-hash-001"),
        true,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute("UPDATE questions SET status='ANSWERING' WHERE id=?", [qid])
        .unwrap();

    // When local_intent=true, a text message arriving while ANSWERING queues review:{id} instead of clobbering status.
    let (qid_rev, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "顺便也看下第25题"),
        true,
        1030.0,
        "2026-12-01T10:00:30+09:00",
    )
    .unwrap();
    assert_eq!(qid_rev, qid);
    let status: String = store
        .connection()
        .query_row("SELECT status FROM questions WHERE id=?", [qid], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "ANSWERING");
    assert_eq!(
        store.get(&format!("review:{qid}")).unwrap(),
        Some(json!(["顺便也看下第25题"]))
    );
}

#[test]
fn fs_ticket_004_mid_send_supplement_interrupts_only_incomplete_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (qid, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "只发了题号没发图"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute("UPDATE questions SET status='SENDING' WHERE id=?", [qid])
        .unwrap();
    store
        .put(&format!("incomplete:{qid}"), &json!(true))
        .unwrap();

    // Student sends the missing photo mid-delivery -> sets interrupt:{id} on the same ticket.
    let (qid_supp, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-hash-missing-page"),
        false,
        1120.0,
        "2026-12-01T10:02:00+09:00",
    )
    .unwrap();
    assert_eq!(qid_supp, qid);
    assert!(store.get(&format!("interrupt:{qid}")).unwrap().is_some());

    // If a SENDING ticket is NOT marked incomplete, a new message starts a new follow-up ticket cleanly.
    let (qid_complete, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生乙", "text", "完整题面"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute(
            "UPDATE questions SET status='SENDING' WHERE id=?",
            [qid_complete],
        )
        .unwrap();
    let (qid_new, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生乙", "text", "另外再问一道作文"),
        false,
        1150.0,
        "2026-12-01T10:02:30+09:00",
    )
    .unwrap();
    assert_ne!(qid_new, qid_complete);
}

#[test]
fn fs_ticket_005_marks_confirmation_reopens_waiting_ticket_but_doubt_starts_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (qid, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-marks"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute(
            "UPDATE questions SET status='SENT', kind='确认批改', sent_segments=1 WHERE id=?",
            [qid],
        )
        .unwrap();

    // Doubtful reply ("还没改") must NOT blindly reopen as marks_confirmed.
    let (qid_doubt, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "还没对答案呢"),
        false,
        1200.0,
        "2026-12-01T10:03:20+09:00",
    )
    .unwrap();
    assert_ne!(qid_doubt, qid);

    // Clean confirmation on a separate student's 确认批改 ticket reopens and marks confirmed.
    let (qid2, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生丙", "image", "img-marks-2"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute(
            "UPDATE questions SET status='SENT', kind='确认批改', sent_segments=1 WHERE id=?",
            params![qid2],
        )
        .unwrap();
    let (qid2_confirm, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生丙", "text", "对，是改好了的"),
        false,
        1250.0,
        "2026-12-01T10:04:10+09:00",
    )
    .unwrap();
    assert_eq!(qid2_confirm, qid2);
    assert_eq!(
        store.get(&format!("marks_confirmed:{qid2}")).unwrap(),
        Some(json!(true))
    );
}

#[test]
fn fs_ticket_016_photo_only_nickname_is_an_identifier_not_student_words() {
    // A synthetic nickname that reads like a sentence when printed as `学生：<nickname>`.
    let nickname = "我从不撒谎";
    let photo = |id: i64| {
        json!({"id":id,"kind":"image","role":"student","question_id":2,
            "text":"32. How does the author account for airships' return?\nA. By listing advantages."})
    };
    let mut q = json!({
        "id": 2,
        "student": nickname,
        "parts": [photo(21), photo(22)],
        "history": [{
            "id": 1, "status": "SENT", "kind": "阅读理解", "summary": "31 A",
            "answer": "同学，31 题看尾段。", "parts": [photo(11)]
        }]
    });
    let task = json!({"type":"阅读理解","targets":"全部","images":[]});
    let identity = answer_autopilot::brain::student_identity(nickname);
    assert!(identity.contains("不是学生说的话"));

    let old_dialogue_line = format!("学生：{nickname}");
    let current = turns::current_words(&q, &task, &[], false, 1);
    assert_eq!(current.lines().next(), Some(identity.as_str()));
    assert!(!current.contains(&old_dialogue_line), "{current}");
    assert!(!current.contains("[学生文字"), "{current}");

    let history = turns::history(&q, &task, &[], false, false, 1, false);
    let asked = history[0]["content"].as_str().unwrap();
    assert_eq!(asked.lines().next(), Some(identity.as_str()));
    assert!(!asked.contains(&old_dialogue_line), "{asked}");

    // Planning material built without an image catalog uses the same label.
    q.as_object_mut().unwrap().remove("history");
    let planning = answer_autopilot::materials::material(&q, None, &json!({})).unwrap();
    assert!(planning.contains(&identity), "{planning}");
    assert!(!planning.contains(&old_dialogue_line), "{planning}");
}
