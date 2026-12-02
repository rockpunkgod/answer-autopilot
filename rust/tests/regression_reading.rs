use answer_autopilot::{
    config::Settings,
    cursor::{
        controls::Rect,
        fingerprint::{norm_name, same as same_cursor_observation},
        read_anchor::{minute, recall},
        reader_roles::{TeacherMemory, canonical},
        receipts::{ChatPage, capture_boundary, same},
    },
    duty::{group_on, in_duty},
    intake_text::{bare_ack, question_numbers, settled_numbers},
    store::Store,
};
use chrono::{DateTime, Utc};
use serde_json::json;

fn utc(iso: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(iso)
        .unwrap()
        .with_timezone(&Utc)
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_read_012_first_unread_badge_breaks_normal_read_ties() {
    use answer_autopilot::cursor::{kernel::select_job, queue, reader::Reader};

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    let mut settings = Settings::load(dir.path());
    settings.values["groups"] = json!([
        "fixture-a",
        "fixture-b",
        "fixture-d",
        "fixture-r",
        "fixture-z"
    ]);
    settings.values["test_mode"] = json!(false);
    let enabled = ["fixture-a", "fixture-b", "fixture-r", "fixture-z"].map(str::to_owned);
    let when = 1_000.;
    for group in &enabled {
        db.execute(
            "INSERT INTO groups(name,enabled,initialized) VALUES(?,1,1)",
            [group],
        )
        .unwrap();
    }
    db.execute("INSERT INTO groups(name,enabled) VALUES('fixture-d',0)", [])
        .unwrap();
    db.execute(
        "UPDATE groups SET retry_at=? WHERE name='fixture-r'",
        [when + 30.],
    )
    .unwrap();

    let mut reader = Reader::default();
    for group in ["fixture-d", "fixture-r", "fixture-z"] {
        reader.notify(group, "侧栏出现未读角标（2 条）", true, when);
    }
    reader.notify("fixture-z", "当前打开的群画面有变化", true, when);
    let ready = reader.ready(db, &settings, when, true).unwrap();
    assert_eq!(
        ready
            .iter()
            .map(|job| job.group.as_str())
            .collect::<Vec<_>>(),
        ["fixture-z", "fixture-a", "fixture-b"]
    );
    assert_eq!(ready[0].priority, ready[1].priority);
    let select = |reader: &mut Reader, on_duty| {
        let ready = reader.ready(db, &settings, when, on_duty).unwrap();
        let sends = queue::schedule(db, &enabled, when, 300., true).unwrap();
        select_job(&ready, &sends.ready, &Default::default())
    };
    assert_eq!(
        select(&mut reader, true),
        Some(("read:fixture-z".into(), false))
    );

    db.execute(
        "INSERT INTO questions(group_name,student,status) VALUES('fixture-a','合成学生甲','NEEDS_CONTEXT')",
        [],
    )
    .unwrap();
    assert_eq!(select(&mut reader, true), Some(("context".into(), false)));

    db.execute(
        "INSERT INTO questions(group_name,student,status,ack_state) VALUES('fixture-b','合成学生乙','READY','DUE')",
        [],
    )
    .unwrap();
    assert_eq!(
        select(&mut reader, true),
        Some(("send:fixture-b".into(), true))
    );

    reader.notify("fixture-b", "侧栏出现未读角标", true, when);
    assert_eq!(
        select(&mut reader, true),
        Some(("read:fixture-b".into(), false))
    );

    let mut off_duty = Reader::default();
    off_duty.notify("fixture-z", "侧栏出现未读角标", true, when);
    let ready = off_duty.ready(db, &settings, when, false).unwrap();
    assert_eq!(
        ready.iter().map(|job| job.kind).collect::<Vec<_>>(),
        ["context"]
    );
    assert_eq!(
        select(&mut off_duty, false),
        Some(("send:fixture-b".into(), true))
    );
}

#[test]
fn fs_read_006_unicode_letter_names_keep_distinct_senders() {
    for name in ["λ", "Λ", "ν", "Ж", "Мария", "かな", "한", "𠮷"] {
        assert_eq!(norm_name(name), name);
    }
    assert_eq!(norm_name(" α\u{301} "), "ά");
    assert_eq!(norm_name(" W张 λ "), "w张");
    for missing in ["", "  ", "@", "☀️", "λ!", "α-β", "α β", "٣", "\u{345}"] {
        assert!(norm_name(missing).is_empty(), "{missing:?}");
    }

    let bubble = |sender: &str| json!({"side":"left","kind":"text","fingerprint":"same observed words","sender":sender});
    let observed = bubble("λ");
    assert!(same(&observed, &bubble("λ")));
    for distinct in ["Λ", "ν", "川", "☀️"] {
        assert!(!same(&observed, &bubble(distinct)), "{distinct}");
    }
    assert!(!same(&bubble("Μαρίνα"), &bubble("Μαρίναα")));
    assert!(!same(&bubble("Мария"), &bubble("Марияя")));
    assert!(!same_cursor_observation(
        &bubble("Μαρίνα"),
        &bubble("Μαρίναα"),
        0.8,
        0.88,
    ));
    assert!(same_cursor_observation(
        &bubble("Μαρίνα"),
        &bubble("Μαρι\u{301}να"),
        0.8,
        0.88,
    ));

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    let group = "合成测试群";
    for name in ["Марияя", "Μαρίνα", "许老师"] {
        assert_eq!(canonical(db, group, name, false).unwrap(), name);
    }
    assert_eq!(canonical(db, group, "Мария", false).unwrap(), "Мария");
    assert_eq!(canonical(db, group, "Μαρίμα", true).unwrap(), "Μαρίμα");
    assert_eq!(
        canonical(db, group, "Μαρι\u{301}να", true).unwrap(),
        "Μαρίνα"
    );
    assert_eq!(canonical(db, group, "许老", false).unwrap(), "许老师");
}

#[test]
fn unicode_teacher_mentions_ack_and_reply_only_to_the_exact_student() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    let group = "合成教师测试群";
    let now = chrono::Local::now();
    let at = now.to_rfc3339();
    let epoch = now.timestamp() as f64;
    let insert = |name: &str| {
        db.execute(
            "INSERT INTO questions(group_name,student,status,created_at) VALUES(?,?,'READY',?)",
            [group, name, &at],
        )
        .unwrap();
        db.last_insert_rowid()
    };
    let (short, long, upper, chinese) = (insert("λ"), insert("λλ"), insert("Λ"), insert("中文甲"));
    let state = |id: i64| {
        db.query_row(
            "SELECT status,ack_state FROM questions WHERE id=?",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap()
    };
    let mut memory = TeacherMemory::default();
    let mut reply = |text: &str, ack| {
        memory
            .reply(db, group, text, &serde_json::Value::Null, ack, epoch, &at)
            .unwrap()
    };
    assert_eq!(reply("＠λλ 收到", Some(true)), None);
    assert_eq!(state(long).1, "SENT");
    assert_eq!(state(short).1, "PENDING");
    assert_eq!(state(upper).1, "PENDING");
    assert_eq!(reply("＠中文甲 收到", Some(true)), None);
    assert_eq!(state(chinese).1, "SENT");
    assert_eq!(
        reply("@λ 先读这道题的原句，再判断从句作用。", Some(false)),
        Some(short)
    );
    assert_eq!(state(short).0, "HUMAN");
    assert_eq!(state(long).0, "READY");
    assert_eq!(
        reply("＠λλλ 这道题先找主句的谓语和宾语。", Some(false)),
        None
    );
    assert_eq!(
        reply("＠Λ 这道题先核对原文中的限定词。", Some(false)),
        Some(upper)
    );
    assert_eq!(state(upper).0, "HUMAN");
    assert_eq!(state(chinese).0, "READY");

    let (first, second, mixed, decorated) =
        (insert("α"), insert("β"), insert("β甲"), insert("β，花"));
    assert_eq!(reply("@α 先看第一段里的转折词。", Some(false)), Some(first));
    assert_eq!(
        reply("@β， 先看第二段里的转折词。", Some(false)),
        Some(second)
    );
    assert_eq!(reply("＠β甲：收到", None), None);
    assert_eq!(state(mixed), ("READY".into(), "SENT".into()));
    assert_eq!(reply("@β，花 收到", None), None);
    assert_eq!(state(decorated), ("READY".into(), "SENT".into()));
    assert_eq!(reply("＠β甲：先找出第一段的主题句。", None), Some(mixed));
    assert_eq!(reply("@β，花 这里看第二段的解释。", None), Some(decorated));
    assert_eq!(reply("@β2， 先看第二段里的转折词。", Some(false)), None);
    assert_eq!(reply("@β陌， 先看第二段里的转折词。", Some(false)), None);
    assert_eq!(reply("@δ， 先看第二段里的转折词。", Some(false)), None);
    assert_eq!(reply("@λ! 先读完整的原句。", Some(false)), None);
}

#[test]
fn fs_read_001_cross_midnight_and_weekend_duty_windows() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Settings::load(dir.path());
    s.values["duty_hours"] = json!("19:00-08:00");
    s.values["weekend_duty_start"] = json!("11:00");
    s.values["duty_timezone"] = json!("Asia/Tokyo");
    s.values["test_mode"] = json!(false);

    // Friday 18:59 JST -> outside duty; 19:00 JST -> inside duty.
    assert!(!in_duty(&s, utc("2026-11-27T18:59:00+09:00")));
    assert!(in_duty(&s, utc("2026-11-27T19:00:00+09:00")));
    // Saturday 07:59 JST belongs to Friday's overnight shift; 08:00 JST closes it.
    assert!(in_duty(&s, utc("2026-11-28T07:59:00+09:00")));
    assert!(!in_duty(&s, utc("2026-11-28T08:00:00+09:00")));
    // Saturday weekend shift starts early at 11:00 JST.
    assert!(!in_duty(&s, utc("2026-11-28T10:59:00+09:00")));
    assert!(in_duty(&s, utc("2026-11-28T11:00:00+09:00")));
    // Monday 07:30 JST still belongs to Sunday's shift; 11:30 JST is closed (weekday).
    assert!(in_duty(&s, utc("2026-11-30T07:30:00+09:00")));
    assert!(!in_duty(&s, utc("2026-11-30T11:30:00+09:00")));

    // Test mode forces 24/7 duty and isolates only the configured test group.
    s.values["test_mode"] = json!(true);
    s.values["test_group"] = json!("测试");
    assert!(in_duty(&s, utc("2026-11-30T11:30:00+09:00")));
    assert!(group_on(&s, &json!({"name": "测试", "enabled": 0})));
    assert!(!group_on(&s, &json!({"name": "正式答疑群A", "enabled": 1})));
}

