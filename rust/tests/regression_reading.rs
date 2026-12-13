use answer_autopilot::{
    config::Settings,
    cursor::{
        controls::Rect,
        fingerprint::{norm_name, read_name, same as same_cursor_observation},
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
    let ready = reader.ready(db, &settings, when).unwrap();
    assert_eq!(
        ready
            .iter()
            .map(|job| job.group.as_str())
            .collect::<Vec<_>>(),
        ["fixture-z", "fixture-a", "fixture-b"]
    );
    assert_eq!(ready[0].priority, ready[1].priority);
    let select = |reader: &mut Reader| {
        let ready = reader.ready(db, &settings, when).unwrap();
        let sends = queue::schedule(db, &enabled, when, 300., true).unwrap();
        select_job(&ready, &sends.ready, &Default::default())
    };
    assert_eq!(select(&mut reader), Some(("read:fixture-z".into(), false)));

    db.execute(
        "INSERT INTO questions(group_name,student,status) VALUES('fixture-a','合成学生甲','NEEDS_CONTEXT')",
        [],
    )
    .unwrap();
    assert_eq!(select(&mut reader), Some(("context".into(), false)));

    db.execute(
        "INSERT INTO questions(group_name,student,status,ack_state) VALUES('fixture-b','合成学生乙','READY','DUE')",
        [],
    )
    .unwrap();
    assert_eq!(select(&mut reader), Some(("send:fixture-b".into(), true)));

    reader.notify("fixture-b", "侧栏出现未读角标", true, when);
    assert_eq!(select(&mut reader), Some(("read:fixture-b".into(), false)));
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_read_050_reads_and_task_table_continue_outside_the_answer_window() {
    use answer_autopilot::cursor::reader::Reader;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    let mut st = Settings::load(dir.path());
    st.values["duty_hours"] = json!("19:00-08:00");
    st.values["duty_timezone"] = json!("Asia/Tokyo");
    st.values["test_mode"] = json!(false);
    st.values["groups"] = json!(["fixture-reading", "fixture-closed", "fixture-retry"]);
    let moment = utc("2026-11-27T12:00:00+09:00");
    assert!(!in_duty(&st, moment));
    let when = moment.timestamp() as f64;
    db.execute(
        "INSERT INTO groups(name, enabled, retry_at) VALUES ('fixture-reading',1,0),('fixture-closed',0,0),('fixture-retry',1,?)",
        [when + 120.],
    )
    .unwrap();
    let mut reader = Reader::default();
    let ready = reader.ready(db, &st, when).unwrap();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].name, "read:fixture-reading");
    let (table, _) = reader.table(db, &st, when, &ready).unwrap();
    let state = |name: &str| &table.iter().find(|r| r["group"] == name).unwrap()["state"];
    assert_eq!(state("fixture-reading"), "READY");
    assert_eq!(state("fixture-closed"), "SUSPENDED");
    assert_eq!(state("fixture-retry"), "BLOCKED");

    store
        .put("calibrate:fixture-retry", &json!({"skip_open":false}))
        .unwrap();
    let ready = reader.ready(db, &st, when).unwrap();
    assert_eq!(
        (ready[0].name.as_str(), ready[0].priority),
        ("read:fixture-retry", 3)
    );
}

