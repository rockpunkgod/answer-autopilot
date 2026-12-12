//! Finish history lookups only while the same revision still needs the material.
use super::*;
use rusqlite::TransactionBehavior;

fn key(q: &Value) -> String {
    format!("context_attempts:{}", q["id"])
}

// This conditional write is the first change in a short transaction. OCR,
// scrolling and thumbnail IO must not hold the database writer lock.
fn advance(db: &Connection, q: &Value, retry: Option<f64>, replace_plan: bool) -> Result<bool> {
    Ok(db.execute(
        "UPDATE questions SET status=CASE WHEN ?1 THEN 'READY' ELSE 'NEEDS_CONTEXT' END,
           context_searched=?1, next_try_at=?2,
           context_plan=CASE WHEN ?3 THEN NULL ELSE context_plan END,
           plan=CASE WHEN ?3 THEN NULL ELSE plan END
         WHERE id=?4 AND group_name=?5 AND student=?6 AND status='NEEDS_CONTEXT'
           AND updated_at IS ?7 AND next_try_at=?8
           AND NOT EXISTS(SELECT 1 FROM kv WHERE key='review:'||questions.id)",
        params![
            retry.is_none(),
            retry.unwrap_or(0.),
            replace_plan,
            q["id"].as_i64(),
            s(q, "group_name"),
            s(q, "student"),
            q["updated_at"].as_f64(),
            q["next_try_at"].as_f64().unwrap_or(0.)
        ],
    )? == 1)
}

pub(super) fn complete(
    db: &mut Connection,
    q: &Value,
    found: &[Bubble],
    material: &mut impl Material,
    cache: &Path,
    stop: &AtomicBool,
) -> Result<bool> {
    let mut prepared = Vec::with_capacity(found.len());
    for (i, m) in found.iter().enumerate() {
        cancelled(stop)?;
        prepared.push(if m.kind == "image" {
            material.photo(db, i)?
        } else if truthy(&m.extra["file"]) {
            (
                documents::message_text(&m.extra["file"], cache, epoch()),
                None,
            )
        } else {
            (m.text.clone(), None)
        });
    }
    cancelled(stop)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !advance(&tx, q, None, true)? {
        return Ok(false);
    }
    let group = s(q, "group_name");
    let student = s(q, "student");
    let id = q["id"].as_i64();
    let at = now();
    let mut thumbs = Vec::new();
    for (i, (m, (text, path))) in found.iter().zip(prepared).enumerate() {
        tx.execute(
            "INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,image_path,role,question_id,seen_at)
             VALUES(?,'left',?,?,?,?,?,'context',?,?)",
            params![group,student,m.kind,m.fingerprint,text,path,id,at],
        )?;
        if m.kind == "image" {
            thumbs.push((i, tx.last_insert_rowid()));
        }
    }
    tx.execute("DELETE FROM kv WHERE key=?", [key(q)])?;
    let pictures = thumbs.len();
    let (level, text) = if found.is_empty() {
        (
            "WARN",
            format!("{group}：往前没找到 {student} 这道题的题面，将请学生补发"),
        )
    } else {
        (
            "INFO",
            format!(
                "{group}：往前为 {student} 找到 {pictures} 张图片、{} 条文字，补进题面",
                found.len() - pictures
            ),
        )
    };
    notice(&tx, group, id, &at, level, &text)?;
    cancelled(stop)?;
    tx.commit()?;
    for (i, mid) in thumbs {
        material.save_thumb(i, mid);
    }
    Ok(true)
}