#[test]
fn fs_read_002_cross_day_clock_anchors_and_recall_notices() {
    assert_eq!(
        minute("23:55", "2026-11-28T23:56:00+09:00"),
        Some((
            chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap(),
            23,
            55
        ))
    );
    assert_eq!(
        minute("昨天 23：50", "2026-11-29T00:05:00+09:00"),
        Some((
            chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap(),
            23,
            50
        ))
    );
    assert_eq!(
        minute("前天 08:10", "2026-11-29T09:00:00+09:00"),
        Some((
            chrono::NaiveDate::from_ymd_opt(2026, 11, 27).unwrap(),
            8,
            10
        ))
    );
    assert_eq!(
        minute("星期五 19:30", "2026-11-29T10:00:00+09:00"),
        Some((
            chrono::NaiveDate::from_ymd_opt(2026, 11, 27).unwrap(),
            19,
            30
        ))
    );
    assert_eq!(minute("25:00", "2026-11-29T10:00:00+09:00"), None);

    assert_eq!(recall("你撤回了一条消息"), Some((true, String::new())));
    assert_eq!(
        recall("来自微信的同学甲撤回了一条消息"),
        Some((false, "同学甲".to_owned()))
    );
    assert_eq!(recall("超过两分钟的消息无法撤回"), None);
}