#[test]
fn fs_read_006_unicode_letter_names_keep_distinct_senders() {
    for name in ["λ", "Λ", "ν", "Ж", "Мария", "かな", "한", "𠮷"] {
        assert_eq!(norm_name(name), name);
    }
    assert_eq!(norm_name(" α\u{301} "), "ά");
    assert_eq!(norm_name(" W张 λ "), "w张");
    for missing in ["", "  ", "@", "λ!", "α-β", "α β", "٣", "\u{345}"] {
        assert!(norm_name(missing).is_empty(), "{missing:?}");
        assert!(!read_name(missing), "{missing:?}");
    }
    // OCR output of symbols alone is still not a read nickname (AA-017), but an
    // emoji nickname read from WeCom's own emoji images is an exact key (AA-039).
    assert!(!read_name("☀️") && read_name("λ") && read_name("川"));
    assert_eq!(norm_name("☀️"), "☀");
    assert_ne!(norm_name("☀️"), norm_name("🌨️"));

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
fn fs_read_077_teacher_reply_respects_quoted_sender_over_duplicate_text() {
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let db = store.connection();
    let group = "合成引用测试群";
    let now = chrono::Local::now();
    let at = now.to_rfc3339();
    let epoch = now.timestamp() as f64;
    let shared = "能讲一下这个空的时态吗";
    let insert = |name: &str| {
        db.execute(
            "INSERT INTO questions(group_name,student,status,created_at) VALUES(?,?,'READY',?)",
            [group, name, &at],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        db.execute("INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,role,question_id,seen_at) VALUES(?,'left',?,'text',?,?,'student',?,?)",
            rusqlite::params![group,name,shared,shared,id,at]).unwrap();
        id
    };
    let older = insert("学生甲");
    let newer = insert("甲");
    let mut memory = TeacherMemory::default();
    let mut reply = |text: &str, who: &str, ack| {
        let quote = if who.is_empty() {
            serde_json::Value::Null
        } else {
            json!({"sender":who,"text":shared})
        };
        memory
            .reply(db, group, text, &quote, Some(ack), epoch, &at)
            .unwrap()
    };
    let state = |id| {
        db.query_row(
            "SELECT status,ack_state FROM questions WHERE id=?",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .unwrap()
    };
    assert_eq!(
        reply("先看主句的时态，再看时间状语。", "学生甲", false),
        Some(older)
    );
    assert_eq!(state(newer), ("READY".into(), "PENDING".into()));
    assert_eq!(reply("这里要用过去时。", "另一位学生", false), None);
    assert_eq!(reply("＠学生甲 收到", "", true), None);
    assert_eq!(state(newer), ("READY".into(), "PENDING".into()));
    assert_eq!(reply("＠学生甲 继续看题干提示。", "", false), Some(older));
    assert_eq!(
        reply("先看这里 ＠学生甲 这题应该用过去时。", "", false),
        Some(older)
    );
    assert_eq!(reply("＠学生甲这道题要用过去时。", "", false), Some(older));
    assert_eq!(reply("＠学生甲同桌 这道题要用过去时。", "", false), None);
    let third = insert("学生丙");
    assert_eq!(reply("＠学生丙收到", "", true), None);
    assert_eq!(state(third), ("READY".into(), "SENT".into()));
    assert_eq!(reply("＠学生丙选B。", "", false), Some(third));
    assert_eq!(state(third), ("HUMAN".into(), "SENT".into()));
    assert_eq!(state(newer), ("READY".into(), "PENDING".into()));
    assert_eq!(reply("收到", "甲", true), None);
    assert_eq!(state(newer), ("READY".into(), "SENT".into()));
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
fn fs_read_013_recall_notice_must_replace_the_matching_bubble() {
    use answer_autopilot::cursor::read_anchor::{Changes, anchor};
    let text = |id, side, sender, body| json!({"id":id,"side":side,"kind":"text","sender":sender,"fingerprint":body,"text":body});
    let old = text(1, "center", "", "同学甲撤回了一条消息");
    let reply = text(2, "right", "", "上一轮回复已经发出作为单独的可识别记录");
    let request = text(
        3,
        "left",
        "同学甲",
        "老师能帮忙看一下我这篇作文的结构和内容吗",
    );
    let photo = json!({"id":4,"side":"left","kind":"image","sender":"同学甲","fingerprint":"0".repeat(256)});
    let mut loaded = photo.clone();
    loaded["fingerprint"] = json!("1".repeat(256));
    let run = |history: &[&serde_json::Value], visible: &[&serde_json::Value]| {
        let tail: Vec<_> = history.iter().rev().map(|r| (*r).clone()).collect();
        let view: Vec<_> = visible.iter().map(|r| (*r).clone()).collect();
        let mut changes = Changes::default();
        let index = anchor(
            &view,
            &tail,
            "2026-01-01T12:01:00",
            "收到",
            true,
            false,
            &mut changes,
        );
        (index, changes)
    };
    let tail = [&old, &reply, &request, &photo];
    let pointer = text(5, "left", "同学甲", "这张是题目");
    // Later reads can put the very same photo before the long request, with its caption.
    let (_, changes) = run(&tail, &[&old, &reply, &photo, &pointer, &request]);
    assert!(changes.recalled.is_empty());
    let (index, changes) = run(&tail, &[&old, &reply, &request, &loaded]);
    assert_eq!(index, Some(3));
    assert!(changes.recalled.is_empty());
    assert_eq!(changes.reloaded, vec![(4, "1".repeat(256))]);
    let (_, changes) = run(&tail, &[&old, &reply, &request]);
    assert!(changes.recalled.is_empty());
    let (_, changes) = run(&tail, &[&old, &reply, &request, &old]);
    assert_eq!(changes.recalled, vec![4]);
    let durable: Vec<_> = tail.iter().rev().map(|m| (*m).clone()).collect();
    let mut screen = durable.clone();
    for m in &mut screen {
        m.as_object_mut().unwrap().remove("id");
    }
    let visible = [old.clone(), reply.clone(), request.clone(), old.clone()];
    let (index, changes) = answer_autopilot::cursor::read_anchor::history_anchor(
        &visible,
        Some(&screen),
        &durable,
        "2026-01-01T12:01:00",
        "收到",
        true,
    );
    assert_eq!(index, Some(2));
    assert_eq!(changes.recalled, vec![4]);
    // A previously recorded notice in the same gap also needs its own occurrence.
    let tail = [&reply, &request, &old, &photo];
    let (_, changes) = run(&tail, &[&reply, &request, &old]);
    assert!(changes.recalled.is_empty());
    let (_, changes) = run(&tail, &[&reply, &request, &old, &old]);
    assert_eq!(changes.recalled, vec![4]);
    let other_photo = json!({"id":6,"side":"left","kind":"image","sender":"同学乙","fingerprint":"0".repeat(256)});
    let other_notice = text(7, "center", "", "同学乙撤回了一条消息");
    let tail = [&reply, &request, &photo, &other_photo];
    let (_, changes) = run(&tail, &[&reply, &request, &old, &other_notice]);
    assert_eq!(changes.recalled, vec![4, 6]);
    let (_, changes) = run(&tail, &[&reply, &request, &other_notice, &old]);
    assert!(changes.recalled.is_empty());
}

#[test]
fn fs_read_014_leading_one_ocr_loss_keeps_read_boundary() {
    use answer_autopilot::cursor::{fingerprint::text_key, read_anchor::history_anchor};
    use serde_json::Value;

    // Synthetic text and photo hashes; order and missing leading stroke mirror AA-036.
    let row = |side: &str, sender: &str, body: &str| {
        json!({"side":side,"kind":"text","sender":sender,"text":body,
            "fingerprint":text_key(body),"seen_at":"2026-01-01T00:06:58+09:00"})
    };
    let photo =
        |fp: String| json!({"side":"left","kind":"image","sender":"青竹叶","fingerprint":fp});
    let images = [photo("0101".repeat(64)), photo("0011".repeat(64))];
    let ask = row("left", "青竹叶", "老师帮我看下这道题");
    let clock = row("center", "", "0:05");
    let ack = row("right", "", "青竹叶收到");
    let mut screen = vec![ack, clock.clone(), ask.clone(), images[1].clone()];
    // Actual saved screen tails contain only fingerprints for non-center rows.
    for m in &mut screen {
        if m["side"] != "center" {
            m["text"] = json!("");
        }
    }
    let mut durable = screen.clone();
    durable.push(images[0].clone());
    durable.push(row("center", "", "昨天23:59"));
    let mut seen_ask = ask.clone();
    seen_ask["sender"] = json!("一青竹叶");
    let seen_ack = row("right", "", "＠一青竹叶 收到");
    let send_clock = row("center", "", "0:16");
    let first = row("right", "", "@- 一青竹叶 同学，这里要先找到文章的主题句。");
    let second = row("right", "", "再结合下一段内容核对自己的答案。");
    let mut latest = vec![
        seen_ask.clone(),
        clock.clone(),
        seen_ack.clone(),
        send_clock.clone(),
        first.clone(),
    ];
    let find = |view: &[Value], tail: &[Value], at: &str| {
        let (index, changes) = history_anchor(view, Some(&screen), tail, at, "收到", false);
        assert!(changes.recalled.is_empty() && changes.reloaded.is_empty());
        index
    };
    // 00:16: latest page already contains the old request and its timed ACK.
    let at = "2026-01-01T00:16:49+09:00";
    assert_eq!(find(&latest, &durable, at), Some(2));
    let older = [
        row("center", "", "昨天23:59"),
        images[0].clone(),
        images[1].clone(),
    ];
    let joined = [older.as_slice(), latest.as_slice()].concat();
    assert_eq!(find(&joined, &durable, at), Some(5));

    // 00:18: reconstruct the reported stitched order (no second page snapshot).
    // The 0:16 before the request is an out-of-order center label, not a new student post.
    latest[2] = row("right", "", "一青竹叶收到 @-");
    latest.push(second.clone());
    let mut replay = [
        older.as_slice(),
        std::slice::from_ref(&send_clock),
        latest.as_slice(),
    ]
    .concat();
    let at = "2026-01-01T00:18:18+09:00";
    let boundary = find(&replay, &durable, at).expect("must recover the complete saved suffix");
    assert_eq!(boundary, 6);
    assert_eq!(
        &replay[boundary + 1..],
        &[send_clock.clone(), first.clone(), second.clone()]
    );
    assert_eq!(
        history_anchor(&replay, None, &durable, at, "收到", false).0,
        Some(boundary)
    );
    assert_eq!(
        history_anchor(&replay, Some(&screen), &durable, at, "收到", true).0,
        Some(boundary)
    );
    // Even if the durable fallback contains only the earlier images, prefer the complete
    // saved screen; otherwise that fallback would replay the old request and ACK.
    assert_eq!(find(&replay, &durable[3..], at), Some(boundary));

    // The active/shadow sequence locator must recover the same endpoint as the legacy reader.
    let saved_observations = answer_autopilot::cursor::state::observations(
        &screen.iter().rev().cloned().collect::<Vec<_>>(),
        "2026-01-01T00:06:58+09:00",
        0,
    );
    let state = json!({"observations": saved_observations});
    let observations = answer_autopilot::cursor::state::observations(&replay, at, 0);
    let matches = answer_autopilot::cursor::locator::match_sequence(&observations, &state, "收到");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["boundary"], json!(boundary));

    // An own send after a genuinely new student post must not move the boundary past it.
    let mut interleaved = replay.clone();
    interleaved.insert(boundary + 3, seen_ask.clone());
    assert_eq!(find(&interleaved, &durable, at), Some(boundary));
    assert_eq!(interleaved[boundary + 3], seen_ask);

    // A genuinely repeated question, after both own sends, belongs to the new suffix.
    replay.push(seen_ask.clone());
    assert_eq!(find(&replay, &durable, at), Some(boundary));
    assert_eq!(
        &replay[boundary + 1..],
        &[send_clock, first, second, seen_ask]
    );
    let advanced: Vec<_> = replay[..replay.len() - 1].iter().rev().cloned().collect();
    assert_eq!(
        history_anchor(&replay, Some(&advanced), &advanced, at, "收到", false).0,
        Some(replay.len() - 2)
    );

    // Exercise actual intake with a synthetic DB and ledger: the old request and
    // failed ACK must not be inserted again; ledger-confirmed answers remain self.
    use answer_autopilot::cursor::{delivery, ledger, read_anchor::Changes, reader_data};
    struct NoMaterial;
    impl reader_data::Material for NoMaterial {
        fn photo(
            &mut self,
            _: &rusqlite::Connection,
            _: usize,
        ) -> delivery::Result<(String, Option<String>)> {
            panic!("no new photo")
        }
        fn save_thumb(&mut self, _: usize, _: i64) {
            panic!("no new thumb")
        }
        fn teacher_ack(&mut self, _: &str) -> Option<bool> {
            panic!("no teacher ACK")
        }
    }
    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::load(home.path());
    settings.values["local_intent_enabled"] = json!(false);
    let group = "合成游标组";
    let mut store = Store::open(&home.path().join("autopilot.db")).unwrap();
    let db = store.connection_mut();
    db.execute("INSERT INTO questions(id,group_name,student,status,ack_state) VALUES(1,?,'青竹叶','SENDING','FAILED')", [group]).unwrap();
    db.execute("INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,role,question_id) VALUES(?,'left','青竹叶','text',?,?,'student',1)", rusqlite::params![group, ask["fingerprint"].as_str(), ask["text"].as_str()]).unwrap();
    let tx = db.transaction().unwrap();
    for (i, m) in replay[boundary + 2..boundary + 4].iter().enumerate() {
        ledger::append_at(
            &tx,
            &ledger::Receipt {
                group,
                text: m["text"].as_str().unwrap(),
                question_id: Some(1),
                index: Some(i as i64),
                kind: "answer",
            },
            at,
        )
        .unwrap();
    }
    tx.commit().unwrap();
    let mut memory = TeacherMemory::default();
    let mut changes = Changes::default();
    let epoch = utc(at).timestamp() as f64;
    let count = |db: &rusqlite::Connection, sql: &str| {
        db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
    };
    reader_data::ingest(
        db,
        &mut memory,
        &settings,
        group,
        &replay[boundary + 1..replay.len() - 1],
        false,
        at,
        epoch,
        &mut NoMaterial,
        &mut changes,
    )
    .unwrap();
    assert_eq!(count(db, "SELECT COUNT(*) FROM questions"), 1);
    assert_eq!(
        count(db, "SELECT COUNT(*) FROM messages WHERE role='student'"),
        1
    );
    assert_eq!(
        count(db, "SELECT COUNT(*) FROM messages WHERE role='self'"),
        2
    );
    assert_eq!(
        count(db, "SELECT COUNT(*) FROM messages WHERE role='human'"),
        0
    );
    assert_eq!(
        count(
            db,
            "SELECT COUNT(*) FROM questions WHERE id=1 AND ack_state='FAILED'"
        ),
        1
    );
    reader_data::ingest(
        db,
        &mut memory,
        &settings,
        group,
        &replay[replay.len() - 1..],
        false,
        at,
        epoch,
        &mut NoMaterial,
        &mut changes,
    )
    .unwrap();
    assert_eq!(count(db, "SELECT COUNT(*) FROM questions"), 2);
    assert_eq!(
        count(db, "SELECT COUNT(*) FROM messages WHERE role='student'"),
        2
    );
}

#[test]
fn fs_read_015_leading_one_requires_exact_ack_context() {
    use answer_autopilot::cursor::{fingerprint::text_key, read_anchor::history_anchor};
    let row = |side: &str, sender: &str, text: &str| {
        json!({"side":side,"kind":"text","sender":sender,"text":text,
            "fingerprint":text_key(text),"seen_at":"2026-01-01T00:06:58+09:00"})
    };
    let ask = row("left", "竹叶", "老师为何选B");
    let clock = row("center", "", "0:05");
    let ack = row("right", "", "竹叶收到");
    let tail = [ack, clock.clone(), ask.clone()];
    let locate = |name, request, label, reply| {
        let view = [
            row("left", name, request),
            row("center", "", label),
            row("right", "", reply),
        ];
        history_anchor(
            &view,
            Some(&tail),
            &tail,
            "2026-01-01T00:18:18+09:00",
            "收到",
            true,
        )
        .0
    };
    // Both ACK fingerprints are below the old minimum length for fuzzy text.
    assert_eq!(
        locate("一竹叶", "老师为何选B", "0:05", "＠一竹叶 收到"),
        Some(2)
    );
    assert_eq!(
        locate("一竹叶", "老师为何选B", "0:06", "＠一竹叶 收到"),
        None
    );
    assert_eq!(
        locate("一竹叶", "老师为何选C", "0:05", "＠一竹叶 收到"),
        None
    );
    assert_eq!(locate("一竹叶", "老师为何选B", "0:05", "竹一叶收到"), None);
    assert_eq!(locate("一竹叶", "老师为何选B", "0:05", "一竹叶知道"), None);
    assert_eq!(locate("青竹叶", "老师为何选B", "0:05", "一竹叶收到"), None);
    let mut cut = [
        row("left", "一竹叶", "老师为何选B"),
        clock.clone(),
        row("right", "", "＠一竹叶 收到"),
    ];
    cut[0]["sender_cut"] = json!(true);
    assert_eq!(
        history_anchor(
            &cut,
            Some(&tail),
            &tail,
            "2026-01-01T00:18:18+09:00",
            "收到",
            true
        )
        .0,
        None
    );
    let reverse_tail = [
        row("right", "", "＠一竹叶 收到"),
        clock.clone(),
        row("left", "一竹叶", "老师为何选B"),
    ];
    let short_view = [ask.clone(), clock.clone(), row("right", "", "竹叶收到")];
    assert_eq!(
        history_anchor(
            &short_view,
            Some(&reverse_tail),
            &reverse_tail,
            "2026-01-01T00:18:18+09:00",
            "收到",
            true
        )
        .0,
        Some(2)
    );
    // A non-ACK addressed message can use the same narrow evidence if the @
    // and the paired sender names corroborate the prefix; the body cannot differ.
    let addressed_tail = [row("right", "", "竹叶选B"), clock.clone(), ask.clone()];
    let addressed_view = [
        row("left", "一竹叶", "老师为何选B"),
        clock.clone(),
        row("right", "", "＠一竹叶 选B"),
    ];
    assert_eq!(
        history_anchor(
            &addressed_view,
            Some(&addressed_tail),
            &addressed_tail,
            "2026-01-01T00:18:18+09:00",
            "收到",
            true
        )
        .0,
        Some(2)
    );
    let mut different = addressed_view.clone();
    different[2] = row("right", "", "＠一竹叶 选C");
    assert_eq!(
        history_anchor(
            &different,
            Some(&addressed_tail),
            &addressed_tail,
            "2026-01-01T00:18:18+09:00",
            "收到",
            true
        )
        .0,
        None
    );
    // Without two contextual rows a sender-name variant cannot establish a
    // read boundary, even when the visible message fingerprint is exact.
    let single = [row(
        "left",
        "一叶",
        "老师能帮忙核对这篇文章的主题句和第二段内容吗",
    )];
    let single_old = [row(
        "left",
        "叶",
        "老师能帮忙核对这篇文章的主题句和第二段内容吗",
    )];
    assert_eq!(
        history_anchor(
            &single,
            None,
            &single_old,
            "2026-01-01T00:18:18+09:00",
            "收到",
            false
        )
        .0,
        None
    );
    // A second distinct preceding row provides the context missing above.
    let before = row("right", "", "请继续完成后面的练习");
    let two = [before.clone(), single[0].clone()];
    let two_old = [single_old[0].clone(), before];
    assert_eq!(
        history_anchor(
            &two,
            Some(&two_old),
            &two_old,
            "2026-01-01T00:18:18+09:00",
            "收到",
            true
        )
        .0,
        Some(1)
    );
    let mut foreign = two.clone();
    foreign[1]["sender"] = json!("一λ");
    let mut foreign_old = two_old.clone();
    foreign_old[0]["sender"] = json!("λ");
    assert_eq!(
        history_anchor(
            &foreign,
            Some(&foreign_old),
            &foreign_old,
            "2026-01-01T00:18:18+09:00",
            "收到",
            true
        )
        .0,
        None
    );
    // Do not generally strip the first numeral from the body of a right-side message.
    let not_ack = [row("right", "", "道题选B"), clock, ask];
    let view = [
        row("left", "竹叶", "老师为何选B"),
        row("center", "", "0:05"),
        row("right", "", "一道题选B"),
    ];
    assert_eq!(
        history_anchor(
            &view,
            Some(&not_ack),
            &not_ack,
            "2026-01-01T00:18:18+09:00",
            "收到",
            true
        )
        .0,
        None
    );
}

#[test]
fn fs_read_016_persisted_leading_one_evidence_retains_cut_flags() {
    use answer_autopilot::cursor::{
        fingerprint::text_key, locator, read_anchor::history_anchor, reader_data, state,
    };
    let at = "2026-01-01T12:01:00+09:00";
    let row = |side: &str, sender: &str, body: &str| {
        json!({"side":side,"kind":"text","sender":sender,"text":body,
            "fingerprint":text_key(body),"seen_at":at})
    };
    let request = row("left", "竹叶", "老师为何选B");
    let full_request = row("left", "一竹叶", "老师为何选B");
    let clock = row("center", "", "12:00");
    let ack = row("right", "", "竹叶收到");
    let full_ack = row("right", "", "＠一竹叶 收到");
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let db = store.connection_mut();
    let group = "合成裁切组";
    let saved = |db: &mut rusqlite::Connection, rows: &[serde_json::Value]| {
        reader_data::save_boundary(db, group, rows, at, "", false).unwrap();
        let raw: String = db
            .query_row(
                "SELECT value FROM kv WHERE key=?",
                [format!("read_boundary:{group}")],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&raw).unwrap()
    };
    let old = [request.clone(), clock.clone(), ack.clone()];
    let view = [full_request.clone(), clock.clone(), full_ack.clone()];
    let stored = saved(db, &old);
    let locate = |view: &[serde_json::Value], saved: &serde_json::Value| {
        locator::match_sequence(
            &state::observations(view, at, 0),
            &state::from_legacy(saved, &[]),
            "收到",
        )
    };
    assert_eq!(locate(&view, &stored).len(), 1);
    let legacy = |view: &[serde_json::Value], saved: &serde_json::Value| {
        history_anchor(
            view,
            saved["tail"].as_array().map(Vec::as_slice),
            &[],
            at,
            "收到",
            true,
        )
        .0
    };
    assert_eq!(legacy(&view, &stored), Some(2));

    // Both the compact saved screen tail and cursor_state must retain the
    // geometry evidence for a clipped nickname, including on deserialization.
    let mut cut_old = old.clone();
    cut_old[0]["sender_cut"] = json!(true);
    let cut_saved = saved(db, &cut_old);
    assert_eq!(cut_saved["tail"][2]["sender_cut"], true);
    assert_eq!(
        cut_saved["cursor_state"]["observations"][0]["sender_cut"],
        true
    );
    assert_eq!(legacy(&view, &cut_saved), None);
    assert!(locate(&view, &cut_saved).is_empty());
    let mut old_without_state = cut_saved.clone();
    old_without_state
        .as_object_mut()
        .unwrap()
        .remove("cursor_state");
    assert!(locate(&view, &old_without_state).is_empty());

    let mut clipped_ack = old.clone();
    clipped_ack[2]["cut"] = json!(true);
    assert_eq!(legacy(&view, &saved(db, &clipped_ack)), None);

    let mut clipped_view = view.clone();
    clipped_view[0]["sender_cut"] = json!(true);
    assert!(locate(&clipped_view, &stored).is_empty());
}

#[test]
fn fs_read_017_leading_one_sequence_cannot_bridge_clipped_posts_or_conflicting_minutes() {
    use answer_autopilot::cursor::{fingerprint::text_key, locator, state};
    let at = "2026-01-01T12:02:00+09:00";
    let row = |side: &str, sender: &str, body: &str| {
        json!({"side":side,"kind":"text","sender":sender,"text":body,
            "fingerprint":text_key(body),"seen_at":at})
    };
    let locate = |view: &[serde_json::Value], old: &[serde_json::Value]| {
        locator::match_sequence(
            &state::observations(view, at, 0),
            &state::captured(old, at, &[]),
            "收到",
        )
    };
    let clock = row("center", "", "12:00");
    let mut intervening = row("left", "另一同学", "老师这个空怎么填");
    intervening["cut"] = json!(true);
    let request = row("left", "竹叶", "老师为何选B");
    let current_request = row("left", "一竹叶", "老师为何选B");
    let ack = row("right", "", "竹叶收到");
    let current_ack = row("right", "", "＠一竹叶 收到");
    let old = [request, clock.clone(), ack];
    assert_eq!(
        locate(
            &[current_request.clone(), clock.clone(), current_ack.clone()],
            &old,
        )
        .len(),
        1
    );
    // The locator omits clipped bubbles from its ordinary matching list,
    // but the newer nickname evidence cannot cross such a post.
    assert!(
        locate(
            &[
                current_request,
                intervening.clone(),
                clock.clone(),
                current_ack
            ],
            &old,
        )
        .is_empty()
    );

    let before = row("right", "", "请继续");
    let short = row("left", "叶", "老师为何选B");
    let full = row("left", "一叶", "老师为何选B");
    let old = [before.clone(), clock.clone(), short.clone()];
    assert_eq!(
        locate(&[before.clone(), clock.clone(), full.clone()], &old).len(),
        1
    );
    assert!(
        locate(
            &[
                before.clone(),
                intervening.clone(),
                clock.clone(),
                full.clone()
            ],
            &old,
        )
        .is_empty()
    );
    assert!(locate(&[before, row("center", "", "12:01"), full.clone()], &old,).is_empty());
    // Also reject a variant used as the preceding evidence for an ordinary
    // short endpoint, rather than just as the endpoint itself.
    let ordinary_ack = row("right", "", "收到");
    let old = [short, clock.clone(), ordinary_ack.clone()];
    assert_eq!(
        locate(&[full.clone(), clock.clone(), ordinary_ack.clone()], &old).len(),
        1
    );
    assert!(locate(&[full, intervening, clock, ordinary_ack], &old).is_empty());
}

#[test]
fn fs_read_035_long_reply_read_with_lost_lines_still_marks_the_read_position() {
    use answer_autopilot::cursor::{fingerprint::text_key, read_anchor::history_anchor};
    use serde_json::Value;

    // Synthetic replies. The line losses mirror AA-062 (test groups, 12-07 00:28–01:07).
    let row = |side: &str, sender: &str, body: &str| {
        json!({"side":side,"kind":"text","sender":sender,"text":body,
            "fingerprint":text_key(body),"seen_at":"2026-01-01T00:26:00+09:00"})
    };
    let lines = [
        "先把两段的首句各读一遍，第一段要从主人公半夜醒来",
        "写起，第二段直接落到比赛当天的后台，中间别跳过准",
        "备的过程，结尾回到开头那只旧话筒和家里的笑声。",
    ];
    let reply = row("right", "", &lines.join("\n"));
    let label = row("center", "", "0:20");
    let ask = row("left", "合成学生", "老师这篇读后续写第二段怎么开头");
    let ack = row("right", "", "@合成学生收到");
    let first = row(
        "right",
        "",
        "@合成学生 同学，这篇先把故事骨架拆出来，再按段落排顺序，矛盾在爸爸愿不愿意再上台。",
    );
    let later = [
        row("center", "", "0:31"),
        row("left", "合成学生", "那第一段结尾要不要写爸爸的反应"),
    ];
    let mut view = vec![
        label.clone(),
        ask.clone(),
        ack.clone(),
        first.clone(),
        reply.clone(),
    ];
    view.extend(later.clone());
    let at = "2026-01-01T00:31:30+09:00";
    let stored = |newest: &Value| {
        vec![
            newest.clone(),
            first.clone(),
            ack.clone(),
            ask.clone(),
            label.clone(),
        ]
    };
    let find =
        |view: &[Value], tail: &[Value]| history_anchor(view, None, tail, at, "收到", false).0;

    // The stored copy of the newest reply lost lines; on screen it is whole.
    for lost in [
        format!("请精关\n{}", lines[2]), // top cut off, with OCR noise above
        format!("{}\ny", lines[0]),      // bottom cut off
        format!("{}\ni   ,\n{}", lines[0], lines[2]), // middle line dropped
    ] {
        assert_eq!(
            find(&view, &stored(&row("right", "", &lost))),
            Some(4),
            "{lost}"
        );
    }
    // The stored copy is whole and the screen copy has a garbled line.
    let mut garbled = view.clone();
    garbled[4] = row("right", "", &format!("{}\ne   e\n{}", lines[0], lines[2]));
    assert_eq!(find(&garbled, &stored(&reply)), Some(4));
    // Earlier replies were never stored: a long reply whose lines agree marks the position alone.
    let alone = vec![
        row("right", "", &format!("{}\n{}", lines[1], lines[2])),
        ack.clone(),
        ask.clone(),
        label.clone(),
    ];
    assert_eq!(find(&view, &alone), Some(4));

    // A different reply, too little in common, or a student's message: no match.
    let other = row(
        "right",
        "",
        "这一段换个角度讲人物心理，先写他犹豫时手上的小动作，\n再写台下女儿的眼神，最后一句交代他终于开口唱了。",
    );
    assert_eq!(find(&view, &stored(&other)), None);
    let half = format!("{}\n这里换成了另一段完全不同的讲解内容和例子", lines[0]);
    assert_eq!(find(&view, &stored(&row("right", "", &half))), None);
    assert_eq!(
        find(&view, &stored(&row("right", "", "请精关\n家里的笑声。"))),
        None
    );
    // One short line in common is not enough.
    let mut short = view.clone();
    short[4] = row(
        "right",
        "",
        &format!("{}\n{}\n细节挑一两处就够", lines[0], lines[1]),
    );
    let tail = stored(&row("right", "", "请精关\n细节挑一两处就够"));
    assert_eq!(find(&short, &tail), None);
    let mut student = view.clone();
    student[4] = row("left", "合成学生", &lines.join("\n"));
    let partial = row("left", "合成学生", &format!("请精关\n{}", lines[2]));
    assert_eq!(find(&student, &stored(&partial)), None);
    // A later reply that repeats a line of an older, partly stored one is not that reply.
    let ask2 = row("left", "合成学生", "那换个方法再讲一遍可以吗");
    let again = |more: &str| {
        vec![
            row("center", "", "0:40"),
            ask2.clone(),
            row("right", "", &format!("{more}\n{}", lines[2])),
        ]
    };
    let one_line = stored(&row("right", "", &format!("请精关\n{}", lines[2])));
    assert_eq!(
        find(
            &again("这次换个说法再讲一遍，先看人物动作的先后顺序"),
            &one_line
        ),
        None
    );
    let two_lines = stored(&row("right", "", &format!("{}\n{}", lines[0], lines[1])));
    let longer = format!(
        "{}\n{}\n这次另外补三处细节，先写他上台前怎样握紧话筒的手\n再写台下观众渐渐安静下来时孩子们的表情变化\n最后写他开口第一句时声音里的颤抖和家人的笑",
        lines[0], lines[1]
    );
    assert_eq!(find(&again(&longer), &two_lines), None);
    // Two stored copies agreeing with the one on screen cannot mark it alone.
    let twice = vec![
        row("right", "", &format!("请精关\n{}", lines[2])),
        row("right", "", &format!("{}\ny", lines[0])),
        ack.clone(),
        ask.clone(),
        label.clone(),
    ];
    assert_eq!(find(&view, &twice), None);
}

#[test]
fn fs_read_062_midnight_weekday_relabel_keeps_the_first_matching_boundary() {
    use answer_autopilot::cursor::{
        fingerprint::text_key,
        read_anchor::{Changes, history_anchor},
        reader_data::first_boundary,
    };
    use serde_json::Value;

    let then = "2026-11-07T23:58:34+09:00";
    let now = "2026-11-08T00:16:13+09:00";
    let row = |side: &str, text: &str| {
        json!({"side":side,"kind":"text","sender":if side=="left" {"学生甲"} else {""},
            "fingerprint":text_key(text),"text":text,"seen_at":then})
    };
    let clock = |label: &str| row("center", label);
    let a = row("right", "这里需要先判断从句是否缺少成分");
    let b = row("left", "老师我还有一个问题这里为什么不能用另一个词");
    let tail = [b.clone(), clock("星期日 0:04"), a.clone(), clock("23:33")];
    let view = [
        clock("昨天23:33"),
        a.clone(),
        clock("0:04"),
        b.clone(),
        a.clone(),
        b.clone(),
        row("left", "我还想问下一题"),
    ];
    let hit =
        |v: &[Value], t: &[Value], at: &str| history_anchor(v, Some(t), t, at, "收到", true).0;
    assert_eq!(
        minute("星期日 0:04", then).unwrap().0.to_string(),
        "2026-11-01"
    );
    assert_eq!(hit(&view, &tail, now), Some(3));
    assert_eq!(
        history_anchor(&view, None, &tail, now, "收到", false).0,
        Some(3)
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        first_boundary(
            &view,
            &tail,
            &Settings::load(dir.path()),
            now,
            &mut Changes::default()
        ),
        4
    );
    // Both labels can have changed. Messages after the first pair must survive.
    let mut double = tail.clone();
    double[3] = clock("星期天0:01");
    let mut after = view.clone();
    after[0] = clock("00:01");
    assert_eq!(hit(&after, &double, now), Some(3));
    let ack = row("right", "＠学生甲 收到");
    assert_eq!(
        hit(
            &[b.clone(), clock("0:01"), ack.clone()],
            &[ack, clock("星期日0:01"), b.clone()],
            now
        ),
        Some(2)
    );

    // Do not make a single bubble, a recent observation of last week's conversation,
    // or two identical short replies into a new timestamp match.
    let page = &view[..4];
    let mut reversed = page.to_vec();
    reversed[0] = clock("0:09");
    assert_eq!(hit(&reversed, &tail[..3], now), None);
    let mut clipped = tail.clone();
    clipped[1]["cut"] = true.into();
    assert_eq!(hit(page, &clipped, now), None);
    assert_eq!(hit(&page[2..], &tail[..2], now), None);
    assert_eq!(
        history_anchor(&page[2..], None, &tail[..2], now, "收到", false).0,
        None
    );
    assert_eq!(hit(page, &tail, "2026-11-15T00:09:12+09:00"), None);
    assert_eq!(hit(page, &tail, "2026-11-08T10:00:00+09:00"), None);
    let mut too_early = tail.clone();
    for r in &mut too_early {
        r["seen_at"] = "2026-11-07T23:40:00+09:00".into();
    }
    assert_eq!(hit(page, &too_early, now), None);
    for (i, replacement) in [
        (0, clock("前天23:33")),
        (2, clock("0:05")),
        (2, clock("星期日0:04")),
        (1, row("right", "这里需要先判断从句是否缺少成份")),
    ] {
        let mut wrong = page.to_vec();
        wrong[i] = replacement;
        assert_eq!(hit(&wrong, &tail, now), None);
    }
    for (i, key, value) in [
        (1, "cut", json!(true)),
        (2, "cut", json!(true)),
        (3, "sender_cut", json!(true)),
        (3, "sender", json!("学生乙")),
    ] {
        let mut wrong = page.to_vec();
        wrong[i][key] = value;
        assert_eq!(hit(&wrong, &tail, now), None);
    }
    let same = row("left", "谢谢");
    assert_eq!(
        history_anchor(
            &[
                row("right", "上一题"),
                same.clone(),
                clock("0:04"),
                same.clone()
            ],
            None,
            &[same.clone(), clock("星期日0:04"), same],
            now,
            "收到",
            false
        )
        .0,
        None
    );
}

#[test]
fn fs_read_063_future_answers_cannot_replace_earlier_acknowledgements() {
    use answer_autopilot::cursor::{fingerprint::text_key, read_anchor::with_sent_text};
    let row = |body: &str| {
        json!({"kind":"text","side":"right","text":"",
        "fingerprint":text_key(body),"seen_at":"2026-11-08T00:09:12+09:00"})
    };
    let ack = row("＠合成练习学生 收到");
    let part = row("＠合成练习学生 先找出");
    let paragraph = "＠合成练习学生 先找出主句的谓语，然后确定从句的范围。";
    let future = json!({"kind":"answer","at":"2026-11-08T00:27:51+09:00","text":paragraph});
    let earlier = json!({"kind":"answer","at":"2026-11-07T15:08:59Z","text":paragraph});
    let saved = [ack.clone(), part.clone()];
    assert_eq!(with_sent_text(&saved, std::slice::from_ref(&future)), saved);
    let future_short =
        json!({"kind":"answer","at":"2026-11-08T00:30:00+09:00","text":"＠合成练习学生 先找出"});
    let restored = with_sent_text(&saved, &[earlier, future, future_short]);
    assert_eq!(restored[0], ack);
    assert_eq!(restored[1]["text"], paragraph);
}

#[test]
fn fs_read_038_reply_stored_from_a_cut_bubble_is_matched_by_the_text_we_sent() {
    use answer_autopilot::cursor::{
        fingerprint::text_key,
        read_anchor::{history_anchor, with_sent_text},
    };
    use serde_json::Value;

    // Synthetic paragraphs; the stored last line mirrors AA-063 (12-07 07:26).
    let row = |side: &str, body: &str| {
        json!({"side":side,"kind":"text","sender":if side == "left" {"合成学生"} else {""},
            "text":body,"fingerprint":text_key(body),"seen_at":"2026-01-01T07:23:00+09:00"})
    };
    let first =
        "这篇先把没有提示词的空走完，第5空在动词后面，从句主谓宾齐全，缺的是方式，所以填how。";
    let second = "第7空在in harmony后面，先查介词搭配，harmony与with构成in harmony with，空位是介词，填with。";
    let sent = |texts: &[&str]| {
        texts
            .iter()
            .enumerate()
            .map(|(i, text)| json!({"id": i, "kind": "answer", "text": text}))
            .collect::<Vec<Value>>()
    };
    let ask = row("left", "老师坎儿井这篇语法填空怎么做");
    let view = vec![
        ask.clone(),
        row("right", first),
        row("right", second),
        row("left", "谢谢老师"),
    ];
    let at = "2026-01-01T07:30:00+09:00";
    let find = |tail: &[Value]| history_anchor(&view, None, tail, at, "收到", false).0;
    // The newest stored copy is only the last line of the second paragraph.
    let tail = vec![
        row("right", "介词，填with。"),
        row("right", first),
        ask.clone(),
    ];
    assert_eq!(find(&tail), None);
    assert_eq!(
        find(&with_sent_text(&tail, &sent(&[first, second]))),
        Some(2)
    );
    // A line cut through at the top of the screen leaves a few stray characters before it.
    let noisy = vec![
        row("right", "请精关\n介词，填with。"),
        row("right", first),
        ask.clone(),
    ];
    assert_eq!(
        find(&with_sent_text(&noisy, &sent(&[first, second]))),
        Some(2)
    );
    let too_noisy = vec![
        row("right", "甲乙丙丁戊\n介词，填with。"),
        row("right", first),
        ask.clone(),
    ];
    assert_eq!(
        find(&with_sent_text(&too_noisy, &sent(&[first, second]))),
        None
    );
    // Two sent paragraphs end with it: left as stored.
    let other = "第9空同样考固定搭配，in line with表示与什么一致，空位是介词，填with。";
    assert_eq!(
        find(&with_sent_text(&tail, &sent(&[first, second, other]))),
        None
    );
    // Too short a part, a student's message or a whole stored paragraph stay as stored.
    let unchanged =
        |r: Value| with_sent_text(std::slice::from_ref(&r), &sent(&[first, second]))[0] == r;
    assert!(unchanged(row("right", "填with。")));
    assert!(unchanged(row("left", "介词，填with。")));
    assert!(unchanged(row("right", second.trim_end_matches('。'))));
    // Only the start or the end of a paragraph is what a cut leaves; text from its middle,
    // such as a teacher quoting it, stays as stored.
    assert!(unchanged(row("right", "harmony与with构成in harmony with")));
    // A whole short message of ours stays as stored even if another paragraph ends with it.
    let closing = "有不懂的地方再问我。";
    let longer = "这题就先讲到这里，后面几空照这个思路自己试一遍，有不懂的地方再问我。";
    let whole = row("right", closing);
    let mine = sent(&[first, second, closing, longer]);
    assert!(with_sent_text(std::slice::from_ref(&whole), &mine)[0] == whole);
    // Acknowledgements are not answer paragraphs.
    let acks = vec![json!({"id": 9, "kind": "ack", "text": second})];
    assert!(with_sent_text(&tail, &acks)[0] == tail[0]);
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_read_036_paging_up_stops_once_the_screen_is_older_than_the_stored_messages() {
    use answer_autopilot::cursor::{
        chat::ChatMessage,
        fingerprint::text_key,
        reader::sequence::{passed_read_position, wrap},
    };
    use serde_json::Value;

    let message = |side: &'static str, text: &str| ChatMessage {
        side,
        sender: String::new(),
        kind: "text",
        text: text.into(),
        bounds: [0, 0, 0, 0],
        thumb: None,
        fingerprint: text_key(text),
        cut: false,
        sender_cut: false,
        extra: Value::Null,
    };
    let row = |side: &str, text: &str| {
        json!({"side":side,"kind":"text","sender":"","text":text,"fingerprint":text_key(text),
            "seen_at":"2026-01-01T00:43:00+09:00"})
    };
    // Stored newest first: the reply sits below the 0:42 label.
    let tail = [
        row("right", "这一段先看第一段的伏笔"),
        row("center", "0:42"),
        row("center", "0:20"),
    ];
    let at = "2026-01-01T00:50:00+09:00";
    let passed = |labels: &[&str], tail: &[Value]| {
        let page = labels
            .iter()
            .map(|l| message("center", l))
            .chain([message("right", "别的讲解")]);
        passed_read_position(&wrap(page.collect(), 0), tail, at)
    };
    // The stored label is on screen with an earlier one above it: stop.
    assert!(passed(&["0:13", "0:42"], &tail));
    assert!(passed(&["昨天 23:50", "0:42"], &tail));
    // Only one of the two, or in the wrong order: keep paging.
    assert!(!passed(&["0:42"], &tail));
    assert!(!passed(&["0:42", "0:13"], &tail));
    assert!(!passed(&["0:58"], &tail));
    assert!(!passed(
        &["来自微信的合成学生撤回了一条消息", "0:42"],
        &tail
    ));
    // A label read with its first digit lost (10:13 as 0:13) cannot stop the search alone.
    assert!(!passed(&["0:13"], &tail));
    // A label stored just before midnight that the screen had not yet redrawn as “昨天”.
    let stale = [
        row("right", "这一段先看第一段的伏笔"),
        row("center", "23:58"),
    ];
    assert!(!passed(&["0:13", "0:42"], &stale));
    // No stored label to compare with: keep paging as before.
    assert!(!passed(&["0:13", "0:42"], &tail[..1]));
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

#[cfg(all(windows, feature = "native-ocr"))]
mod paging {
    use super::*;
    use answer_autopilot::cursor::{
        cases::CaseRecorder,
        chat::ChatMessage,
        delivery::Result,
        fingerprint::text_key,
        navigation::BottomEvidence,
        read_anchor::Changes,
        reader::{
            history::{History, Older, Request, view},
            sequence::{Bubble, wrap},
        },
    };
    use serde_json::Value;

    pub const STORED: &str = "这一段先看第一段的伏笔怎么埋下去";
    pub fn message(side: &'static str, sender: &str, text: &str) -> ChatMessage {
        ChatMessage {
            side,
            sender: sender.into(),
            kind: "text",
            text: text.into(),
            bounds: [0, 0, 0, 0],
            thumb: None,
            fingerprint: text_key(text),
            cut: false,
            sender_cut: false,
            extra: Value::Null,
        }
    }
    struct Pages {
        older: Vec<Vec<Bubble>>,
        shift: Option<i32>,
        asked: usize,
        archive: CaseRecorder,
        reactions: Option<[answer_autopilot::cursor::controls::Rect; 2]>,
    }
    impl History for Pages {
        fn reactions(&self) -> Option<[answer_autopilot::cursor::controls::Rect; 2]> {
            self.reactions
        }
        fn next(&mut self) -> Result<Option<Older>> {
            self.asked += 1;
            self.archive.remember_page(None).unwrap();
            Ok(self.older.pop().map(|rows| Older {
                rows,
                shift: self.shift,
                at: "2026-01-01T00:50:00+09:00".into(),
            }))
        }
        fn restore(&mut self) -> Result<()> {
            Ok(())
        }
        fn clip(&mut self) -> Result<Option<image::RgbImage>> {
            Ok(None)
        }
        fn cases(&mut self) -> Option<&mut CaseRecorder> {
            Some(&mut self.archive)
        }
    }
    /// Reads a synthetic group whose newest stored reply, after the 0:42 label, is `STORED`.
    /// Returns the outcome ("ok:<new rows>" or the error) and how many older screens were paged in.
    pub fn read(latest: Vec<ChatMessage>, confirmed: bool, retries: u64) -> (String, usize) {
        read_with(
            &[("center", "0:42"), ("right", STORED)],
            &[],
            latest,
            (confirmed, retries, 0),
        )
    }
    /// As `read`, with the stored rows (oldest first) and the answer paragraphs we sent.
    pub fn read_with(
        stored: &[(&str, &str)],
        sent: &[&str],
        latest: Vec<ChatMessage>,
        (confirmed, retries, errors): (bool, u64, u64),
    ) -> (String, usize) {
        read_seen(
            stored,
            sent,
            latest,
            (confirmed, retries, errors),
            "2026-01-01T00:43:00+09:00",
        )
    }
    /// As `read_with`, with the time the stored rows were seen. `reads` is how many reads in
    /// a row have already found the screen unconfirmed, each made when its retry came due.
    pub fn read_seen(
        stored: &[(&str, &str)],
        sent: &[&str],
        latest: Vec<ChatMessage>,
        (confirmed, reads, errors): (bool, u64, u64),
        seen: &str,
    ) -> (String, usize) {
        read_seeded(stored, sent, latest, confirmed, seen, &|db| {
            if reads > 0 {
                // Retries wait 10, 20, 40, 80, 160 and 300 seconds; the search is the fourth read.
                let step = (reads as usize).min(6);
                let now = utc("2026-01-01T00:50:00+09:00").timestamp();
                unconfirmed(
                    db,
                    now - [0, 10, 30, 70, 150, 310, 610][step],
                    now - [0, 10, 20, 40, 80, 160, 300][step],
                    reads,
                    reads > 3,
                );
            }
            db.execute(
                "UPDATE groups SET error_count=? WHERE name=?",
                rusqlite::params![errors, GROUP],
            )
            .unwrap();
            if errors > 0 {
                prior_searches(db, errors);
            }
        })
    }
    /// Leaves the count of unconfirmed reads as a round of them would: when the first and the
    /// last were (epoch seconds), how many, and whether the search has been made.
    pub fn unconfirmed(
        db: &rusqlite::Connection,
        since: i64,
        last: i64,
        reads: u64,
        searched: bool,
    ) {
        db.execute(
            "INSERT INTO kv(key,value) VALUES(?,?)",
            rusqlite::params![
                format!("unconfirmed_reads:{GROUP}"),
                json!({"since": since, "last": last, "reads": reads, "searched": searched})
                    .to_string()
            ],
        )
        .unwrap();
    }
    /// One read of the fixture group at 0:50 after `seed` has prepared its database.
    pub fn read_seeded(
        stored: &[(&str, &str)],
        sent: &[&str],
        latest: Vec<ChatMessage>,
        confirmed: bool,
        seen: &str,
        seed: &dyn Fn(&rusqlite::Connection),
    ) -> (String, usize) {
        read_expecting(stored, sent, latest, confirmed, seen, 0, seed)
    }
    /// As `read_seeded`, with the unread count the sidebar badge showed.
    pub fn read_expecting(
        stored: &[(&str, &str)],
        sent: &[&str],
        latest: Vec<ChatMessage>,
        confirmed: bool,
        seen: &str,
        expected: usize,
        seed: &dyn Fn(&rusqlite::Connection),
    ) -> (String, usize) {
        let (outcome, asked, _) =
            read_counted(stored, sent, latest, confirmed, seen, expected, seed);
        (outcome, asked)
    }
    /// As `read_expecting`, also returning how many unconfirmed reads the count holds afterwards.
    pub fn read_counted(
        stored: &[(&str, &str)],
        sent: &[&str],
        latest: Vec<ChatMessage>,
        confirmed: bool,
        seen: &str,
        expected: usize,
        seed: &dyn Fn(&rusqlite::Connection),
    ) -> (String, usize, u64) {
        let (dir, mut store) = fixture(stored, sent, seen);
        seed(store.connection());
        let (outcome, asked) = attempt_at(&dir, &mut store, latest, confirmed, 0, expected)
            .map_err(|(e, asked)| (e.to_string(), asked))
            .unwrap_or_else(|e| e);
        let db = store.connection();
        let alerts: i64 = db
            .query_row("SELECT COUNT(*) FROM events WHERE level='ERROR'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let alert = if alerts > 0 { " +alert" } else { "" };
        let count: String = db
            .query_row(
                "SELECT COALESCE((SELECT value FROM kv WHERE key=?),'{}')",
                [format!("unconfirmed_reads:{GROUP}")],
                |r| r.get(0),
            )
            .unwrap();
        let reads = serde_json::from_str::<Value>(&count).unwrap()["reads"]
            .as_u64()
            .unwrap_or(0);
        (format!("{outcome}{alert}"), asked, reads)
    }
    pub const GROUP: &str = "fixture-group";
    fn prior_searches(db: &rusqlite::Connection, n: u64) {
        use answer_autopilot::cursor::{delivery::Error, reader::record_read};
        for i in 0..n {
            let miss = Error::Navigation("正在重新定位已读消息（合成回查）".into());
            record_read(db, GROUP, Some(&miss), 1000. + i as f64 * 10., "fixture").unwrap();
        }
    }
    /// A group read before, with the stored rows (oldest first) and the paragraphs we sent.
    fn fixture(stored: &[(&str, &str)], sent: &[&str], seen: &str) -> (tempfile::TempDir, Store) {
        use answer_autopilot::cursor::ledger::{Receipt, append_at};
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
        // Keep the historical FS-READ-039/041 600-second boundary explicit.
        std::fs::write(dir.path().join("config.json"), r#"{"settle_seconds":180}"#).unwrap();
        let tx = store.connection_mut().transaction().unwrap();
        for (i, text) in sent.iter().enumerate() {
            let receipt = Receipt {
                group: GROUP,
                text,
                question_id: Some(1),
                index: Some(i as i64),
                kind: "answer",
            };
            append_at(&tx, &receipt, "2026-01-01T00:42:00+09:00").unwrap();
        }
        tx.commit().unwrap();
        let db = store.connection();
        db.execute(
            "INSERT INTO groups(name,enabled,initialized) VALUES(?,1,1)",
            [GROUP],
        )
        .unwrap();
        for &(side, text) in stored {
            db.execute(
                "INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,role,seen_at) VALUES(?,?,'','text',?,?,'teacher',?)",
                rusqlite::params![GROUP, side, text_key(text), text, seen],
            )
            .unwrap();
        }
        (dir, store)
    }
    /// One read of the fixture group `later` seconds after 0:50, with the counts the database
    /// holds and `expected` unread messages. Ok and Err both carry the screens paged; Err is a
    /// failed read, with the error kept for `record_read` by `ladder`.
    fn attempt_at(
        dir: &tempfile::TempDir,
        store: &mut Store,
        latest: Vec<ChatMessage>,
        confirmed: bool,
        later: i64,
        expected: usize,
    ) -> std::result::Result<(String, usize), (answer_autopilot::cursor::delivery::Error, usize)>
    {
        attempt_with_history(dir, store, latest, confirmed, later, expected, 20)
    }

    fn attempt_with_history(
        dir: &tempfile::TempDir,
        store: &mut Store,
        latest: Vec<ChatMessage>,
        confirmed: bool,
        later: i64,
        expected: usize,
        available: usize,
    ) -> std::result::Result<(String, usize), (answer_autopilot::cursor::delivery::Error, usize)>
    {
        let latest = wrap(latest, 0);
        let older = (1..=available)
            .map(|i| {
                wrap(
                    vec![message("left", "合成学生", &format!("更早的第{i}条消息"))],
                    i,
                )
            })
            .collect();
        let mut archive = CaseRecorder::open(dir.path()).unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(2, 2, image::Rgb([later as u8, 1, 2]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        archive.remember_page(Some(png.get_ref())).unwrap();
        let mut pages = Pages {
            older,
            shift: None,
            asked: 0,
            archive,
            reactions: None,
        };
        let st = Settings::load(dir.path());
        let saved = json!({});
        let state = answer_autopilot::store::rows(
            store.connection(),
            "SELECT initialized,error_count,last_error FROM groups WHERE name=?",
            [GROUP],
        )
        .unwrap()
        .remove(0);
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:50:00+09:00").unwrap()
            + chrono::TimeDelta::seconds(later);
        let at = now.to_rfc3339();
        let request = Request {
            st: &st,
            group: GROUP,
            latest: &latest,
            at: &at,
            epoch: now.timestamp() as f64,
            expected,
            signature: "",
            bottom: BottomEvidence {
                confirmed,
                stable: confirmed,
                jump: false,
                gap: None,
                rounds: 1,
            },
            saved: &saved,
            previous: 0,
            group_state: &state,
        };
        match view(
            store.connection_mut(),
            &request,
            &mut pages,
            &mut Changes::default(),
        ) {
            Ok((rows, _)) => Ok((format!("ok:{}", rows.len()), pages.asked)),
            Err(e) => Err((e, pages.asked)),
        }
    }
    #[test]
    fn fs_read_121_old_boundary_uses_the_unambiguous_durable_quote_after_restart() {
        use answer_autopilot::cursor::reader_data;
        let at = "2026-01-01T00:50:00+09:00";
        let (dir, mut store) = fixture(&[("left", "老师好")], &[], at);
        let mut old = message("left", "学生甲", "这两句话的语法要怎么判断");
        old.fingerprint
            .push_str("|这里是非常长的一段相同的引用开头");
        old.extra =
            json!({"quote":{"sender":"助教","text":"这里是非常长的一段相同的引用开头，第11空"}});
        let mut new = old.clone();
        new.extra["quote"]["text"] = "这里是非常长的一段相同的引用开头，第12空".into();
        let intro = message("left", "学生甲", "老师好");
        let db = store.connection_mut();
        db.execute("UPDATE messages SET sender='学生甲'", [])
            .unwrap();
        db.execute("INSERT INTO messages(group_name,side,sender,kind,text,fingerprint,quote,role,seen_at) VALUES(?,'left','学生甲','text',?,?,?,'student',?)",
            rusqlite::params![GROUP,old.text,old.fingerprint,old.extra["quote"].to_string(),at]).unwrap();
        reader_data::save_boundary(db, GROUP, &[intro.record(), old.record()], at, "old", false)
            .unwrap();
        let mut saved = store
            .get(&format!("read_boundary:{GROUP}"))
            .unwrap()
            .unwrap();
        for part in saved["tail"].as_array_mut().unwrap() {
            part.as_object_mut().unwrap().shift_remove("quote_key");
        }
        for part in saved["cursor_state"]["observations"]
            .as_array_mut()
            .unwrap()
        {
            part.as_object_mut().unwrap().shift_remove("quote_key");
        }
        let state = json!({"initialized":1,"error_count":0});
        let mut st = Settings::load(dir.path());
        let mut archive = CaseRecorder::open(dir.path()).unwrap();
        archive.remember_page(None).unwrap();
        let mut pages = Pages {
            older: vec![],
            shift: None,
            asked: 0,
            archive,
            reactions: None,
        };
        for mode in ["shadow", "active"] {
            st.values["read_cursor_mode"] = mode.into();
            for (end, matched) in [(new.clone(), false), (old.clone(), true)] {
                let latest = wrap(vec![intro.clone(), end], 0);
                let req = Request {
                    st: &st,
                    group: GROUP,
                    latest: &latest,
                    at,
                    epoch: utc(at).timestamp() as f64,
                    expected: usize::from(!matched),
                    signature: "changed",
                    previous: 0,
                    saved: &saved,
                    group_state: &state,
                    bottom: BottomEvidence {
                        confirmed: true,
                        stable: true,
                        jump: false,
                        gap: None,
                        rounds: 1,
                    },
                };
                let result = view(
                    store.connection_mut(),
                    &req,
                    &mut pages,
                    &mut Changes::default(),
                );
                if matched {
                    let (rows, first) = result.unwrap();
                    assert!(rows.is_empty() && !first);
                } else if let Ok((rows, first)) = result {
                    assert!(
                        first && rows.iter().any(|m| m.extra["quote"] == new.extra["quote"]),
                        "{mode} advanced past new material"
                    );
                }
            }
        }
    }

    #[test]
    fn fs_read_117_reply_quote_survives_saved_and_durable_anchor_reconstruction() {
        use answer_autopilot::cursor::{
            fingerprint::text_key, locator, read_anchor, reader_data, state,
        };
        let (dir, mut store) = fixture(&[], &[], "2025-12-31T12:00:00+09:00");
        let at = "2026-01-01T00:50:00+09:00";
        let make = |name: &str, n: u32| {
            let mut m = message("left", "学生甲", "老师这里怎么判断呢");
            let excerpt = format!("把前面的这句话连起来读就知道空格处的词性了，第{n}空");
            m.extra = json!({"quote":{"text":excerpt,"sender":name}});
            m.fingerprint = format!(
                "{}|{}",
                text_key(&m.text),
                text_key(&excerpt).chars().take(20).collect::<String>()
            );
            m
        };
        let source = make("老师甲", 11);
        let msg = source.record();
        let db = store.connection_mut();
        db.execute("INSERT INTO messages(group_name,side,sender,kind,text,fingerprint,quote,role,seen_at) VALUES(?,'left',?,'text',?,?,?,'student',?)",
                rusqlite::params![GROUP,source.sender,source.text,source.fingerprint,source.extra["quote"].to_string(),at]).unwrap();
        reader_data::save_boundary(db, GROUP, std::slice::from_ref(&msg), at, "old", false)
            .unwrap();
        let key = format!("read_boundary:{GROUP}");
        let saved = store.get(&key).unwrap().unwrap();
        let state = state::from_legacy(&saved, &[]);
        let screen = saved["tail"].as_array().unwrap();
        let history = answer_autopilot::store::rows(
            store.connection(),
            "SELECT side,kind,sender,text,fingerprint,quote,seen_at FROM messages",
            [],
        )
        .unwrap();
        for (name, n, same) in [
            ("老师甲", 12, false),
            ("老师乙", 11, false),
            ("老师甲", 11, true),
        ] {
            let v = vec![make(name, n).record()];
            assert_eq!(v[0]["fingerprint"], msg["fingerprint"]);
            for tail in [screen.as_slice(), history.as_slice()] {
                let found = read_anchor::history_anchor(&v, None, tail, at, "收到", false).0;
                assert_eq!(found.is_some(), same, "unexpected anchor for {name} {n}");
                // First-read reconciliation needs context even for a long
                // single bubble. Supply the same minute in both observations.
                let mut clock = message("center", "", "0:46").record();
                clock["seen_at"] = at.into();
                let mut timed_tail = tail.to_vec();
                timed_tail.push(clock.clone());
                let skip = reader_data::first_boundary(
                    &[clock, v[0].clone()],
                    &timed_tail,
                    &Settings::load(dir.path()),
                    at,
                    &mut Changes::default(),
                );
                assert_eq!(skip, if same { 2 } else { 0 });
            }
            let now = state::observations(&v, at, 0);
            assert_eq!(
                !locator::match_sequence(&now, &state, "收到").is_empty(),
                same
            );
            if !same {
                let (err, _) =
                    attempt_at(&dir, &mut store, vec![make(name, n)], true, 10, 1).unwrap_err();
                assert!(err.to_string().contains("重新定位"));
            }
        }
    }

    #[test]
    fn fs_read_113_one_disputed_slot_cannot_push_out_an_earlier_unread() {
        check_disputed_slot("昨天 12:10", 3, true);
    }

    #[test]
    fn fs_read_118_conflict_is_checked_in_the_whole_retained_batch() {
        check_disputed_slot("0:46", 1, true);
        check_disputed_slot("昨天 12:10", 1, false);
    }

    fn check_disputed_slot(clock: &str, expected: usize, retry: bool) {
        use answer_autopilot::cursor::reader::record_read;
        let (dir, mut store) = fixture(&[("right", STORED)], &[], "2025-12-31T12:00:00+09:00");
        let st = Settings::load(dir.path());
        let at = "2026-01-01T00:50:00+09:00";
        let key = format!("unread:{GROUP}");
        store
            .put(&key, &json!({"count":expected,"opened":true}))
            .unwrap();
        let db = store.connection_mut();
        let mut archive = CaseRecorder::open(dir.path()).unwrap();
        archive.remember_page(None).unwrap();
        let mut pages = Pages {
            older: vec![],
            shift: Some(160),
            asked: 0,
            archive,
            reactions: None,
        };
        let mut earlier = vec![
            message("center", "", clock),
            message("left", "乙", "请讲前一个语法空"),
            message("left", "甲", "请看第一篇最后一题的详细解释"),
            message("left", "甲", "这道题怎么排除最后两个选项"),
        ];
        for (i, item) in earlier.iter_mut().enumerate() {
            let y = 30 + 80 * i as i32;
            item.bounds = [10, y, 340, y + 54];
        }
        for attempt in 0..2 {
            let mut end = earlier[2..].to_vec();
            if attempt == 0 {
                end[0].text = "请讲第39题".into();
                end[0].fingerprint = text_key(&end[0].text);
            }
            for item in &mut end {
                item.bounds[1] -= 160;
                item.bounds[3] -= 160;
            }
            pages.older.push(wrap(earlier.clone(), 1));
            let latest = wrap(end, 0);
            let group_state = answer_autopilot::store::rows(
                db,
                "SELECT initialized,error_count,last_error FROM groups WHERE name=?",
                [GROUP],
            )
            .unwrap()
            .remove(0);
            let req = Request {
                st: &st,
                group: GROUP,
                latest: &latest,
                at,
                epoch: utc(at).timestamp() as f64,
                expected,
                signature: "changed",
                previous: 0,
                saved: &Value::Null,
                group_state: &group_state,
                bottom: BottomEvidence {
                    confirmed: true,
                    stable: true,
                    jump: false,
                    gap: None,
                    rounds: 1,
                },
            };
            let got = view(db, &req, &mut pages, &mut Changes::default());
            if attempt == 0 && retry {
                let Err(err) = got else {
                    panic!(
                        "the first student was lost: {:?}",
                        got.unwrap().0.iter().map(|b| b.name()).collect::<Vec<_>>()
                    )
                };
                assert!(err.to_string().contains("两屏之间未能连上"));
                record_read(db, GROUP, Some(&err), req.epoch, at).unwrap();
                assert_eq!(
                    answer_autopilot::store::rows(db, "SELECT key FROM kv WHERE key=?", [&key])
                        .unwrap()
                        .len(),
                    1
                );
            } else {
                let (messages, first) = got.unwrap();
                assert!(first);
                if !retry {
                    assert_eq!(messages.len(), 1);
                    assert_eq!(messages[0].text, earlier[3].text);
                    return;
                }
                assert_eq!(
                    messages
                        .iter()
                        .filter(|m| m.side == "left")
                        .map(|m| m.name())
                        .collect::<Vec<_>>(),
                    ["乙", "甲", "甲"]
                );
            }
        }
    }

    #[test]
    fn fs_read_114_new_clock_does_not_confirm_the_end_of_a_mixed_unread_batch() {
        let (dir, mut store) = fixture(
            &[("center", "12:00"), ("right", STORED)],
            &[],
            "2025-12-31T12:00:00+09:00",
        );
        std::fs::write(
                    dir.path().join("config.json"),
                    r#"{"read_cursor_mode":"shadow","staff_names":["合成助教"],"duty_hours":"","test_mode":false}"#,
                ).unwrap();
        let latest = || {
            vec![
                message("center", "", "0:46"),
                message("left", "学生乙", "请讲一下第一处错误"),
                message("left", "学生甲", "请讲一下第二处错误"),
                message(
                    "left",
                    "合成助教",
                    "＠学生甲 这里要看完整的主句，先找谓语。",
                ),
            ]
        };
        let result = attempt_at(&dir, &mut store, latest(), false, 0, 3);
        let (err, asked) = result.unwrap_err();
        assert!(err.to_string().contains("最新位置未确认"));
        assert_eq!(asked, 0);
        assert!(
            store
                .get(&format!("read_boundary:{GROUP}"))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            attempt_at(&dir, &mut store, latest(), true, 10, 3)
                .unwrap()
                .1,
            0
        );
        // No teacher boundary can hide the only student's message.
        assert!(attempt_at(&dir, &mut store, latest()[..2].to_vec(), false, 20, 1).is_ok());
    }

    #[test]
    fn fs_read_075_stale_unread_does_not_assign_a_teacher_reply_to_every_student() {
        check_stale_replies(&[
            "reply",
            "quote",
            "reverse-quote",
            "partial-quote",
            "ack",
            "again",
            "photo",
            "no-count",
            "closed",
            "outside",
            "self",
            "only-answered",
            "other",
            "other-quote",
            "configured",
            "fallback",
            "continued",
            "outside-ack",
            "last-ack",
            "compact",
            "compact-ack",
            "compact-long",
            "notice",
            "timeline",
            "mid",
        ]);
    }

    #[test]
    fn fs_read_115_follow_the_ack_across_only_a_time_label() {
        check_stale_replies(&["clock-reply", "clock-event", "clock-notice", "clock-other"]);
    }

    #[test]
    fn fs_read_119_mixed_batch_timeout_warns_once_and_recovers_only_the_waiting_student() {
        check_stale_replies(&["stalled"]);
    }

    #[test]
    fn fs_read_123_mixed_batch_survives_an_older_frame_after_the_timeout() {
        check_stale_replies(&["stalled-shifted"]);
    }

    #[test]
    fn fs_read_124_open_chat_appends_without_a_badge_do_not_displace_the_first_student() {
        check_stale_replies(&["stalled-append", "stalled-append-page"]);
    }

    #[test]
    fn fs_read_127_mixed_batch_recovers_after_one_ocr_change_or_a_named_recall() {
        check_stale_replies(&["stalled-append-ocr", "stalled-append-recall"]);
    }

    #[test]
    fn fs_read_129_identical_batch_before_or_after_the_unread_boundary() {
        check_stale_replies(&["stalled-append-repeat", "stalled-append-history"]);
    }

    #[test]
    fn fs_read_130_repeated_short_rows_do_not_hide_the_real_head_on_the_previous_page() {
        check_stale_replies(&["stalled-append-run"]);
    }

    #[test]
    fn fs_read_131_recalled_question_followed_by_a_named_ack_allows_new_work() {
        check_stale_replies(&["stalled-append-ack-recall"]);
    }

    #[test]
    fn fs_read_125_repeated_historical_pair_does_not_override_the_pending_batch() {
        check_stale_replies(&["stalled-anchor"]);
    }

    #[test]
    fn fs_read_126_new_batch_does_not_inherit_the_previous_mixed_timeout() {
        for (last, expected) in [(2, 1), (1, 3)] {
            let (dir, mut store) = fixture(
                &[("center", "12:00"), ("right", STORED)],
                &[],
                "2025-12-31T12:00:00+09:00",
            );
            let now = utc("2026-01-01T00:50:00+09:00").timestamp();
            let key = format!("unconfirmed_reads:{GROUP}");
            store
                .put(
                    &key,
                    &json!({
                        "since":now-800,"last":now-90,"searched":true,"reads":9,
                        "mixed":{"last_id":last,"expected":3,"warned":true}
                    }),
                )
                .unwrap();
            let view = vec![
                message("center", "", "昨天 10:00"),
                message("left", "旧学生", "第一个旧问题"),
                message("left", "旧学生", "第二个旧问题"),
                message("left", "旧学生", "第三个旧问题"),
            ];
            let (err, asked) = attempt_at(&dir, &mut store, view, false, 0, expected).unwrap_err();
            assert!(err.to_string().contains("最新位置未确认"));
            assert_eq!(asked, 0);
            let waiting = store.get(&key).unwrap().unwrap();
            assert_eq!(waiting["reads"], 1);
            assert!(waiting.get("mixed").is_none());
        }
    }

    fn check_stale_replies(cases: &[&str]) {
        use answer_autopilot::cursor::{reader_data, reader_roles::TeacherMemory};
        struct Captures(Vec<usize>);
        impl reader_data::Material for Captures {
            fn photo(
                &mut self,
                _: &rusqlite::Connection,
                index: usize,
            ) -> Result<(String, Option<String>)> {
                self.0.push(index);
                Ok((
                    "synthetic printed sentence".into(),
                    Some("offline.jpg".into()),
                ))
            }
            fn save_thumb(&mut self, index: usize, _: i64) {
                assert_eq!(self.0.last(), Some(&index));
            }
            fn teacher_ack(&mut self, _: &str) -> Option<bool> {
                panic!("no model")
            }
        }
        for &case in cases {
            let (dir, mut store) = fixture(&[("right", STORED)], &[], "2025-12-31T12:00:00+09:00");
            let db = store.connection_mut();
            let repeated = ["这个例句的主语在哪里呢", "为什么这里要用现在分词呢"];
            if case == "stalled-anchor" {
                for words in repeated {
                    db.execute(
                        "INSERT INTO messages(group_name,side,sender,kind,text,fingerprint,role,seen_at)
                         VALUES(?, 'left', '学生丙', 'text', ?, ?, 'student', '2025-12-31T12:00:00+09:00')",
                        rusqlite::params![GROUP, words, text_key(words)],
                    ).unwrap();
                }
            }
            let mut st = Settings::load(dir.path());
            st.values["staff_names"] = json!(["合成助教"]);
            st.values["test_mode"] = json!(false);
            st.values["local_intent_enabled"] = json!(false);
            st.values["duty_hours"] = json!(if case.starts_with("outside") {
                "04:00-05:00"
            } else {
                ""
            });
            st.values["duty_timezone"] = json!("Asia/Tokyo");
            if case.starts_with("stalled") {
                st.values["read_cursor_mode"] = json!("shadow");
                st.values["ack_deadline_minutes"] = json!(15);
                st.values["settle_seconds"] = json!(120);
                db.execute(
                        "INSERT INTO messages(id,group_name,side,kind,text,fingerprint,role,seen_at)
                         VALUES(0,?,'center','text','12:00','1200','system','2025-12-31T12:00:00+09:00')",
                        [GROUP],
                    ).unwrap();
            }
            if case == "closed" {
                db.execute("UPDATE groups SET enabled=0", []).unwrap();
            }
            let at = if case.starts_with("stalled") {
                "2026-01-01T01:11:00+09:00"
            } else {
                "2026-01-01T00:50:00+09:00"
            };
            let epoch = utc(at).timestamp() as f64;
            let mut fresh = vec![
                message("left", "学生乙", "请讲解这道题的第二处错误"),
                message("left", "学生甲", "请讲解这道题的第二处错误"),
            ];
            if case == "only-answered" {
                fresh[0].sender = "学生甲".into();
            }
            if case == "reverse-quote" {
                fresh.swap(0, 1);
            }
            if case.starts_with("other") {
                fresh.truncate(1);
            }
            if case == "photo" {
                fresh[0].kind = "image";
            }
            if case == "configured" {
                st.values["ack_text"] = json!("已看到，老师等会儿回复你。");
            }
            let mut reply = message(
                "left",
                "合成助教",
                match case {
                    "ack" | "last-ack" | "continued" | "notice" | "timeline" | "clock-reply"
                    | "clock-event" | "clock-notice" | "clock-other" => "＠学生甲 收到",
                    "compact" => "＠学生甲这道题要用过去时。",
                    "compact-ack" => "＠学生甲收到",
                    "compact-long" => "＠学生甲收到，老师马上看～",
                    "mid" => "先看这里 ＠学生甲 这题应该用过去时。",
                    "outside-ack" | "fallback" => "＠学生甲 收到，老师马上看～",
                    "configured" => "＠学生甲 已看到，老师等会儿回复你。",
                    "quote" | "other-quote" | "reverse-quote" | "partial-quote" => {
                        "这里要看完整的主句，先找谓语。"
                    }
                    _ => "＠学生甲 这里要看完整的主句，先找谓语。",
                },
            );
            if case.ends_with("quote") {
                reply.extra =
                    json!({"quote":{"sender":"学生甲","text":"请讲解这道题的第二处错误"}});
            }
            fresh.push(reply);
            if case.starts_with("clock-") {
                let label = if case == "clock-event" {
                    "群公告已更新"
                } else {
                    "0:46"
                };
                fresh.push(message("center", "", label));
                if case == "clock-other" {
                    fresh.push(message("left", "学生乙", "还有一个问题"));
                }
                let text = if case == "clock-notice" {
                    "请大家留意下次上课的时间。"
                } else {
                    "这里要看完整的主句，先找谓语。"
                };
                fresh.push(message("left", "合成助教", text));
            }
            if case == "timeline" {
                fresh.push(message("center", "", "0:46"));
            }
            if matches!(case, "notice" | "timeline") {
                fresh.push(message("left", "合成助教", "请大家注意明天的上课时间。"));
            }
            if case == "again" {
                fresh.push(message("left", "学生甲", "我还有一个语法问题"));
            }
            if case == "last-ack" {
                fresh.push(message(
                    "left",
                    "合成助教",
                    "＠学生乙 这题是语法题，先看主语。",
                ));
            }
            if case == "continued" {
                fresh.push(message(
                    "left",
                    "合成助教",
                    "这里要看完整的主句，先找谓语。",
                ));
            }
            while fresh.len() < 26 {
                let i = fresh.len();
                let words = if case == "ack" {
                    "＠学生甲 收到".to_string()
                } else {
                    format!(
                        "{}第{i}段",
                        char::from(b'a' + i as u8).to_string().repeat(14)
                    )
                };
                fresh.push(message("left", "合成助教", &words));
            }
            if matches!(
                case,
                "ack" | "fallback" | "configured" | "outside-ack" | "compact-ack" | "compact-long"
            ) {
                fresh.truncate(3);
            }
            if case == "self" {
                fresh.push(message("right", "", "以前已经发过的独立讲解"));
            }
            if case.starts_with("stalled-") {
                fresh.truncate(3);
            }
            if case == "stalled-append-ack-recall" {
                fresh.truncate(1);
                fresh.push(message("left", "合成助教", "＠学生乙 收到"));
            }
            if case == "stalled-append-run" {
                for _ in 0..4 {
                    fresh.insert(1, message("left", "学生乙", "这句呢"));
                }
            }
            let expected = if case == "no-count" {
                0
            } else {
                fresh.iter().filter(|r| r.side == "left").count()
            };
            let mut archive = CaseRecorder::open(dir.path()).unwrap();
            archive.remember_page(None).unwrap();
            let mut messages = vec![message("left", "旧学生", "这是未读角标之前的历史题")];
            if case == "stalled-append-history" {
                messages.extend(fresh.iter().cloned());
                messages.push(message("left", "旧学生", "这是历史窗口内已经解决的问题"));
            }
            if case.starts_with("stalled") {
                messages.push(message("center", "", "0:46"));
            }
            messages.extend(fresh);
            let initial_len = messages.len();
            if case.starts_with("stalled-append") {
                messages.push(message("left", "学生丙", "能不能讲一下新题"));
                if case == "stalled-append-repeat" {
                    messages.extend_from_within(2..initial_len);
                }
            } else if case == "stalled-anchor" {
                messages.extend(repeated.map(|words| message("left", "学生丙", words)));
            }
            let split = if case == "reply" || case == "photo" {
                13
            } else if matches!(case, "stalled-append-page" | "stalled-append-run") {
                3
            } else {
                0
            };
            let mut pages = Pages {
                older: vec![],
                shift: None,
                asked: 0,
                archive,
                reactions: None,
            };
            for (i, m) in messages.iter_mut().enumerate() {
                let y = 50 + i as i32 * 66;
                m.bounds = [15, y, 416, y + 50];
            }
            let initial = wrap(messages[..initial_len].to_vec(), 0);
            let replacement = match case {
                "stalled-append-ocr" => Some(message("left", "学生乙", "请讲解这道题的第ニ处错误")),
                "stalled-append-recall" | "stalled-append-ack-recall" => {
                    Some(message("center", "", "学生乙撤回了一条消息"))
                }
                _ => None,
            };
            if let Some(mut m) = replacement {
                m.bounds = messages[2].bounds;
                messages[2] = m;
            }
            if split > 0 {
                let distance = split as i32 * 66;
                pages.shift = Some(distance);
                let overlap = if case == "stalled-append-page" { 2 } else { 3 };
                pages
                    .older
                    .push(wrap(messages[..split + overlap].to_vec(), 1));
                for m in &mut messages[split..] {
                    m.bounds[1] -= distance;
                    m.bounds[3] -= distance;
                }
            }
            let latest = wrap(messages[split..].to_vec(), 0);
            let state = json!({"initialized":1,"error_count":0});
            let make_request = |expected| Request {
                st: &st,
                group: GROUP,
                latest: &latest,
                at,
                epoch,
                expected,
                signature: "",
                bottom: BottomEvidence {
                    confirmed: true,
                    stable: true,
                    jump: false,
                    gap: None,
                    rounds: 1,
                },
                saved: &Value::Null,
                previous: 0,
                group_state: &state,
            };
            if case.starts_with("stalled") {
                use answer_autopilot::cursor::reader::record_read;
                let older = wrap(
                    vec![
                        message("center", "", "昨天 10:00"),
                        message("left", "旧学生", "第一道已经讲过的题"),
                        message("left", "旧学生", "第二道已经讲过的题"),
                        message("left", "旧学生", "第三道已经讲过的题"),
                    ],
                    0,
                );
                for delta in [0, 10, 30, 70, 150, 310, 610, 660, 960] {
                    let state = answer_autopilot::store::rows(
                        db,
                        "SELECT initialized,last_error,error_count FROM groups WHERE name=?",
                        [GROUP],
                    )
                    .unwrap()
                    .remove(0);
                    let tick = (utc(at) - chrono::TimeDelta::seconds(1260 - delta)).to_rfc3339();
                    let mut attempt = make_request(expected);
                    attempt.group_state = &state;
                    attempt.at = &tick;
                    attempt.epoch = utc(&tick).timestamp() as f64;
                    attempt.bottom.confirmed = false;
                    attempt.latest = &initial;
                    if delta == 960 && case == "stalled-shifted" {
                        attempt.latest = &older;
                    }
                    let Err(err) = view(db, &attempt, &mut pages, &mut Changes::default()) else {
                        panic!("must not dismiss the unread batch without checking the endpoint")
                    };
                    record_read(db, GROUP, Some(&err), attempt.epoch, &tick).unwrap();
                    if delta >= 660 {
                        assert!(err.to_string().contains("未答学生"));
                        let retry: f64 = db
                            .query_row("SELECT retry_at FROM groups WHERE name=?", [GROUP], |r| {
                                r.get(0)
                            })
                            .unwrap();
                        assert_eq!(retry, attempt.epoch + 300.);
                    }
                    let notices: i64 = db
                        .query_row(
                            "SELECT COUNT(*) FROM events WHERE text LIKE '%未答学生%' AND level='WARN'",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap();
                    assert_eq!(notices, i64::from(delta >= 660));
                    assert_eq!(pages.asked, 0);
                }
            }
            let mut changes = Changes::default();
            let badge = if case == "stalled-anchor" {
                expected + 2
            } else {
                expected
            };
            let (new, first) = view(db, &make_request(badge), &mut pages, &mut changes)
                .unwrap_or_else(|e| panic!("{case}: {e:?}"));
            assert!(first, "{case}");
            if matches!(case, "stalled-append-page" | "stalled-append-run") {
                assert_eq!(pages.asked, 1);
                assert_eq!(new[0].text, "请讲解这道题的第二处错误");
            }
            let rows = new.iter().map(|m| m.record()).collect::<Vec<_>>();
            let mut photos = Captures(vec![]);
            let mut memory = TeacherMemory::default();
            let replay = reader_data::ingest(
                db,
                &mut memory,
                &st,
                GROUP,
                &rows,
                first,
                at,
                epoch,
                &mut photos,
                &mut changes,
            )
            .unwrap();
            reader_data::save_boundary(db, GROUP, &rows, at, "frame", replay).unwrap();
            if case.starts_with("stalled") {
                answer_autopilot::cursor::reader::record_read(db, GROUP, None, epoch, at).unwrap();
                let pending: i64 = db
                    .query_row(
                        "SELECT COUNT(*) FROM kv WHERE key=?",
                        [format!("unconfirmed_reads:{GROUP}")],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(pending, 0);
            }
            let json: String = db
                .query_row(
                    "SELECT value FROM kv WHERE key=?",
                    [format!("read_boundary:{GROUP}")],
                    |r| r.get(0),
                )
                .unwrap();
            let saved: Value = serde_json::from_str(&json).unwrap();
            let second = Request {
                saved: &saved,
                signature: "frame",
                ..make_request(0)
            };
            let (next, first) = view(db, &second, &mut pages, &mut Changes::default()).unwrap();
            assert!(next.is_empty() && !first, "{case}");
            if matches!(case, "quote" | "reverse-quote" | "partial-quote") {
                // A different screen signature cannot fall back to the only stored
                // student if the last (answered) staff bubble is missing in OCR.
                assert_eq!(saved["resynced"], true);
                let mut changed = wrap(
                    vec![
                        message("left", "学生乙", "请讲解这道题的第二处错误"),
                        message("left", "学生甲", "请讲解这道题的第二处错误"),
                    ],
                    0,
                );
                if case == "reverse-quote" {
                    changed.swap(0, 1);
                }
                if case == "partial-quote" {
                    changed.extend(wrap(
                        vec![message(
                            "left",
                            "合成助教",
                            "这里要看完整的主句，先找谓语。",
                        )],
                        0,
                    ));
                }
                let lost = Request {
                    latest: &changed,
                    saved: &saved,
                    signature: "repainted",
                    ..make_request(0)
                };
                let result = view(db, &lost, &mut pages, &mut Changes::default());
                assert!(
                    result.is_err() || result.unwrap().0.is_empty(),
                    "must not reingest 甲"
                );
                prior_searches(db, 2);
                let retries = json!({"initialized":1,"error_count":2});
                for extra in [false, true] {
                    let mut visible = changed.clone();
                    if extra {
                        visible.extend(wrap(
                            vec![message("left", "学生丙", "老师麻烦讲一下新的例题")],
                            0,
                        ));
                    }
                    let retry = Request {
                        latest: &visible,
                        saved: &saved,
                        signature: "lost-staff",
                        group_state: &retries,
                        ..make_request(usize::from(extra))
                    };
                    let mut changes = Changes::default();
                    let (batch, rebuild) = view(db, &retry, &mut pages, &mut changes).unwrap();
                    assert_eq!(batch.len(), usize::from(extra), "{case} returned old rows");
                    let records = batch.iter().map(|m| m.record()).collect::<Vec<_>>();
                    reader_data::ingest(
                        db,
                        &mut memory,
                        &st,
                        GROUP,
                        &records,
                        rebuild,
                        at,
                        epoch,
                        &mut photos,
                        &mut changes,
                    )
                    .unwrap();
                    let n: i64 = db
                        .query_row("SELECT COUNT(*) FROM questions", [], |r| r.get(0))
                        .unwrap();
                    assert_eq!(n, 1 + i64::from(extra), "old reply reopened after retries");
                }
            }
            let active = answer_autopilot::store::rows(
                db,
                "SELECT student,ack_state FROM questions ORDER BY id",
                [],
            )
            .unwrap();
            match case {
                "closed" | "outside" | "outside-ack" | "self" | "only-answered" | "no-count" => {
                    assert!(active.is_empty(), "{case} {active:?}")
                }
                "last-ack" => {
                    assert_eq!(active.len(), 1, "{case} {active:?}");
                    assert_eq!(active[0]["student"], "学生甲");
                    assert_eq!(active[0]["ack_state"], "SENT");
                }
                "quote"
                | "reverse-quote"
                | "partial-quote"
                | "stalled-anchor"
                | "stalled-append"
                | "stalled-append-page"
                | "stalled-append-run"
                | "stalled-append-repeat"
                | "stalled-append-history"
                | "stalled-append-ocr" => {
                    assert_eq!(
                        active.len(),
                        2,
                        "{case} {active:?}, read rows {}",
                        rows.len()
                    );
                    assert_eq!(active[0]["student"], "学生乙");
                    assert_eq!(active[1]["student"], "学生丙");
                }
                "stalled-append-recall" | "stalled-append-ack-recall" => {
                    assert_eq!(active.len(), 1);
                    assert_eq!(active[0]["student"], "学生丙");
                }
                "ack" | "again" | "fallback" | "configured" | "compact-ack" | "compact-long"
                | "notice" | "timeline" | "clock-event" | "clock-notice" | "clock-other" => {
                    assert_eq!(active.len(), 2, "{case} {active:?}");
                    assert_eq!(active[0]["student"], "学生乙");
                    assert_eq!(active[1]["student"], "学生甲");
                    assert_eq!(active[0]["ack_state"], "PENDING");
                    assert_eq!(
                        active[1]["ack_state"],
                        if case == "again" { "PENDING" } else { "SENT" }
                    );
                }
                _ => {
                    assert_eq!(active.len(), 1, "{case} {active:?}");
                    assert_eq!(active[0]["student"], "学生乙");
                }
            }
            if case == "photo" {
                assert_eq!(photos.0, vec![0]);
            } else {
                assert!(photos.0.is_empty());
            }
        }
    }

    #[test]
    fn fs_read_068_unread_gap_retries_change_step_and_keep_the_incomplete_batch() {
        use answer_autopilot::cursor::reader::record_read;
        let (dir, mut store) = fixture(&[("right", STORED)], &[], "2025-12-31T12:00:00+09:00");
        let unread_key = format!("unread:{GROUP}");
        let unread = json!({"count":26,"above":20,"opened":true});
        store.put(&unread_key, &unread).unwrap();
        let at = "2026-01-01T00:50:00+09:00";
        for i in 0..4 {
            let latest = (0..7)
                .map(|n| message("left", "甲", &format!("第{n}条合成消息")))
                .collect();
            let (err, pages) = attempt_at(&dir, &mut store, latest, true, i, 26).unwrap_err();
            assert!(err.to_string().contains("两屏之间未能连上"));
            assert_eq!(pages, 1);
            record_read(
                store.connection(),
                GROUP,
                Some(&err),
                utc(at).timestamp() as f64 + i as f64,
                at,
            )
            .unwrap();
            assert_eq!(store.get(&unread_key).unwrap().as_ref(), Some(&unread));
            assert!(
                store
                    .get(&format!("read_boundary:{GROUP}"))
                    .unwrap()
                    .is_none()
            );
        }
        let mut cases = std::fs::read_dir(dir.path().join("cursor-cases"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with("-unread_gap"))
            .collect::<Vec<_>>();
        cases.sort();
        assert_eq!(cases.len(), 3);
        for (path, step) in cases.iter().zip([5, 1, 2]) {
            let data = CaseRecorder::load(path).unwrap();
            assert_eq!(data["decision"]["expected"], 26);
            assert_eq!(data["decision"]["counted"], 7);
            assert_eq!(data["decision"]["step"], step);
            assert_eq!(data["pages"][0]["rows"].as_array().unwrap().len(), 7);
            assert_eq!(data["pages"][1]["rows"].as_array().unwrap().len(), 1);
        }
    }

    #[test]
    fn fs_read_074_old_anchor_does_not_validate_duplicate_projected_slots() {
        let at = "2026-01-01T00:50:00+09:00";
        let (dir, mut store) = fixture(
            &[("center", "0:42"), ("right", STORED)],
            &[],
            "2026-01-01T00:43:00+09:00",
        );
        let st = Settings::load(dir.path());
        let row = |side, who, text: &str, y| {
            let mut m = message(side, who, text);
            m.bounds = [20, y, 120, y + 30];
            m
        };
        let latest = wrap(
            vec![
                row("left", "甲", "先讲这道选择题", 20),
                row("left", "甲", "再看看这里的语法", 80),
                row("left", "甲", "第三句主语是什么", 140),
                row("left", "甲", "最后是这个例句", 200),
            ],
            0,
        );
        let older = vec![
            row("center", "", "0:42", 10),
            row("right", "", STORED, 70),
            row("left", "乙", "还漏了一道作文题", 130),
            row("left", "甲", "先讲这道选择题", 200),
            row("left", "甲", "再看看这里的语法", 260),
            row("left", "甲", "第三句主语是什么", 320),
        ];
        let saved = json!({});
        let state = json!({"initialized":1,"error_count":0});
        for (omit, expected) in [(true, 5), (true, 0), (false, 5), (false, 0)] {
            let mut page = older.clone();
            if omit {
                page.remove(3);
            }
            let mut pages = Pages {
                older: vec![wrap(page, 1)],
                shift: Some(180),
                asked: 0,
                archive: CaseRecorder::open(dir.path()).unwrap(),
                reactions: None,
            };
            let request = Request {
                st: &st,
                group: GROUP,
                latest: &latest,
                at,
                epoch: utc(at).timestamp() as f64,
                expected,
                signature: "",
                bottom: BottomEvidence {
                    confirmed: true,
                    stable: true,
                    jump: false,
                    gap: Some(22),
                    rounds: 1,
                },
                saved: &saved,
                previous: 0,
                group_state: &state,
            };
            let got = view(
                store.connection_mut(),
                &request,
                &mut pages,
                &mut Changes::default(),
            );
            assert_eq!(pages.asked, 1);
            if omit {
                assert!(
                    matches!(
                        got,
                        Err(answer_autopilot::cursor::delivery::Error::Viewport(_))
                    ),
                    "duplicated suffix: {:?}",
                    got.as_ref().ok().map(|r| r.0.len())
                );
            } else {
                let (rows, first) = got.unwrap();
                assert!(!first);
                assert_eq!(rows.len(), 5);
                assert_eq!(rows[0].name(), "乙");
            }
        }
    }

    #[test]
    fn fs_read_079_recheck_same_frame_before_stale_fallback_or_duplicate_tail() {
        use answer_autopilot::cursor::{reader_data, reader_roles::TeacherMemory};
        struct NoMedia;
        impl reader_data::Material for NoMedia {
            fn photo(
                &mut self,
                _: &rusqlite::Connection,
                _: usize,
            ) -> Result<(String, Option<String>)> {
                panic!("text only")
            }
            fn save_thumb(&mut self, _: usize, _: i64) {
                panic!("text only")
            }
            fn teacher_ack(&mut self, _: &str) -> Option<bool> {
                panic!("no model")
            }
        }
        for mode in ["shadow", "active", "legacy"] {
            for case in [
                "clock", "partial", "growing", "repeated", "stale", "retried",
            ] {
                let seen = if matches!(case, "stale" | "partial" | "clock") {
                    "2026-01-01T08:00:00+09:00"
                } else {
                    "2026-01-01T11:59:59+09:00"
                };
                let at = "2026-01-01T12:00:00+09:00";
                let (dir, mut store) = fixture(&[], &[], seen);
                let db = store.connection_mut();
                let mut st = Settings::load(dir.path());
                st.values["read_cursor_mode"] = json!(mode);
                st.values["local_intent_enabled"] = json!(false);
                let rows = |who: &str, body: &str, y: i32| {
                    let mut row = message("left", who, body);
                    row.bounds = [20, y, 310, y + 36];
                    row
                };
                let a = "合成阅读练习第一题如何定位原句";
                let b = "合成阅读练习第二题为什么选这个选项";
                let mut old = vec![rows("甲", a, 100), rows("乙", b, 180)];
                if matches!(case, "stale" | "partial" | "clock") {
                    old.insert(0, message("center", "", "08:00"));
                }
                for m in &old {
                    db.execute("INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,role,seen_at) VALUES(?,?,?,'text',?,?,?,?)",rusqlite::params![GROUP,m.side,m.sender,m.fingerprint,m.text,if m.side=="left" {"student"}else{"system"},seen]).unwrap();
                }
                reader_data::save_boundary(
                    db,
                    GROUP,
                    &old.iter().map(ChatMessage::record).collect::<Vec<_>>(),
                    seen,
                    "frame",
                    false,
                )
                .unwrap();
                let saved: Value = serde_json::from_str(
                    &db.query_row(
                        "SELECT value FROM kv WHERE key=?",
                        [format!("read_boundary:{GROUP}")],
                        |row| row.get::<_, String>(0),
                    )
                    .unwrap(),
                )
                .unwrap();
                let mut pages = Pages {
                    older: vec![],
                    shift: None,
                    asked: 0,
                    archive: CaseRecorder::open(dir.path()).unwrap(),
                    reactions: None,
                };
                let again = case == "repeated";
                let latest = wrap(
                    if again {
                        vec![old[1].clone(), rows("甲", a, 260), rows("乙", b, 340)]
                    } else if case == "partial" {
                        vec![old[0].clone(), old[2].clone()]
                    } else if case == "clock" {
                        old[1..].to_vec()
                    } else {
                        old
                    },
                    0,
                );
                if case == "retried" {
                    prior_searches(db, 2);
                }
                let state = json!({"initialized":1,"error_count":if case=="retried"{2}else{0}});
                let request = Request {
                    st: &st,
                    group: GROUP,
                    latest: &latest,
                    at,
                    epoch: utc(at).timestamp() as f64,
                    expected: if again { 2 } else { 1 },
                    signature: "frame",
                    bottom: BottomEvidence {
                        confirmed: mode != "legacy",
                        stable: true,
                        jump: false,
                        gap: (mode != "legacy").then_some(22),
                        rounds: 1,
                    },
                    saved: &saved,
                    previous: 0,
                    group_state: &state,
                };
                let mut changes = Changes::default();
                let initial = view(db, &request, &mut pages, &mut changes);
                assert_eq!(initial.is_err(), !again, "{mode}/{case}");
                let (new, first) = match initial {
                    Err(answer_autopilot::cursor::delivery::Error::Viewport(reason)) if !again => {
                        let retry = json!({"initialized":1,"error_count":0,"last_error":reason});
                        let growing = case == "growing";
                        if growing {
                            assert!(matches!(
                                view(
                                    db,
                                    &Request {
                                        group_state: &retry,
                                        expected: 2,
                                        epoch: request.epoch + 10.,
                                        ..request
                                    },
                                    &mut pages,
                                    &mut changes
                                ),
                                Err(answer_autopilot::cursor::delivery::Error::Viewport(_))
                            ));
                        }
                        view(
                            db,
                            &Request {
                                group_state: &retry,
                                expected: if growing { 2 } else { 1 },
                                epoch: request.epoch + if growing { 30. } else { 10. },
                                ..request
                            },
                            &mut pages,
                            &mut changes,
                        )
                        .unwrap()
                    }
                    result => result.unwrap_or_else(|e| panic!("{mode}/{case}: {e:?}")),
                };
                let batch = new.iter().map(|row| row.record()).collect::<Vec<_>>();
                reader_data::ingest(
                    db,
                    &mut TeacherMemory::default(),
                    &st,
                    GROUP,
                    &batch,
                    first,
                    at,
                    utc(at).timestamp() as f64,
                    &mut NoMedia,
                    &mut changes,
                )
                .unwrap();
                let mut query=db.prepare("SELECT sender,text FROM messages WHERE group_name=? AND role='student' ORDER BY id").unwrap();
                let inserted = query
                    .query_map([GROUP], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                let mut wanted = vec![
                    ("甲".to_string(), a.to_string()),
                    ("乙".to_string(), b.to_string()),
                ];
                if again {
                    wanted.extend_from_within(..);
                }
                assert_eq!(inserted, wanted, "{mode}/{case}");
            }
        }
    }

    #[test]
    fn fs_read_070_scroll_stop_and_animated_fallback_cannot_clear_unread() {
        use answer_autopilot::cursor::{controls::Rect, reader_data::save_boundary};
        let at = "2026-01-01T00:50:00+09:00";
        let (dir, mut store) = fixture(&[("right", STORED)], &[], "2025-12-31T12:00:00+09:00");
        let mut pages = Pages {
            older: vec![],
            shift: None,
            asked: 0,
            archive: CaseRecorder::open(dir.path()).unwrap(),
            reactions: None,
        };
        let st = Settings::load(dir.path());
        let saved = json!({});
        let state = json!({"initialized":1,"error_count":0});
        let latest = wrap(
            (0..7)
                .map(|i| message("left", "甲", &format!("合成练习第{i}条消息")))
                .collect(),
            0,
        );
        let mut request = Request {
            st: &st,
            group: GROUP,
            latest: &latest,
            at,
            epoch: utc(at).timestamp() as f64,
            expected: 26,
            signature: "",
            bottom: BottomEvidence {
                confirmed: true,
                stable: true,
                jump: false,
                gap: Some(22),
                rounds: 1,
            },
            saved: &saved,
            previous: 0,
            group_state: &state,
        };
        let stop = view(
            store.connection_mut(),
            &request,
            &mut pages,
            &mut Changes::default(),
        );
        assert!(matches!(
            stop,
            Err(answer_autopilot::cursor::delivery::Error::Viewport(_))
        ));
        assert_eq!(pages.asked, 1);
        let mut history = vec![
            message("center", "", "0:44"),
            message("right", "", STORED),
            message("left", "甲", "谢谢"),
            message("right", "", "另一段独立且足够长的合成讲解"),
            message("center", "", "0:48"),
            message("left", "甲", "这个句子我还想重新问一次"),
            message("left", "甲", "谢谢"),
        ];
        for (i, row) in history.iter_mut().enumerate() {
            let top = i as i32 * 120;
            row.bounds = [20, top, 120, top + 100];
        }
        let pair = [2, 6].map(|i| Rect {
            left: 20,
            top: i * 120,
            right: 120,
            bottom: i * 120 + 100,
        });
        pages.reactions = Some(pair);
        let records = history.iter().map(ChatMessage::record).collect::<Vec<_>>();
        save_boundary(store.connection_mut(), GROUP, &records, at, "old", false).unwrap();
        let old = store
            .get(&format!("read_boundary:{GROUP}"))
            .unwrap()
            .unwrap();
        request.saved = &old;
        request.expected = 2;
        // The old pass missed the bottom two messages on this exact image.
        // A still frame may have lost the previous animation proof. Neither
        // the in-memory nor the persisted signature can dismiss the badge.
        let mut recovered = history.clone();
        recovered.extend([
            message("left", "乙", "漏掉的第一条合成问题"),
            message("left", "乙", "漏掉的第二条合成问题"),
        ]);
        let recovered = wrap(recovered, 0);
        request.latest = &recovered;
        request.signature = "old";
        for proof in [None, Some(pair)] {
            pages.reactions = proof;
            let (rows, first) = view(
                store.connection_mut(),
                &request,
                &mut pages,
                &mut Changes::default(),
            )
            .unwrap();
            assert!(!first);
            assert_eq!(rows.iter().map(|m| m.slot).collect::<Vec<_>>(), [7, 8]);
        }
        request.signature = "";
        let mut repeated = history.clone();
        repeated[6].text = "谢谢\n00".into();
        repeated[6].fingerprint = text_key(&repeated[6].text);
        repeated.extend_from_slice(&history[5..]);
        for (i, row) in repeated.iter_mut().enumerate().skip(7) {
            let top = i as i32 * 120;
            row.bounds = [20, top, 120, top + 100];
        }
        let unchanged = wrap(repeated.clone(), 0);
        request.latest = &unchanged;
        let got = view(
            store.connection_mut(),
            &request,
            &mut pages,
            &mut Changes::default(),
        )
        .unwrap();
        assert_eq!(got.0.len(), 2);
        // An unchanged teacher bubble may be drawn at a different height.
        // Even without a badge, keep the genuine repeated pair at the bottom.
        repeated[1].bounds[1] += 18;
        let moved = wrap(repeated.clone(), 0);
        request.latest = &moved;
        let (rows, _) = view(
            store.connection_mut(),
            &request,
            &mut pages,
            &mut Changes::default(),
        )
        .unwrap();
        assert_eq!(rows.iter().map(|m| m.slot).collect::<Vec<_>>(), [7, 8]);
        request.expected = 0;
        let (rows, first) = view(
            store.connection_mut(),
            &request,
            &mut pages,
            &mut Changes::default(),
        )
        .unwrap();
        assert!(!first);
        assert_eq!(rows.iter().map(|m| m.slot).collect::<Vec<_>>(), [7, 8]);
        // An actual content change rules out the animation-only shortcut.
        // A generic fallback must also preserve both new messages.
        let mut changed = repeated.clone();
        changed[1].text.push('新');
        changed[1].fingerprint = text_key(&changed[1].text);
        let changed = wrap(changed, 0);
        request.latest = &changed;
        for expected in [0, 2] {
            request.expected = expected;
            let (rows, first) = view(
                store.connection_mut(),
                &request,
                &mut pages,
                &mut Changes::default(),
            )
            .unwrap();
            assert!(!first);
            assert_eq!(rows.iter().map(|m| m.slot).collect::<Vec<_>>(), [7, 8]);
        }
        repeated[4].text = "0:49".into();
        let conflict = wrap(repeated, 0);
        request.latest = &conflict;
        request.expected = 0;
        let (rows, _) = view(
            store.connection_mut(),
            &request,
            &mut pages,
            &mut Changes::default(),
        )
        .unwrap();
        assert!(
            rows.iter()
                .map(|m| m.slot)
                .collect::<Vec<_>>()
                .ends_with(&[7, 8])
        );
    }

    #[test]
    fn fs_read_105_clock_rollback_cannot_keep_future_viewport_evidence() {
        let (dir, mut store) = fixture(&[("right", STORED)], &[], "2025-12-31T15:22:00+09:00");
        let start = utc("2026-01-01T00:50:00+09:00").timestamp() as f64;
        let key = format!("unconfirmed_reads:{GROUP}");
        for (since, last) in [(start + 3500., start + 3600.), (start + 30., start - 1.)] {
            store
                .put(
                    &key,
                    &json!({
                        "since": since, "last": last, "searched": true, "reads": 5,
                    }),
                )
                .unwrap();
            let read = attempt_at(
                &dir,
                &mut store,
                vec![message("right", "", "合成的另一个画面")],
                false,
                0,
                0,
            );
            let (err, pages) = read.unwrap_err();
            assert!(err.to_string().contains("最新位置未确认"));
            assert_eq!(pages, 0);
            let wait = store.get(&key).unwrap().unwrap();
            assert_eq!(wait["reads"], 1);
            assert_eq!(wait["since"].as_f64(), Some(start));
            assert_eq!(wait["searched"], false);
        }
    }

    #[test]
    fn fs_read_053_stale_shadow_search_budget_and_capture() {
        use answer_autopilot::cursor::reader::{Reader, record_read};

        let start = utc("2026-01-01T00:50:00+09:00").timestamp() as f64;
        let latest = || vec![message("right", "", "合成群里另一条消息")];
        for (settle, budget, attempts) in [
            (297, 483, vec![0, 10, 30, 70, 150, 310, 483]),
            (900, 60, vec![0, 10, 30, 50, 60]),
        ] {
            let (dir, mut store) = fixture(&[("right", STORED)], &[], "2025-12-31T15:22:00+09:00");
            let config = json!({"read_cursor_mode":"shadow", "groups":[GROUP], "test_mode":false,
                "ack_deadline_minutes":15, "settle_seconds":settle, "resync_after_hours":3});
            std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
            let st = Settings::load(dir.path());
            let mut reader = Reader::default();
            for (i, later) in attempts.into_iter().enumerate() {
                let now = start + later as f64;
                let db = store.connection();
                if i > 0 {
                    assert!(reader.ready(db, &st, now - 0.1).unwrap().is_empty());
                }
                assert_eq!(reader.ready(db, &st, now).unwrap().len(), 1);
                let read = attempt_at(&dir, &mut store, latest(), false, later, 0);
                let db = store.connection();
                if later == budget {
                    assert_eq!(read.unwrap().1, 0, "stale release uses the current screen");
                    let alerts: u32 = db.query_row(
                        "SELECT count(*) FROM events WHERE level='ERROR' AND text LIKE '%人工核对%'",
                        [], |r| r.get(0),
                    ).unwrap();
                    assert_eq!(alerts, 1);
                    let stale: u32 = db.query_row(
                        "SELECT count(*) FROM events WHERE text LIKE '%已读位置超过重同步时限，按当前画面继续%'",
                        [], |r| r.get(0),
                    ).unwrap();
                    assert_eq!(stale, 1);
                    record_read(db, GROUP, None, now, "fixture").unwrap();
                } else {
                    let (err, pages) = read.unwrap_err();
                    assert!(err.to_string().contains("最新位置未确认"));
                    assert_eq!(pages, 0, "an expired read position must not start a search");
                    let wait = store
                        .get(&format!("unconfirmed_reads:{GROUP}"))
                        .unwrap()
                        .unwrap();
                    assert_eq!(wait["searched"], false);
                    record_read(db, GROUP, Some(&err), now, "fixture").unwrap();
                }
            }
            let captures = || {
                std::fs::read_dir(dir.path().join("cursor-cases"))
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .filter(|p| CaseRecorder::load(p).unwrap()["kind"] == "unconfirmed")
                    .map(|p| {
                        let case = CaseRecorder::load(&p).unwrap();
                        assert_eq!(case["decision"]["bottom"]["confirmed"], false);
                        assert_eq!(case["frame_files"].as_object().unwrap().len(), 1);
                        image::open(p.join("frames/00.png"))
                            .unwrap()
                            .to_rgb8()
                            .get_pixel(0, 0)[0]
                    })
                    .collect::<Vec<_>>()
            };
            let mut frames = captures();
            frames.sort_unstable();
            assert_eq!(frames, [0, 10, 30]);
            assert!(attempt_at(&dir, &mut store, latest(), false, 3599, 0).is_err());
            assert_eq!(captures().len(), 3);
            assert!(attempt_at(&dir, &mut store, latest(), false, 3600, 0).is_err());
            assert_eq!(captures().len(), 4);

            store
                .connection()
                .execute_batch(
                    "CREATE TRIGGER unavailable_capture_quota BEFORE INSERT ON kv
                 WHEN NEW.key LIKE 'cursor_unconfirmed_reports:%'
                 BEGIN SELECT RAISE(ABORT, 'synthetic capture failure'); END;",
                )
                .unwrap();
            let (err, pages) = attempt_at(&dir, &mut store, latest(), false, 7200, 0).unwrap_err();
            assert!(err.to_string().contains("最新位置未确认"));
            assert_eq!(pages, 0);
            assert_eq!(captures().len(), 4);
        }
    }

    #[test]
    fn fs_read_090_client_outage_is_not_an_exhausted_anchor_search() {
        use answer_autopilot::cursor::{delivery::Error, reader::record_read};

        let start = utc("2026-01-01T00:50:00+09:00").timestamp() as f64;
        for reason in [
            "WECOM_NOT_RUNNING",
            "WECOM_NOT_RESPONDING",
            "CAPTURE_PIXELS_UNAVAILABLE",
        ] {
            let (dir, mut store) = fixture(&[("right", STORED)], &[], "2026-01-01T00:42:00+09:00");
            let db = store.connection();
            for previous in [1100., 1090., 1070., 1030., 950., 790., 490., 190.] {
                record_read(
                    db,
                    GROUP,
                    Some(&Error::Navigation(reason.into())),
                    start - previous,
                    "fixture",
                )
                .unwrap();
            }
            let latest = || vec![message("right", "", "合成群里画面暂未同步的新消息")];
            for (later, asked, delay) in [(0, 15, 10.), (10, 30, 20.)] {
                let (err, actual) =
                    attempt_with_history(&dir, &mut store, latest(), true, later, 0, 125)
                        .expect_err("a client outage never looked for the anchor");
                assert!(err.to_string().contains("正在重新定位已读消息"));
                assert_eq!(actual, asked, "{reason}");
                let now = start + later as f64;
                let db = store.connection();
                record_read(db, GROUP, Some(&err), now, "fixture").unwrap();
                let retry: f64 = db
                    .query_row("SELECT retry_at FROM groups WHERE name=?", [GROUP], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!(retry, now + delay, "{reason}");
                if later == 0 {
                    record_read(
                        db,
                        GROUP,
                        Some(&Error::Viewport("暂时无法确认窗口".into())),
                        now,
                        "fixture",
                    )
                    .unwrap();
                }
            }
            // Only two actual unsuccessful searches allow the existing fallback.
            let (outcome, pages) =
                attempt_with_history(&dir, &mut store, latest(), true, 30, 0, 125).unwrap();
            assert_eq!(pages, 120);
            assert_eq!(outcome, "ok:1");
            record_read(store.connection(), GROUP, None, start + 30., "fixture").unwrap();
            assert!(
                store
                    .get(&format!("anchor_retries:{GROUP}"))
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn fs_read_053_recent_shadow_position_searches_once_after_three_reads() {
        use answer_autopilot::cursor::reader::record_read;

        let (dir, mut store) = fixture(&[("right", STORED)], &[], "2026-01-01T00:42:00+09:00");
        let start = utc("2026-01-01T00:50:00+09:00").timestamp() as f64;
        for (later, pages, searched) in [
            (0, 0, false),
            (10, 0, false),
            (30, 0, false),
            (70, 15, true),
            (150, 0, true),
        ] {
            let latest = vec![message("right", "", "合成群里另一条消息")];
            let (err, actual) = attempt_at(&dir, &mut store, latest, false, later, 0).unwrap_err();
            assert!(err.to_string().contains("最新位置未确认"));
            assert_eq!(actual, pages);
            assert_eq!(
                store
                    .get(&format!("unconfirmed_reads:{GROUP}"))
                    .unwrap()
                    .unwrap()["searched"],
                searched
            );
            record_read(
                store.connection(),
                GROUP,
                Some(&err),
                start + later as f64,
                "fixture",
            )
            .unwrap();
        }
    }

    /// The reader's bookkeeping after a run of reads: `Some(true)` failed on the viewport,
    /// `Some(false)` failed otherwise, `None` completed. Returns the seconds until the next
    /// read after each, the WARN notices left, and the final retry and error counts.
    pub fn outcomes(reads: &[Option<bool>]) -> (Vec<i64>, i64, u64, u64) {
        use answer_autopilot::cursor::{delivery::Error, reader::record_read};
        let (_dir, store) = fixture(&[], &[], "2026-01-01T00:43:00+09:00");
        let db = store.connection();
        let waits = reads
            .iter()
            .map(|kind| {
                let e = kind.map(|viewport| {
                    if viewport {
                        Error::Viewport("合成：视口未确认".into())
                    } else {
                        Error::Navigation("合成：读取出错".into())
                    }
                });
                record_read(db, GROUP, e.as_ref(), 1000., "2026-01-01T00:50:00+09:00").unwrap();
                let at: f64 = db
                    .query_row("SELECT retry_at FROM groups WHERE name=?", [GROUP], |r| {
                        r.get(0)
                    })
                    .unwrap();
                if at > 0. { at as i64 - 1000 } else { 0 }
            })
            .collect();
        let warns = db
            .query_row("SELECT COUNT(*) FROM events WHERE level='WARN'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let (retries, errors) = counts(db);
        (waits, warns, retries, errors)
    }
    fn counts(db: &rusqlite::Connection) -> (u64, u64) {
        let retries = db
            .query_row(
                "SELECT COALESCE((SELECT value FROM kv WHERE key=?),'0')",
                [format!("viewport_retries:{GROUP}")],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
            .parse()
            .unwrap();
        let errors = db
            .query_row(
                "SELECT error_count FROM groups WHERE name=?",
                [GROUP],
                |r| r.get(0),
            )
            .unwrap();
        (retries, errors)
    }
    /// Successive reads of the fixture group, each followed by the reader's own bookkeeping
    /// (`record_read`) and started when the retry it set comes due. Per read: outcome, screens
    /// paged, viewport retries counted, the group's error count, and seconds until the next read.
    pub fn ladder(
        latest: fn() -> Vec<ChatMessage>,
        confirmed: bool,
        reads: usize,
        interrupted: Option<usize>,
    ) -> Vec<(String, usize, u64, u64, i64)> {
        use answer_autopilot::cursor::{delivery::Error, reader::record_read};
        let (dir, mut store) = fixture(
            &[("center", "0:42"), ("right", STORED)],
            &[],
            "2026-01-01T00:43:00+09:00",
        );
        let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:50:00+09:00").unwrap();
        let mut later = 0;
        let mut out = vec![];
        for read in 1..=reads {
            // The `interrupted` read fails elsewhere on the viewport before it looks at the screen.
            let result = if interrupted == Some(read) {
                Err((Error::Viewport("合成：超高消息未能复位".into()), 0))
            } else {
                attempt_at(&dir, &mut store, latest(), confirmed, later, 0)
            };
            let now = start + chrono::TimeDelta::seconds(later);
            let (outcome, asked, failure) = match result {
                Ok((outcome, asked)) => (outcome, asked, None),
                Err((e, asked)) => (e.to_string(), asked, Some(e)),
            };
            let db = store.connection();
            record_read(
                db,
                GROUP,
                failure.as_ref(),
                now.timestamp() as f64,
                &now.to_rfc3339(),
            )
            .unwrap();
            let (retries, errors) = counts(db);
            let retry_at: f64 = db
                .query_row("SELECT retry_at FROM groups WHERE name=?", [GROUP], |r| {
                    r.get(0)
                })
                .unwrap();
            let wait = if retry_at > 0. {
                retry_at as i64 - now.timestamp()
            } else {
                0
            };
            let alerts: i64 = db
                .query_row("SELECT COUNT(*) FROM events WHERE level='ERROR'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            let alert = if alerts > 0 { " +alert" } else { "" };
            out.push((format!("{outcome}{alert}"), asked, retries, errors, wait));
            later += wait;
        }
        out
    }
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_read_037_unmatched_read_position_does_not_page_through_older_history() {
    use paging::{message, read};
    // The newest screen shows the stored 0:42 label with an earlier one above it, but the stored
    // reply below it is not recognised (read differently this time).
    let latest = vec![
        message("center", "", "0:13"),
        message("left", "合成学生", "老师这题我还是没懂"),
        message("center", "", "0:42"),
        message("right", "", "这一段先看第二段的结尾怎么收"),
        message("left", "合成学生", "那这里要怎么改"),
    ];
    let (outcome, asked) = read(latest, true, 0);
    assert!(outcome.contains("已查找 0 页"), "{outcome}");
    assert_eq!(asked, 0, "no older screen is paged in");
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_read_041_unconfirmed_reads_add_up_to_the_overdue_limit_through_the_readers_bookkeeping() {
    use paging::{
        GROUP, STORED, ladder, message, outcomes, read_counted, read_expecting, read_seeded,
        unconfirmed,
    };
    fn unmatched() -> Vec<answer_autopilot::cursor::chat::ChatMessage> {
        vec![
            message("left", "合成学生", "老师这题我还是没懂"),
            message("right", "", "这一段先看第二段的结尾怎么收"),
            message("left", "合成学生", "那这里要怎么改"),
        ]
    }
    // Each read is followed by the reader's own bookkeeping and starts when its retry is due.
    // Screen never confirmed as latest and without the read position: three quick re-reads, one
    // search of 15 screens, two more re-reads, then about ten minutes on it reads from the screen
    // with an alert. The retries are never counted from zero again on the way. That completed
    // read clears the count: the next unconfirmed screen is the first of a new round.
    let reads = ladder(unmatched, false, 8, None);
    let brief = reads
        .iter()
        .map(|(_, asked, retries, errors, wait)| (*asked, *retries, *errors, *wait))
        .collect::<Vec<_>>();
    assert_eq!(
        brief,
        [
            (0, 1, 0, 10),
            (0, 2, 0, 20),
            (0, 3, 0, 40),
            (15, 4, 0, 80),
            (0, 5, 0, 160),
            (0, 6, 0, 300),
            (15, 0, 0, 0),
            (0, 1, 0, 10),
        ],
        "{reads:?}"
    );
    assert!(
        reads[..6]
            .iter()
            .all(|r| r.0.contains("最新位置未确认") && !r.0.ends_with("+alert")),
        "{reads:?}"
    );
    assert!(
        reads[6].0.starts_with("ok") && reads[6].0.ends_with("+alert"),
        "{reads:?}"
    );
    assert_eq!(brief[..7].iter().map(|r| r.3).sum::<i64>(), 610);
    // A read that fails elsewhere on the viewport just when the search is due does not use it
    // up: the next read searches, and the release still comes 610 seconds after the first read.
    let reads = ladder(unmatched, false, 7, Some(4));
    let brief = reads
        .iter()
        .map(|(_, asked, retries, errors, wait)| (*asked, *retries, *errors, *wait))
        .collect::<Vec<_>>();
    assert_eq!(
        brief,
        [
            (0, 1, 0, 10),
            (0, 2, 0, 20),
            (0, 3, 0, 40),
            (0, 4, 0, 80),
            (15, 5, 0, 160),
            (0, 6, 0, 300),
            (15, 0, 0, 0),
        ],
        "{reads:?}"
    );
    assert!(
        reads[6].0.starts_with("ok") && reads[6].0.ends_with("+alert"),
        "{reads:?}"
    );
    // Viewport errors of other kinds do not bring the release forward: after six of them the
    // first unconfirmed screen is read again like any other, without an alert.
    let stored = [("center", "0:42"), ("right", STORED)];
    let seen = "2026-01-01T00:43:00+09:00";
    let (outcome, asked) = read_seeded(&stored, &[], unmatched(), false, seen, &|db| {
        db.execute(
            "INSERT INTO kv(key,value) VALUES(?,'6')",
            [format!("viewport_retries:{GROUP}")],
        )
        .unwrap();
    });
    assert!(
        outcome.contains("最新位置未确认") && !outcome.ends_with("+alert") && asked == 0,
        "{outcome} {asked}"
    );
    let now = utc("2026-01-01T00:50:00+09:00").timestamp();
    let seeded = |seen: &str, since: i64, last: i64, reads: u64, searched: bool| {
        read_seeded(&stored, &[], unmatched(), false, seen, &|db| {
            unconfirmed(db, since, last, reads, searched)
        })
    };
    // The release comes at ten minutes, not before.
    let (outcome, asked) = seeded(seen, now - 599, now - 300, 6, true);
    assert!(
        outcome.contains("最新位置未确认") && !outcome.ends_with("+alert") && asked == 0,
        "{outcome} {asked}"
    );
    let (outcome, asked) = seeded(seen, now - 600, now - 300, 6, true);
    assert!(
        outcome.starts_with("ok") && outcome.ends_with("+alert") && asked == 15,
        "{outcome} {asked}"
    );
    // A count left by a read ten hours ago (paused, group off, service stopped) was not being
    // retried: the round starts again, also when the stored messages are past the resync time.
    let old = "2025-12-31T14:00:00+09:00";
    for tail_seen in [seen, old] {
        let (outcome, asked) = seeded(tail_seen, now - 36000, now - 36000, 1, false);
        assert!(
            outcome.contains("最新位置未确认") && !outcome.ends_with("+alert") && asked == 0,
            "{outcome} {asked}"
        );
        let (outcome, _) = seeded(tail_seen, now - 36000, now - 35700, 6, true);
        assert!(
            outcome.contains("最新位置未确认") && !outcome.ends_with("+alert"),
            "{outcome}"
        );
    }
    // The old count is replaced, not carried on: this read is the first of the new round.
    let (outcome, _, reads) = read_counted(&stored, &[], unmatched(), false, seen, 0, &|db| {
        unconfirmed(db, now - 36000, now - 35700, 6, true)
    });
    assert!(
        outcome.contains("最新位置未确认") && reads == 1,
        "{outcome} {reads}"
    );
    // A count lapses once its last read is more than fifteen minutes old, not at fifteen.
    let (outcome, _) = seeded(seen, now - 1500, now - 900, 6, true);
    assert!(
        outcome.starts_with("ok") && outcome.ends_with("+alert"),
        "{outcome}"
    );
    let (outcome, asked) = seeded(seen, now - 1500, now - 901, 6, true);
    assert!(
        outcome.contains("最新位置未确认") && !outcome.ends_with("+alert") && asked == 0,
        "{outcome} {asked}"
    );
    // One such read and then twelve minutes without another (a pause): the three quick
    // re-reads still come first.
    let (outcome, asked) = seeded(seen, now - 720, now - 720, 1, false);
    assert!(
        outcome.contains("最新位置未确认") && !outcome.ends_with("+alert") && asked == 0,
        "{outcome} {asked}"
    );
    // The alert says the read went on from the screen, so it is not raised when the release
    // gives up because the unread count could not be joined across screens.
    let (outcome, _) = read_expecting(&stored, &[], unmatched(), false, seen, 9, &|db| {
        unconfirmed(db, now - 610, now - 300, 6, true)
    });
    assert!(
        outcome.contains("两屏之间未能连上") && !outcome.ends_with("+alert"),
        "{outcome}"
    );
    // A group never read before is read again three times, then read from the screen as before,
    // without paging or an alert.
    let never_read = |reads: u64| {
        read_seeded(&stored, &[], unmatched(), false, seen, &|db| {
            db.execute("UPDATE groups SET initialized=0", []).unwrap();
            if reads > 0 {
                unconfirmed(db, now - 70, now - 40, reads, false);
            }
        })
    };
    let (outcome, asked) = never_read(0);
    assert!(
        outcome.contains("最新位置未确认") && asked == 0,
        "{outcome}"
    );
    let (outcome, asked) = never_read(3);
    assert!(outcome.starts_with("ok") && asked == 0, "{outcome} {asked}");
    // A confirmed screen keeps the earlier ladder: 15 screens, then 30 (all 20 the fixture has),
    // then the first-read rule, with the group's error count going 1, 2, 0 and no alert.
    let reads = ladder(unmatched, true, 3, None);
    let brief = reads
        .iter()
        .map(|(_, asked, retries, errors, wait)| (*asked, *retries, *errors, *wait))
        .collect::<Vec<_>>();
    assert_eq!(
        brief,
        [(15, 0, 1, 10), (21, 0, 2, 20), (21, 0, 0, 0)],
        "{reads:?}"
    );
    assert!(reads[0].0.contains("已查找 15 页"), "{reads:?}");
    assert!(
        reads[2].0.starts_with("ok") && !reads[2].0.ends_with("+alert"),
        "{reads:?}"
    );
    // Both kinds of failure wait 10 seconds doubling to 300. Viewport failures count retries
    // and leave one notice at the third; other failures count against the group, one notice each.
    let waits = vec![10, 20, 40, 80, 160, 300, 300];
    assert_eq!(outcomes(&[Some(true); 7]), (waits.clone(), 1, 7, 0));
    assert_eq!(outcomes(&[Some(false); 7]), (waits, 7, 0, 7));
    // Another kind of failure starts the viewport retries again; a completed read clears both.
    assert_eq!(
        outcomes(&[Some(true), Some(true), Some(false)]),
        (vec![10, 20, 10], 1, 0, 1)
    );
    assert_eq!(
        outcomes(&[Some(false), Some(true), None]),
        (vec![10, 10, 0], 1, 0, 0)
    );
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_read_040_read_loop_compares_a_cut_reply_by_the_text_we_sent() {
    use paging::{message, read_with};
    let first =
        "这篇先把没有提示词的空走完，第5空在动词后面，从句主谓宾齐全，缺的是方式，所以填how。";
    let second = "第7空在in harmony后面，先查介词搭配，harmony与with构成in harmony with，空位是介词，填with。";
    let stored = [
        ("center", "0:42"),
        ("right", first),
        ("right", "介词，填with。"),
    ];
    let latest = || {
        vec![
            message("center", "", "0:42"),
            message("right", "", first),
            message("right", "", second),
            message("left", "合成学生", "那第8空呢"),
        ]
    };
    // With the paragraph in the send ledger the read position is found on the first screen.
    assert_eq!(
        read_with(&stored, &[first, second], latest(), (true, 0, 0)),
        ("ok:1".into(), 0)
    );
    // Without it the stored line cannot be matched and the read pages up as before.
    assert_eq!(read_with(&stored, &[], latest(), (true, 0, 0)).1, 15);
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_read_039_screen_not_confirmed_latest_is_read_again_before_paging_up() {
    use paging::{STORED, message, read, read_seen, read_with};
    let unmatched = || {
        vec![
            message("left", "合成学生", "老师这题我还是没懂"),
            message("right", "", "这一段先看第二段的结尾怎么收"),
            message("left", "合成学生", "那这里要怎么改"),
        ]
    };
    // Not confirmed to be the latest and no read position on it: read again shortly, no paging.
    let (outcome, asked) = read(unmatched(), false, 0);
    assert!(outcome.contains("最新位置未确认"), "{outcome}");
    assert_eq!(asked, 0);
    let (outcome, asked) = read(unmatched(), false, 2);
    assert!(
        outcome.contains("最新位置未确认") && asked == 0,
        "{outcome}"
    );
    // After three such retries it searches up to 15 screens, once, and stays unconfirmed.
    let (outcome, asked) = read(unmatched(), false, 3);
    assert!(outcome.contains("最新位置未确认"), "{outcome}");
    assert_eq!(asked, 15);
    assert_eq!(read(unmatched(), false, 4).1, 0);
    // A confirmed latest screen pages up as before.
    assert_eq!(read(unmatched(), true, 0).1, 15);
    // Not confirmed, but a time label later than the stored ones shows the screen is past them.
    let mut later = unmatched();
    later.insert(0, message("center", "", "0:48"));
    assert_eq!(read(later, false, 0).1, 15);
    // Without that evidence the read position is never rebuilt from the screen: after repeated
    // failures the search stays at 15 screens (not 120) and is retried instead of rebuilt.
    let stored = [("center", "0:42"), ("right", STORED)];
    let (outcome, asked) = read_with(&stored, &[], unmatched(), (false, 3, 2));
    assert!(
        outcome.contains("最新位置未确认") && asked == 15,
        "{outcome} {asked}"
    );
    // A confirmed screen escalates as before: all 20 older screens, then the first-read rule.
    let (outcome, asked) = read_with(&stored, &[], unmatched(), (true, 3, 2));
    assert!(
        outcome.starts_with("ok") && asked == 21,
        "{outcome} {asked}"
    );
    // Nor when the stored messages are past the resync time: retried until confirmed.
    let old = "2025-12-31T20:00:00+09:00";
    let (outcome, asked) = read_seen(&stored, &[], unmatched(), (false, 0, 0), old);
    assert!(
        outcome.contains("最新位置未确认") && asked == 0,
        "{outcome}"
    );
    let (outcome, _) = read_seen(&stored, &[], unmatched(), (false, 3, 0), old);
    assert!(outcome.contains("最新位置未确认"), "{outcome}");
    let (outcome, _) = read_seen(&stored, &[], unmatched(), (true, 0, 0), old);
    assert!(outcome.starts_with("ok"), "{outcome}");
    // About ten minutes on (six retries) it reads from the screen as it is, with an alert.
    let (outcome, asked) = read_with(&stored, &[], unmatched(), (false, 5, 2));
    assert!(
        outcome.contains("最新位置未确认") && asked == 0,
        "{outcome}"
    );
    // Whatever the group's error count.
    let (outcome, asked) = read_with(&stored, &[], unmatched(), (false, 6, 0));
    assert!(
        outcome.starts_with("ok") && outcome.ends_with("+alert") && asked == 15,
        "{outcome}"
    );
    let (outcome, asked) = read_with(&stored, &[], unmatched(), (false, 6, 2));
    assert!(
        outcome.starts_with("ok") && outcome.ends_with("+alert") && asked == 15,
        "{outcome}"
    );
    let (outcome, _) = read_seen(&stored, &[], unmatched(), (false, 6, 0), old);
    assert!(
        outcome.starts_with("ok") && outcome.ends_with("+alert"),
        "{outcome}"
    );
    assert!(
        !read_with(&stored, &[], unmatched(), (true, 3, 2))
            .0
            .ends_with("+alert")
    );
    // A label far ahead of now is an old one not yet redrawn as “昨天”: no evidence.
    let mut stale_label = unmatched();
    stale_label.insert(0, message("center", "", "23:50"));
    let (outcome, asked) = read(stale_label, false, 0);
    assert!(
        outcome.contains("最新位置未确认") && asked == 0,
        "{outcome}"
    );
    // Not confirmed but showing the read position: read normally.
    let shown = vec![
        message("center", "", "0:42"),
        message("right", "", STORED),
        message("left", "合成学生", "那这里要怎么改"),
    ];
    assert_eq!(read(shown, false, 0).0, "ok:1");
}
