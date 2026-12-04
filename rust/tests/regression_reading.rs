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
