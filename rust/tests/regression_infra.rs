use answer_autopilot::{
    balance::HttpBalance,
    config::Settings,
    history_api::ApiError,
    overview::Runtime,
    service::{
        keeper::{Actions, Dependency, Keeper},
        mail,
    },
    store::Store,
    workbench_router::{
        Host, HostOperation, Workbench,
        http::{self, LocalRequest},
        lan,
    },
};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{collections::VecDeque, fs, io};

struct MockKeeperActions {
    probes: VecDeque<String>,
    terminated: Vec<String>,
    launched: Vec<String>,
    fail_launch: bool,
}

impl Actions for MockKeeperActions {
    fn check(&mut self, _: &Dependency) -> String {
        self.probes.pop_front().unwrap_or_else(|| "ok".into())
    }
    fn learn(&mut self, _: &Dependency, _: &Connection, _: f64) -> Result<(), String> {
        Ok(())
    }
    fn terminate_hung(&mut self, d: &Dependency) -> Result<(), String> {
        self.terminated.push(d.name.to_owned());
        Ok(())
    }
    fn launch(
        &mut self,
        d: &Dependency,
        _: &Settings,
        _: &Connection,
    ) -> Result<(String, u32), String> {
        self.launched.push(d.name.to_owned());
        if self.fail_launch {
            return Err("simulated launch failure".into());
        }
        Ok(("mock-launch".into(), 4242))
    }
}

struct MockHost;
impl Host for MockHost {
    fn execute(
        &mut self,
        _: HostOperation,
        _: &Settings,
        _: &Connection,
        _: &Value,
    ) -> Result<Value, ApiError> {
        Ok(json!({"ok": true}))
    }
    fn frame(&mut self, _: &Settings, _: Option<&str>) -> Result<Vec<u8>, ApiError> {
        Ok(vec![])
    }
    fn fetch_balance(&mut self, _: &str) -> Result<HttpBalance, String> {
        Ok(HttpBalance {
            status: 200,
            data: br#"{"is_available":true,"balance_infos":[]}"#.to_vec(),
        })
    }
}

#[test]
fn fs_infra_001_keeper_restarts_down_and_three_strike_hung_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut cfg = Settings::load(dir.path());
    cfg.values["keep_services"] = json!(true);
    cfg.values["zyb_enabled"] = json!(false);
    cfg.values["local_intent_enabled"] = json!(true);
    cfg.values["local_model_url"] = json!("http://127.0.0.1:11434");

    let mut keeper = Keeper::default();
    let mut actions = MockKeeperActions {
        probes: VecDeque::from([
            "ok".into(),
            "hung".into(),
            "hung".into(),
            "hung".into(),
            "ok".into(),
        ]),
        terminated: vec![],
        launched: vec![],
        fail_launch: false,
    };

    for step in 0..5 {
        keeper
            .tick(
                &cfg,
                store.connection(),
                1000.0 + step as f64 * 30.0,
                &mut actions,
            )
            .unwrap();
    }
    assert_eq!(actions.terminated, vec!["ollama"]);
    assert_eq!(actions.launched, vec!["ollama"]);
}