pub(super) fn failed(db: &mut Connection, q: &Value, e: &Error, when: f64) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let key = key(q);
    let old = ledger::kv(&tx, &key)?
        .filter(|v| v.is_object() && v["revision"] == q["updated_at"])
        .unwrap_or_default();
    // An unavailable client never yielded a searchable page. Do not ask the
    // student to repeat the question after two consecutive failed captures.
    let unavailable = match e {
        Error::Viewport(_) => true,
        Error::Navigation(code) => matches!(
            code.as_str(),
            "WECOM_NOT_RUNNING"
                | "WECOM_NOT_RESPONDING"
                | "WECOM_REPAINT_FAILED"
                | "WECOM_WINDOW_TOO_SMALL"
                | "CAPTURE_PIXELS_UNAVAILABLE"
                | "CAPTURE_BLANK"
                | "PRINTWINDOW_FAILED"
                | "CHAT_SCROLL_UNAVAILABLE"
        ),
        Error::Database(_) => true,
        _ => false,
    };
    let misses = old["misses"].as_u64().unwrap_or(0) + u64::from(!unavailable);
    let waits = if unavailable {
        old["waits"].as_u64().unwrap_or(0) + 1
    } else {
        0
    };
    let delay = schedule::retry_delay(waits).min(60.);
    let retry = (misses < 2).then_some(when + delay);
    if !advance(&tx, q, retry, false)? {
        return Ok(());
    }
    if retry.is_some() {
        put(
            &tx,
            &key,
            &json!({"revision":q["updated_at"], "misses":misses, "waits":waits}),
        )?;
    } else {
        tx.execute("DELETE FROM kv WHERE key=?", [key])?;
    }
    let group = s(q, "group_name");
    let text = if unavailable {
        format!("{group}：暂时无法补查聊天记录，{delay} 秒后再读，保留原工单（{e}）")
    } else {
        format!("{group}：往前找题面失败（第 {misses} 次）：{e}")
    };
    notice(&tx, group, q["id"].as_i64(), &now(), "WARN", &text)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    const GROUP: &str = "fixture";
    fn fixture() -> (tempfile::TempDir, Store, Settings) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("context.db")).unwrap();
        let mut st = Settings::load(dir.path());
        st.values["groups"] = json!([GROUP, "another"]);
        st.values["test_mode"] = json!(false);
        store.connection().execute_batch(
            "INSERT INTO groups(name, enabled) VALUES('fixture',1), ('another',1);
             INSERT INTO questions(id,group_name,student,status,ack_state,updated_at,plan,context_plan)
               VALUES(1,'fixture','甲','NEEDS_CONTEXT','SENT',123,'plan','context');"
        ).unwrap();
        (dir, store, st)
    }

    fn row(db: &Connection) -> Value {
        rows(db, "SELECT * FROM questions WHERE id=1", [])
            .unwrap()
            .remove(0)
    }

    #[derive(Default)]
    struct Photos {
        change: &'static str,
        fail_second: bool,
        saved: Vec<(usize, i64)>,
    }
    impl Material for Photos {
        fn photo(&mut self, db: &Connection, i: usize) -> Result<(String, Option<String>)> {
            assert!(db.is_autocommit(), "OCR must not block other writers");
            if i == 1 {
                if !self.change.is_empty() {
                    let other = Connection::open(db.path().unwrap()).unwrap();
                    other.execute_batch(self.change).unwrap();
                }
                if self.fail_second {
                    return Err(Error::Input("second image".into()));
                }
            }
            Ok((format!("question {i}"), Some(format!("offline-{i}.png"))))
        }
        fn save_thumb(&mut self, index: usize, id: i64) {
            self.saved.push((index, id));
        }
        fn teacher_ack(&mut self, _: &str) -> Option<bool> {
            None
        }
    }

    fn found() -> Vec<Bubble> {
        wrap(
            (0..2)
                .map(|i| ChatMessage {
                    side: "left",
                    sender: "甲".into(),
                    kind: "image",
                    text: String::new(),
                    fingerprint: format!("synthetic-{i}"),
                    bounds: [10, 20, 30, 40],
                    thumb: None,
                    cut: false,
                    sender_cut: false,
                    extra: Value::Null,
                })
                .collect(),
            0,
        )
    }

    fn count(db: &Connection) -> i64 {
        db.query_row(
            "SELECT count(*) FROM messages WHERE role='context'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn fs_read_092_context_batch_checks_revision_and_commits_all_or_none() {
        let stop = AtomicBool::new(false);
        let found = found();
        for (change, status) in [
            ("UPDATE questions SET status='SKIPPED'", "SKIPPED"),
            ("UPDATE questions SET status='HUMAN'", "HUMAN"),
            (
                "UPDATE questions SET status='COLLECTING',updated_at=124",
                "COLLECTING",
            ),
            ("UPDATE questions SET updated_at=124", "NEEDS_CONTEXT"),
            ("INSERT INTO kv VALUES ('review:1','[1]')", "NEEDS_CONTEXT"),
        ] {
            let (dir, mut store, _) = fixture();
            let db = store.connection_mut();
            let q = row(db);
            let mut photos = Photos {
                change,
                ..Default::default()
            };
            assert!(!complete(db, &q, &found, &mut photos, dir.path(), &stop).unwrap());
            failed(db, &q, &Error::Input("obsolete".into()), 200.).unwrap();
            let current = row(db);
            assert_eq!(current["status"], status);
            assert_eq!(current["ack_state"], "SENT");
            assert_eq!(current["context_searched"], 0);
            assert_eq!(current["plan"], "plan");
            assert!(ledger::kv(db, &key(&q)).unwrap().is_none());
            assert_eq!(count(db), 0);
            assert!(photos.saved.is_empty());
        }
        let (dir, mut store, _) = fixture();
        let db = store.connection_mut();
        let q = row(db);
        let mut photos = Photos {
            fail_second: true,
            ..Default::default()
        };
        assert!(complete(db, &q, &found, &mut photos, dir.path(), &stop).is_err());
        assert_eq!(count(db), 0);
        photos.fail_second = false;
        db.execute_batch("CREATE TRIGGER fail_second BEFORE INSERT ON messages WHEN NEW.fingerprint='synthetic-1'
            BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
        assert!(complete(db, &q, &found, &mut photos, dir.path(), &stop).is_err());
        assert_eq!(count(db), 0);
        assert_eq!(row(db), q);
        assert!(photos.saved.is_empty());
        db.execute_batch("DROP TRIGGER fail_second;").unwrap();
        assert!(complete(db, &q, &found, &mut photos, dir.path(), &stop).unwrap());
        assert!(!complete(db, &q, &found, &mut photos, dir.path(), &stop).unwrap());
        assert_eq!(photos.saved, [(0, 1), (1, 2)]);
        assert_eq!(count(db), 2);
        let current = row(db);
        assert_eq!(current["status"], "READY");
        assert_eq!(current["ack_state"], "SENT");
        assert_eq!(current["context_searched"], 1);
        assert!(current["plan"].is_null() && current["context_plan"].is_null());
    }

    #[test]
    fn fs_read_093_missing_window_defers_only_affected_context_without_spending_searches() {
        let (dir, mut store, st) = fixture();
        let db = store.connection_mut();
        let mut reader = Reader::default();
        let jobs = |r: &mut Reader, db: &Connection, at: f64| {
            r.ready(db, &st, at)
                .unwrap()
                .into_iter()
                .filter(|j| j.kind == "context")
                .map(|j| j.question["id"].as_i64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(jobs(&mut reader, db, 100.), [1]);
        let missing = Error::Navigation("WECOM_NOT_RUNNING".into());
        let original = row(db);
        failed(db, &original, &missing, 100.).unwrap();
        assert!(jobs(&mut reader, db, 109.).is_empty());
        assert_eq!(jobs(&mut reader, db, 110.), [1]);
        failed(db, &original, &missing, 110.).unwrap();
        assert_eq!(row(db)["next_try_at"], 110.);
        db.execute("INSERT INTO questions(id,group_name,student,status) VALUES(2,'another','乙','NEEDS_CONTEXT')",[]).unwrap();
        let second = row(db);
        failed(db, &second, &missing, 110.).unwrap();
        assert_eq!(jobs(&mut reader, db, 129.), [2]);
        assert_eq!(jobs(&mut reader, db, 130.), [1]);
        db.execute("INSERT INTO kv VALUES('review:1','[1]')", [])
            .unwrap();
        assert_eq!(jobs(&mut reader, db, 130.), [2]);
        db.execute("DELETE FROM kv WHERE key='review:1'", [])
            .unwrap();
        let q = row(db);
        assert_eq!(q["status"], "NEEDS_CONTEXT");
        assert_eq!(q["context_searched"], 0);
        assert_eq!(q["ack_state"], "SENT");
        assert!(
            complete(
                db,
                &q,
                &found(),
                &mut Photos::default(),
                dir.path(),
                &AtomicBool::new(false)
            )
            .unwrap()
        );
        assert_eq!(count(db), 2);
        assert!(ledger::kv(db, &key(&q)).unwrap().is_none());

        db.execute(
            "UPDATE questions SET status='NEEDS_CONTEXT',context_searched=0 WHERE id=1",
            [],
        )
        .unwrap();
        for (time, e) in [
            (150., Error::Viewport("画面重绘后仍损坏".into())),
            (160., Error::Viewport("WECOM_REPAINT_FAILED".into())),
            (180., Error::Viewport("CHAT_SCROLL_UNAVAILABLE".into())),
            (220., Error::Navigation("WECOM_REPAINT_FAILED".into())),
        ] {
            failed(db, &row(db), &e, time).unwrap();
            let current = row(db);
            assert_eq!(current["status"], "NEEDS_CONTEXT");
            assert_eq!(current["context_searched"], 0);
        }
        let genuine = Error::Navigation("history lookup failed".into());
        failed(db, &row(db), &genuine, 280.).unwrap();
        db.execute(
            "UPDATE questions SET updated_at=124,next_try_at=0 WHERE id=1",
            [],
        )
        .unwrap();
        failed(db, &row(db), &genuine, 290.).unwrap();
        assert_eq!(row(db)["status"], "NEEDS_CONTEXT");
        failed(db, &row(db), &genuine, 300.).unwrap();
        assert_eq!(row(db)["status"], "READY");
        assert_eq!(row(db)["context_searched"], 1);
        assert_eq!(row(db)["ack_state"], "SENT");
    }
}