#[test]
fn fs_read_003_boundary_rejects_bottom_cut_tall_bubble_and_matches_stable_tail() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let chat = Rect {
        left: 200,
        top: 60,
        right: 900,
        bottom: 700,
    };

    // Last bubble cut at the bottom (not top-only) must refuse capture so we never drift the cursor.
    let bottom_cut = ChatPage {
        chat,
        rows: vec![json!({
            "side": "left",
            "sender": "学生A",
            "kind": "text",
            "fingerprint": "这是一段很长的题干消息",
            "text": "这是一段很长的题干消息",
            "cut": true,
            "box": [220, 500, 860, 700]
        })],
    };
    let err = capture_boundary(store.connection(), "测试", &bottom_cut).unwrap_err();
    assert!(err.to_string().contains("底部未显示"));

    // Clean bubbles produce version-4 boundary tail capped at 4 non-center rows.
    let clean = ChatPage {
        chat,
        rows: vec![
            json!({"side":"center","text":"昨天 23:55"}),
            json!({"side":"left","sender":"学生A","kind":"text","fingerprint":"请看第12题为什么选B","text":"请看第12题为什么选B","cut":false,"box":[220,100,600,150]}),
            json!({"side":"left","sender":"学生A","kind":"image","fingerprint":"0000000000000000","text":"","cut":false,"box":[220,170,420,380]}),
        ],
    };
    let b = capture_boundary(store.connection(), "测试", &clean).unwrap();
    assert_eq!(b["version"], 4);
    assert_eq!(b["tail"].as_array().unwrap().len(), 2);
}