#[test]
fn fs_infra_002_mail_alerts_redact_student_pii_and_suppress_hourly_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut cfg = Settings::load(dir.path());
    cfg.values["groups"] = json!(["测试"]);
    cfg.values["mail_notice_enabled"] = json!(true);
    cfg.values["mail_address"] = json!("ops@example.com");
    cfg.values["mail_smtp_host"] = json!("smtp.example.com");
    cfg.values["mail_smtp_port"] = json!(465);
    fs::write(dir.path().join("mail.key"), "synthetic-app-password").unwrap();

    // Seed a synthetic student & ticket so Privacy::new collects the student name.
    store
        .connection()
        .execute(
            "INSERT INTO questions(id,group_name,student,status,created_at,updated_at) VALUES(55,'测试','张测试同学','FAILED','2026-12-01T10:00:00+09:00',1000.0)",
            [],
        )
        .unwrap();

    // First tick initializes cursor without mailing old events (use realistic epoch > 3600s).
    let base_epoch = 1_796_000_000.0;
    let mut sent = Vec::<(String, String)>::new();
    let mut deliver = |_: &Settings, subject: &str, body: &str| -> Result<(), String> {
        sent.push((subject.to_owned(), body.to_owned()));
        Ok(())
    };
    assert_eq!(
        mail::tick(
            &cfg,
            store.connection_mut(),
            base_epoch,
            &mut deliver,
            "test-build"
        )
        .unwrap(),
        0
    );

    // Insert two identical ERROR events with PII (student name, phone number, other group, quoted student text).
    for offset in [10, 15] {
        store
            .connection()
            .execute(
                "INSERT INTO events(at,level,text,question_id,group_name) VALUES(?,'ERROR',?,55,'测试')",
                rusqlite::params![
                    format!("2026-12-01T10:00:{offset:02}+09:00"),
                    "题目 #55 已标记失败：张测试同学（这是学生原话…）手机号13800138000 GROUP_NOT_FOUND:私人好友群"
                ],
            )
            .unwrap();
    }

    // Queue at base_epoch+20, settle & deliver after 30s at base_epoch+60.
    assert_eq!(
        mail::tick(
            &cfg,
            store.connection_mut(),
            base_epoch + 20.0,
            &mut deliver,
            "test-build"
        )
        .unwrap(),
        0
    );
    let delivered = mail::tick(
        &cfg,
        store.connection_mut(),
        base_epoch + 60.0,
        &mut deliver,
        "test-build",
    )
    .unwrap();
    assert_eq!(
        delivered, 1,
        "duplicate category+question within 1 hour must be suppressed"
    );
    assert_eq!(sent.len(), 1);
    let body = &sent[0].1;
    assert!(
        !body.contains("张测试同学"),
        "student name leaked into alert mail: {body}"
    );
    assert!(
        !body.contains("13800138000"),
        "phone number leaked into alert mail: {body}"
    );
    assert!(
        !body.contains("私人好友群"),
        "unconfigured chat title leaked: {body}"
    );
    assert!(
        !body.contains("这是学生原话"),
        "quoted student text leaked: {body}"
    );
    assert!(body.contains("某学生"));
}

#[test]
fn fs_infra_003_legacy_sqlite_migration_and_corrupt_config_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("autopilot.db");

    // Create a minimal legacy schema missing newer columns (quote, answer_messages, grading, events.question_id).
    {
        let raw = Connection::open(&db_path).unwrap();
        raw.execute_batch(
            "CREATE TABLE groups(name TEXT PRIMARY KEY, enabled INTEGER NOT NULL DEFAULT 0, initialized INTEGER NOT NULL DEFAULT 0, last_ok_at TEXT, last_error TEXT, error_count INTEGER NOT NULL DEFAULT 0, retry_at REAL NOT NULL DEFAULT 0);
             CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, group_name TEXT NOT NULL, side TEXT, sender TEXT, kind TEXT, fingerprint TEXT, text TEXT, image_path TEXT, role TEXT, question_id INTEGER, seen_at TEXT);
             CREATE TABLE questions(id INTEGER PRIMARY KEY AUTOINCREMENT, group_name TEXT NOT NULL, student TEXT NOT NULL, status TEXT NOT NULL, created_at TEXT, updated_at REAL, kind TEXT, targets TEXT, reason TEXT, answer TEXT, ack_state TEXT NOT NULL DEFAULT 'PENDING', attempts INTEGER NOT NULL DEFAULT 0, next_try_at REAL NOT NULL DEFAULT 0, last_error TEXT, sent_at TEXT, send_started_at TEXT);
             CREATE TABLE kv(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT, level TEXT, text TEXT);",
        )
        .unwrap();
    }

    // Store::open must automatically migrate missing columns & preserve WAL mode.
    let store = Store::open(&db_path).unwrap();
    let mode: String = store
        .connection()
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    store
        .connection()
        .execute(
            "INSERT INTO questions(group_name,student,status,answer_messages,grading) VALUES('测试','学生甲','SENT','[\"ok\"]','{}')",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO messages(group_name,side,sender,kind,text,quote) VALUES('测试','left','学生甲','text','hi','{}')",
            [],
        )
        .unwrap();

    // Corrupt config.json must fall back safely to built-in defaults instead of panicking.
    fs::write(dir.path().join("config.json"), "{broken json!!!").unwrap();
    let recovered = Settings::load(dir.path());
    assert_eq!(recovered.values["web_port"], 8770);
    assert_eq!(recovered.values["test_group"], "测试");
}

