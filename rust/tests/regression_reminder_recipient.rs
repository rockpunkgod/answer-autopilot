use answer_autopilot::{
    config::Settings,
    cursor::{delivery, read_anchor::Changes, reader_data, reader_roles::TeacherMemory},
    store::Store,
};
use rusqlite::{Connection, params};
use serde_json::json;
use std::path::Path;

struct NoMaterial;
impl reader_data::Material for NoMaterial {
    fn photo(&mut self, _: &Connection, _: usize) -> delivery::Result<(String, Option<String>)> {
        unreachable!()
    }
    fn save_thumb(&mut self, _: usize, _: i64) {
        unreachable!()
    }
    fn teacher_ack(&mut self, _: &str) -> Option<bool> {
        unreachable!()
    }
}

#[test]
fn fs_ticket_011_reminder_respects_visible_name_and_conflicting_quote() {
    let at = "2026-01-01T12:00:00+09:00";
    let group = "合成班级";
    let home = tempfile::tempdir().unwrap();
    let st = Settings::load(home.path());
    for (cut, known_short, quote, reply_body, expected) in [
        (false, true, None, "", true),
        (false, false, None, "", true),
        (true, true, None, "", false),
        (false, true, Some("甲乙"), "＠甲丙乙 选B", false),
        (false, true, Some("甲丙乙"), "＠甲丙乙 选B", true),
        (false, true, Some("甲乙"), "＠甲丙乙 收到", false),
        (false, true, Some("甲丙乙"), "＠甲乙 收到", false),
        (false, true, Some("第三人"), "＠甲丙乙 选B", false),
        // OCR can use the same C0 separators in teacher replies as in reminders.
        (false, true, None, "＠甲丙乙\x1e选B", true),
        (false, true, None, "＠甲乙\x1e收到", true),
        (false, true, None, "＠甲乙\x1e收到\x1e", true),
        (false, true, None, "＠甲乙\x1e选B", false),
        (false, true, Some("甲乙"), "＠甲丙乙\x1e收到", false),
    ] {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        store.put("senders:截名组", &json!(["赵同学"])).unwrap();
        assert_eq!(
            answer_autopilot::cursor::reader_roles::canonical(
                store.connection(),
                "截名组",
                "赵同",
                true
            )
            .unwrap(),
            "赵同学"
        );
        for (i, name) in ["甲乙", "甲丙乙", "第三人"].iter().enumerate() {
            let id = i as i64 + 1;
            let body = format!("请讲解第 {id} 题");
            store.connection().execute("INSERT INTO questions(id,group_name,student,status,reason,updated_at) VALUES(?,?,?,'IGNORED','致谢或结束',100)",params![id,group,name]).unwrap();
            store.connection().execute("INSERT INTO messages(group_name,sender,side,role,kind,text,seen_at,question_id) VALUES(?,?,'left','student','text',?,?,?)",params![group,name,body,at,id]).unwrap();
        }
        store
            .put(
                &format!("senders:{group}"),
                &if known_short {
                    json!(["甲乙", "甲丙乙"])
                } else {
                    json!(["甲丙乙"])
                },
            )
            .unwrap();
        if let Some(target) = quote {
            let index = ["甲乙", "甲丙乙", "第三人"]
                .iter()
                .position(|name| name == &target)
                .unwrap()
                + 1;
            let reply = json!({"sender":target,"text":format!("请讲解第 {index} 题")});
            store.connection().execute("INSERT INTO messages(group_name,side,role,kind,text,seen_at,quote) VALUES(?,'right','human','text',?,?,?)",params![group,reply_body,at,reply.to_string()]).unwrap();
        } else if !reply_body.is_empty() {
            store.connection().execute("INSERT INTO messages(group_name,side,role,kind,text,seen_at) VALUES(?,'right','human','text',?,?)",params![group,reply_body,at]).unwrap();
        }
        let reminder = json!({"side":"left","kind":"text","text":"＠甲老师","sender":"甲乙","sender_cut":cut,"fingerprint":"甲老师"});
        reader_data::ingest(
            store.connection_mut(),
            &mut TeacherMemory::default(),
            &st,
            group,
            &[reminder],
            false,
            at,
            120.,
            &mut NoMaterial,
            &mut Changes::default(),
        )
        .unwrap();
        let status = |id: i64| {
            store
                .connection()
                .query_row("SELECT status FROM questions WHERE id=?", [id], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap()
        };
        assert_eq!(
            status(1) == "READY",
            expected,
            "cut={cut} known={known_short} quote={quote:?} reply={reply_body:?}"
        );
        assert_eq!(status(2), "IGNORED");
        if cut {
            let role: String = store
                .connection()
                .query_row(
                    "SELECT role FROM messages ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(role, "unattributed");
        }
    }
}

#[test]
fn fs_ticket_023_reminder_does_not_skip_quoted_latest_source() {
    let at = "2026-01-01T12:00:00+09:00";
    let prior = "2026-01-01T11:59:00+09:00";
    let group = "合成班级";
    let student = "学生甲";
    let home = tempfile::tempdir().unwrap();
    let st = Settings::load(home.path());
    for quoted in [false, true] {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        store.connection().execute("INSERT INTO questions(id,group_name,student,status,reason,updated_at) VALUES(1,?,?,'IGNORED','致谢或结束',100)", params![group,student]).unwrap();
        store.connection().execute("INSERT INTO messages(group_name,sender,side,role,kind,text,seen_at,question_id) VALUES(?,?,'left','student','text','请讲解第18题',?,1)",params![group,student,prior]).unwrap();
        let source_quote =
            quoted.then(|| json!({"sender":"老师","text":"第21题的另一处讲解"}).to_string());
        store.connection().execute("INSERT INTO messages(group_name,sender,side,role,kind,text,seen_at,question_id,quote) VALUES(?,?,'left','student','text','＠甲老师',?,1,?)",params![group,student,prior,source_quote]).unwrap();
        let reminder = json!({"side":"left","kind":"text","text":"＠甲老师","sender":student,"fingerprint":"甲老师"});
        reader_data::ingest(
            store.connection_mut(),
            &mut TeacherMemory::default(),
            &st,
            group,
            &[reminder],
            false,
            at,
            120.,
            &mut NoMaterial,
            &mut Changes::default(),
        )
        .unwrap();
        let status: String = store
            .connection()
            .query_row("SELECT status FROM questions WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(status, if quoted { "IGNORED" } else { "READY" });
        let count: i64 = store.connection().query_row(
            "SELECT COUNT(*) FROM questions",
            [],
            |r| r.get(0),
        ).unwrap();
        assert_eq!(count, if quoted { 2 } else { 1 });
    }
}