#[test]
fn fs_read_004_bubble_matching_tolerates_minor_ocr_jitter_but_rejects_distinct_history() {
    let m1 = json!({
        "side": "left",
        "sender": "学生甲",
        "kind": "text",
        "fingerprint": "老师请问第21题和第22题为什么不能选C选项呢我看原文提到了",
        "sender_cut": false
    });
    let m1_ocr_jitter = json!({
        "side": "left",
        "sender": "学生甲",
        "kind": "text",
        "fingerprint": "老师请问第21题和第22题为什么不能选C选项呢我看原文提到T",
        "sender_cut": false
    });
    let m_different_history = json!({
        "side": "left",
        "sender": "学生甲",
        "kind": "text",
        "fingerprint": "昨天那篇完形填空第41题我已经听懂了谢谢老师",
        "sender_cut": false
    });
    assert!(same(&m1, &m1_ocr_jitter));
    assert!(!same(&m1, &m_different_history));

    // Image hash tolerance (64-char binary fingerprint: Hamming <= 40 matches; 56+ diff does not).
    let img_a =
        json!({"side":"left","sender":"学生甲","kind":"image","fingerprint":"0".repeat(64)});
    let img_near = json!({"side":"left","sender":"学生甲","kind":"image","fingerprint":format!("{}{}", "0".repeat(56), "1".repeat(8))});
    let img_far =
        json!({"side":"left","sender":"学生甲","kind":"image","fingerprint":"1".repeat(64)});
    assert!(same(&img_a, &img_near));
    assert!(!same(&img_a, &img_far));
}

#[test]
fn fs_read_005_mixed_text_acknowledgements_and_question_range_parsing() {
    assert!(bare_ack("谢谢老师～"));
    assert!(bare_ack("＠晨晨老师 [表情] 好的明白啦"));
    assert!(!bare_ack("老师第3题为什么不选A？"));
    assert!(!bare_ack("还没懂第5题"));

    let nums = question_numbers("帮我看第12-15题、第三题，还有第28题；这篇是2026年3月5日做的共4篇")
        .unwrap();
    for expected in [3, 12, 13, 14, 15, 28] {
        assert!(nums.contains(&expected), "missing {expected} in {nums:?}");
    }
    // Years/dates/counts with units (4篇, 2026年, 3月, 5日) must not pollute question numbers.
    assert!(!nums.contains(&4));
    assert!(!nums.contains(&2026));
    assert!(!nums.contains(&5));

    let settled = settled_numbers("第12题明白了。第15题还是不懂为什么选B？").unwrap();
    assert!(settled.contains(&12));
    assert!(!settled.contains(&15));
}