#[test]
fn fs_infra_004_workbench_local_api_and_lan_sensitive_route_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../helpdesk/autopilot");
    let mut app = Workbench::open(dir.path(), &bundle).unwrap();
    let health = json!({});
    let rt = Runtime {
        moment: DateTime::parse_from_rfc3339("2026-12-01T12:00:00+09:00")
            .unwrap()
            .with_timezone(&Utc),
        pid: 1234,
        started_at: "2026-12-01T11:00:00+09:00",
        worker_alive: true,
        worker_restarts: 0,
        health: &health,
    };
    let mut host = MockHost;

    // Local GET /api/overview succeeds with valid JSON.
    let req = LocalRequest {
        method: "GET",
        target: "/api/overview",
        port: 8770,
        headers: vec![("Host", "127.0.0.1:8770")],
    };
    let reply = http::dispatch(&mut app, &req, &mut io::empty(), &rt, &mut host).unwrap();
    assert_eq!(reply.status, 200);
    let body: Value = serde_json::from_slice(&reply.bytes).unwrap();
    assert_eq!(body["service"]["worker_alive"], true);

    // Non-local Host header must be rejected on local listener.
    let evil = LocalRequest {
        method: "GET",
        target: "/api/overview",
        port: 8770,
        headers: vec![("Host", "evil.example:8770")],
    };
    assert_eq!(
        http::dispatch(&mut app, &evil, &mut io::empty(), &rt, &mut host)
            .err()
            .unwrap()
            .status,
        403
    );

    // LAN client attempting sensitive routes (/api/key, /api/service/stop) is strictly blocked (403).
    for blocked in ["/api/key", "/api/service/stop", "/api/remote/pair-code"] {
        let lan_req = LocalRequest {
            method: "POST",
            target: blocked,
            port: 8771,
            headers: vec![("Host", "192.168.1.5:8771")],
        };
        let err = lan::dispatch(&mut app, &lan_req, &mut io::empty(), &rt, &mut host)
            .err()
            .unwrap();
        assert_eq!(err.status, 403, "expected 403 for LAN route {blocked}");
    }
}

#[test]
fn fs_infra_017_waiting_deadlines_and_manual_retry() {
    use answer_autopilot::overview::late_questions;

    let dir = tempfile::tempdir().unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    app.settings.values["duty_hours"] = json!("19:00-08:00");
    app.settings.values["duty_timezone"] = json!("Asia/Tokyo");
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    let rt = Runtime {
        moment: "2026-12-01T12:00:00+09:00".parse().unwrap(),
        pid: 1,
        started_at: "",
        worker_alive: true,
        worker_restarts: 0,
        health: &Value::Null,
    };
    let now = rt.moment.timestamp() as f64;
    for (id, state) in [(1, "COLLECTING"), (2, "READY"), (3, "FAILED")] {
        db.execute(
            "INSERT INTO questions(id,group_name,student,status,created_at)
             VALUES(?,'fixture','甲',?,'2026-12-01T08:00:00+09:00')",
            rusqlite::params![id, state],
        )
        .unwrap();
    }
    let retry = |app: &mut Workbench, id, rt: &Runtime| {
        app.post(
            "/api/question/action",
            &json!({"id":id,"action":"retry"}),
            &json!({"id":"local"}),
            rt,
            &mut MockHost,
        )
        .unwrap();
    };
    retry(&mut app, 3, &rt);
    assert_eq!(store.get("deadline_from:3").unwrap(), Some(json!(now)));
    let later = Runtime {
        moment: rt.moment + chrono::Duration::minutes(2),
        ..rt
    };
    retry(&mut app, 3, &later);
    assert_eq!(store.get("deadline_from:3").unwrap(), Some(json!(now)));

    let late = |time| late_questions(db, &app.settings, time).unwrap();
    assert!(late(now).is_empty());
    for (minutes, expected) in [(16, "ack"), (61, "answer")] {
        let alerts = late(now + f64::from(minutes * 60));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0]["id"], 3);
        assert_eq!(alerts[0]["kind"], expected);
        assert_eq!(alerts[0]["minutes"], minutes);
    }

    #[cfg(all(windows, feature = "native-ocr"))]
    {
        let mut monitor = Store::open(&dir.path().join("autopilot.db")).unwrap();
        for minutes in [0, 16, 61] {
            answer_autopilot::cursor::kernel::watch_deadlines(
                monitor.connection_mut(),
                &app.settings,
                now + f64::from(minutes * 60),
            )
            .unwrap();
        }
        let mut query = db
            .prepare(
                "SELECT question_id,level FROM events WHERE level IN ('WARN','ERROR') ORDER BY id",
            )
            .unwrap();
        let recorded = query
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(recorded, [(3, "WARN".into()), (3, "ERROR".into())]);
    }
}

#[test]
fn fs_delivery_018_edit_frozen() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../helpdesk/autopilot");
    let mut app = Workbench::open(dir.path(), &bundle).unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    app.settings.values["reply_prefix"] = json!("＠{name} ");
    app.settings.values["max_message_chars"] = json!(500);
    let health = json!({});
    let rt = Runtime {
        moment: DateTime::parse_from_rfc3339("2026-12-01T12:00:00+09:00")
            .unwrap()
            .with_timezone(&Utc),
        pid: 1234,
        started_at: "2026-12-01T11:00:00+09:00",
        worker_alive: true,
        worker_restarts: 0,
        health: &health,
    };
    let mut host = MockHost;
    // The old duplicate address must remain byte-for-byte fixed, for a sent message
    // or a prepared draft. Visual senders have no prefix, including in edited replies.
    for (student, first_body, frozen, done, phase) in [
        (
            "学生甲",
            "＠学生甲 先看骨架。",
            "＠学生甲 ＠学生甲 先看骨架。",
            1,
            None,
        ),
        (
            "学生乙",
            "学生乙，先看骨架。",
            "＠学生乙 学生乙，先看骨架。",
            0,
            Some("prepared"),
        ),
        (
            "学生丙",
            "＠学生丙 先看骨架。",
            "＠学生丙 先看骨架。",
            1,
            None,
        ),
        (
            "wx-visual-0123456789abcdef0123456789abcdef",
            "先看骨架。",
            "先看骨架。",
            1,
            None,
        ),
        (
            "学生丁",
            "【范文开始】\n学生丁，Dear Amy\n【范文结束】",
            "＠学生丁 学生丁，Dear Amy",
            1,
            None,
        ),
    ] {
        db.execute(
            "INSERT INTO questions(group_name,student,status,answer,answer_messages,sent_segments) VALUES('组一',?,'SENDING',?,?,?)",
            rusqlite::params![student, format!("{first_body}\n旧的后段。"), json!([frozen,"旧的后段。"]).to_string(), done],
        ).unwrap();
        let id = db.last_insert_rowid();
        let key = format!("delivery_pending:{id}");
        let pending = phase.map(|phase| {
            let body = json!({"kind":"answer","index":0,"phase":phase,"text":frozen});
            db.execute(
                "INSERT INTO kv(key,value) VALUES(?,?)",
                rusqlite::params![key, body.to_string()],
            )
            .unwrap();
            body
        });
        let mut save = |answer: String| {
            app.post(
                "/api/question/action",
                &json!({"id":id,"action":"save_answer","answer":answer}),
                &json!({"id":"local"}),
                &rt,
                &mut host,
            )
        };
        let row = || {
            db.query_row(
                "SELECT answer_messages,sent_segments,status FROM questions WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap()
        };
        // Changing any fixed text remains forbidden under either formatting policy.
        let before = row();
        assert_eq!(
            save("误改首段。\n新的后段。".into()).err().unwrap().status,
            400
        );
        assert_eq!(row(), before);
        assert_eq!(
            save(format!("{first_body}\n新的后段。")).unwrap().status,
            200
        );
        let after = row();
        assert_eq!(
            serde_json::from_str::<Value>(&after.0).unwrap(),
            json!([frozen, "新的后段。"])
        );
        assert_eq!(after.1, done);
        assert_eq!(after.2, "SENDING");
        if let Some(pending) = pending {
            let actual: String = db
                .query_row("SELECT value FROM kv WHERE key=?", [&key], |r| r.get(0))
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(&actual).unwrap(), pending);
            // A prepared draft mismatching its frozen segment cannot be changed.
            let mut wrong = pending.clone();
            wrong["text"] = json!("不符的待发草稿。");
            db.execute(
                "UPDATE kv SET value=? WHERE key=?",
                rusqlite::params![wrong.to_string(), key],
            )
            .unwrap();
            assert_eq!(
                save(format!("{first_body}\n再次修改后段。"))
                    .err()
                    .unwrap()
                    .status,
                400
            );
            assert_eq!(row(), after);
        }
    }
}
