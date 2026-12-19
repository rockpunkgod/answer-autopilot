//! Finish history lookups only while the same revision still needs the material.
use super::*;
use rusqlite::TransactionBehavior;

fn key(q: &Value) -> String {
    format!("context_attempts:{}", q["id"])
}

fn previous(db: &Connection, q: &Value) -> Result<Value> {
    Ok(ledger::kv(db, &key(q))?
        .filter(|v| v.is_object() && v["revision"] == q["updated_at"])
        .unwrap_or_default())
}

// Only touch the retry from this lookup revision. A running worker knows
// the shift. At startup only deadlines beyond one whole delay are invalid.
pub(super) fn bound_retries(
    db: &Connection,
    group: &str,
    now: f64,
    observed: f64,
    shift: f64,
    active: Option<&Value>,
) -> Result<()> {
    for q in rows(
        db,
        "SELECT id,group_name,student,updated_at,next_try_at FROM questions
         WHERE status='NEEDS_CONTEXT' AND context_searched=0 AND group_name=? AND next_try_at>?",
        params![group, now],
    )? {
        if active.is_some_and(|a| a["id"] == q["id"] && a["updated_at"] == q["updated_at"]) {
            continue;
        }
        if let Some(waits) = previous(db, &q)?["waits"].as_u64() {
            let delay = schedule::retry_delay(waits).min(60.);
            if let Some(due) = q["next_try_at"]
                .as_f64()
                .filter(|&t| shift < 0. || t > observed + delay)
            {
                let corrected = (due + shift).min(observed + delay).max(0.);
                advance(db, &q, Some(corrected), false)?;
            }
        }
    }
    Ok(())
}

pub(super) struct Step {
    pub turn: usize,
    pub notches: i32,
    end_of_turn: bool,
}

impl Step {
    // Search one full turn past the first photo, including every substep
    // of a split turn. The result slice accumulates all earlier photos.
    pub fn done(&self, after: &mut bool, found: &[Bubble]) -> bool {
        if !self.end_of_turn || !found.iter().any(|m| m.kind == "image") {
            return false;
        }
        std::mem::replace(after, true)
    }
}

// Split just the interrupted turn. Replacing all fifteen turns with single
// notches would make a previously visible fourth-page attachment unreachable.
pub(super) fn steps(db: &Connection, q: &Value) -> Result<Vec<Step>> {
    let prior = previous(db, q)?;
    let split = prior["split"].as_u64();
    let gap = db
        .query_row(
            "SELECT last_error FROM groups WHERE name=?",
            [s(q, "group_name")],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let step = match prior["step"].as_i64() {
        Some(5) => 5,
        Some(1) => 1,
        _ if gap.as_deref() == Some(history::GAP) => 1,
        _ => 5,
    };
    let mut plan = Vec::with_capacity(20);
    plan.push(Step {
        turn: 0,
        notches: 0,
        end_of_turn: true,
    });
    for turn in 1..=15 {
        let count = if Some(turn as u64) == split { step } else { 1 };
        for part in 1..=count {
            plan.push(Step {
                turn,
                notches: step / count,
                end_of_turn: part == count,
            });
        }
    }
    Ok(plan)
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

/// Nothing new to plan with. Planned again from the same words, "there are still two" once turned
/// from two exercises into two blanks of the one explained before (ticket 916).
fn keep_plan(tx: &rusqlite::Transaction<'_>, q: &Value) -> Result<()> {
    // A file that was still downloading is read when the ticket is planned: plan it again.
    let files = tx
        .prepare("SELECT text FROM messages WHERE question_id=?")?
        .query_map([q["id"].as_i64()], |r| r.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if files.iter().flatten().any(|text| documents::unresolved(text).is_some()) {
        return Ok(());
    }
    if let Ok(plan) = serde_json::from_str::<Value>(s(q, "plan"))
        && let Ok(mut context) = serde_json::from_str::<Value>(s(q, "context_plan"))
        && plan.as_array().is_some_and(|tasks| !tasks.is_empty())
        && context.is_object()
    {
        context["question_text_missing"] = true.into();
        tx.execute(
            "UPDATE questions SET status='CLASSIFIED',plan=?,context_plan=? WHERE id=?",
            params![s(q, "plan"), context.to_string(), q["id"].as_i64()],
        )?;
    }
    Ok(())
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
    if found.is_empty() {
        keep_plan(&tx, q)?;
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

pub(super) enum Failure {
    Unavailable,
    Disconnected(usize, i32),
    Material,
}

// Only actual searches consume a try. An unconfirmed window, title or
// bottom of the chat cannot establish that material was missing.
pub(super) fn failed(db: &mut Connection, q: &Value, e: &Error, when: f64) -> Result<()> {
    record_failure(db, q, e, when, Failure::Unavailable)
}

pub(super) fn record_failure(
    db: &mut Connection,
    q: &Value,
    e: &Error,
    when: f64,
    reason: Failure,
) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let key = key(q);
    let old = previous(&tx, q)?;
    let unavailable = matches!(reason, Failure::Unavailable);
    let (split, step) = match reason {
        Failure::Disconnected(index, step) => (Some(index as u64), Some(step as i64)),
        _ => (old["split"].as_u64(), old["step"].as_i64()),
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
            &json!({"revision":q["updated_at"], "misses":misses, "waits":waits, "split":split, "step":step}),
        )?;
    } else {
        tx.execute("DELETE FROM kv WHERE key=?", [key])?;
        keep_plan(&tx, q)?;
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

    fn sizes(db: &Connection, q: &Value) -> Vec<i32> {
        steps(db, q)
            .unwrap()
            .iter()
            .skip(1)
            .map(|s| s.notches)
            .collect()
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

    /// Ticket 916 was planned right, and wrong after a search that found nothing.
    #[test]
    fn fs_read_167_a_search_without_result_keeps_the_plan() {
        let stop = AtomicBool::new(false);
        let plan = json!([{"type":"完形填空","targets":"41-55","images":[2]}]).to_string();
        for (stored, nothing, status) in [(plan.as_str(), true, "CLASSIFIED"), (plan.as_str(), false, "READY"), ("[]", true, "READY")] {
            let (dir, mut store, _) = fixture();
            let db = store.connection_mut();
            db.execute("UPDATE questions SET plan=?,context_plan=?", params![stored, r#"{"scope":"remaining_batch","catalog_ids":[7,8]}"#]).unwrap();
            let q = row(db);
            let found = if nothing { vec![] } else { found() };
            assert!(complete(db, &q, &found, &mut Photos::default(), dir.path(), &stop).unwrap());
            let now = row(db);
            assert_eq!((&now["status"], &now["context_searched"], &now["ack_state"]), (&json!(status), &json!(1), &json!("SENT")));
            if status == "CLASSIFIED" {
                assert_eq!(now["plan"], plan);
                let context: Value = serde_json::from_str(s(&now, "context_plan")).unwrap();
                assert_eq!(context, json!({"scope":"remaining_batch","catalog_ids":[7,8],"question_text_missing":true}));
            } else {
                assert!(now["plan"].is_null() && now["context_plan"].is_null());
            }
        }
        // A file still downloading then is read by now: the ticket is planned again with it.
        let (dir, mut store, _) = fixture();
        let db = store.connection_mut();
        db.execute("UPDATE questions SET plan=?,context_plan='{}'", [&plan]).unwrap();
        let q = row(db);
        db.execute(
            "INSERT INTO messages(group_name,kind,role,question_id,text) VALUES('合成群','text','student',?,'（学生发来了文件《月考.docx》，21 KB，程序没拿到文件内容）')",
            [q["id"].as_i64()],
        ).unwrap();
        assert!(complete(db, &q, &[], &mut Photos::default(), dir.path(), &stop).unwrap());
        assert_eq!(row(db)["status"], "READY");
        // Nor is it made again where the search failed twice.
        let (_dir, mut store, _) = fixture();
        let db = store.connection_mut();
        db.execute("UPDATE questions SET plan=?,context_plan='{}'", [&plan]).unwrap();
        for _ in 0..2 {
            record_failure(db, &row(db), &Error::Input("合成读取错误".into()), 100., Failure::Material).unwrap();
        }
        let now = row(db);
        assert_eq!((&now["status"], &now["plan"]), (&json!("CLASSIFIED"), &json!(plan)));
        assert_eq!(now["context_plan"], json!({"question_text_missing":true}).to_string());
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
    fn fs_read_104_clock_restart_bounds_context_retry_without_reopening_the_ticket() {
        let (_dir, mut store, st) = fixture();
        let db = store.connection_mut();
        let mut reader = Reader::default();
        let error = Error::Navigation("WECOM_NOT_RUNNING".into());
        failed(db, &row(db), &error, 10_000.).unwrap();
        let pending = |r: &mut Reader, when| {
            r.ready(db, &st, when)
                .unwrap()
                .iter()
                .any(|j| j.kind == "context")
        };
        assert!(!pending(&mut reader, 6404.));
        assert!(!pending(&mut reader, 6413.99));
        assert!(pending(&mut reader, 6414.));
        let q = row(db);
        assert_eq!(q["status"], "NEEDS_CONTEXT");
        assert_eq!(q["ack_state"], "SENT");
        assert_eq!(q["plan"], "plan");
        assert_eq!(q["context_plan"], "context");
        assert_eq!(previous(db, &q).unwrap()["waits"], 1);
    }

    #[test]
    fn fs_read_108_clock_never_releases_unrelated_or_reviewed_context() {
        for case in [
            "revision",
            "review",
            "closed",
            "mode",
            "untracked",
            "answered",
            "restarted",
        ] {
            let (_dir, mut store, mut st) = fixture();
            let db = store.connection_mut();
            let error = Error::Navigation("WECOM_NOT_RUNNING".into());
            for index in 0..5 {
                failed(db, &row(db), &error, 10_000. + 100. * index as f64).unwrap();
            }
            match case {
                "revision" => {
                    db.execute("UPDATE questions SET updated_at=124", [])
                        .unwrap();
                }
                "review" => put(db, "review:1", &json!(true)).unwrap(),
                "closed" => {
                    db.execute("UPDATE groups SET enabled=0", []).unwrap();
                }
                "mode" => {
                    st.values["test_mode"] = json!(true);
                    st.values["test_group"] = json!("another");
                }
                "untracked" => {
                    db.execute("DELETE FROM kv WHERE key='context_attempts:1'", [])
                        .unwrap();
                }
                "answered" => {
                    db.execute("UPDATE questions SET status='ANSWERED'", [])
                        .unwrap();
                }
                _ => (),
            }
            let mut before = row(db);
            assert_eq!(before["next_try_at"], 10_460.);
            let jobs = |when| {
                Reader::default()
                    .ready(db, &st, when)
                    .unwrap()
                    .into_iter()
                    .filter(|j| j.kind == "context")
                    .count()
            };
            assert_eq!(jobs(6800.), 0, "{case}");
            assert_eq!(jobs(6859.9), 0, "{case}");
            if case == "restarted" {
                assert_eq!(jobs(6860.), 1);
                before["next_try_at"] = json!(6860.);
            }
            assert_eq!(row(db), before, "{case}");
        }
    }

    #[test]
    fn fs_read_110_clock_preserves_context_wait_across_isolation_and_rollback() {
        for (isolated, after) in [
            (true, 6459.),
            (false, 6459.),
            (true, 10_029.),
            (false, 10_029.),
        ] {
            let (_dir, mut store, mut st) = fixture();
            let db = store.connection_mut();
            let mut reader = Reader::default();
            let error = Error::Navigation("WECOM_NOT_RUNNING".into());
            for i in 0..5 {
                failed(db, &row(db), &error, 9600. + i as f64 * 100.).unwrap();
            }
            let base = std::time::Instant::now();
            reader
                .scheduling
                .sync_clock(db, &st, 10_000., base)
                .unwrap();
            st.values["test_mode"] = json!(isolated);
            reader
                .scheduling
                .sync_clock(db, &st, after, base + std::time::Duration::from_secs(59))
                .unwrap();
            if isolated {
                assert_eq!(row(db)["next_try_at"], 10_060.);
            }
            st.values["test_mode"] = json!(false);
            let mut pending = |when| {
                reader
                    .ready(db, &st, when)
                    .unwrap()
                    .iter()
                    .any(|j| j.kind == "context")
            };
            assert!(!pending(after + 0.9));
            assert!(pending(after + 1.));
            assert_eq!(row(db)["next_try_at"], after + 1.);
        }
    }

    #[test]
    fn fs_read_111_active_lookup_keeps_its_revision_until_the_new_retry_is_written() {
        let (_dir, mut store, st) = fixture();
        let db = store.connection_mut();
        let mut reader = Reader::default();
        let error = Error::Navigation("WECOM_NOT_RUNNING".into());
        failed(db, &row(db), &error, 9990.).unwrap();
        let original = row(db);
        let tick = std::time::Instant::now();
        reader
            .scheduling
            .sync_clock(db, &st, 10_000., tick)
            .unwrap();
        let after = tick + std::time::Duration::from_secs(5);
        reader
            .scheduling
            .sync_before_result(db, &st, 6405., after, Some(&original))
            .unwrap();
        assert_eq!(row(db), original);
        failed(db, &original, &error, 6405.).unwrap();
        assert_eq!(row(db)["next_try_at"], 6425.);
        assert_eq!(previous(db, &row(db)).unwrap()["waits"], 2);
        assert!(
            !reader
                .ready(db, &st, 6424.9)
                .unwrap()
                .iter()
                .any(|j| j.kind == "context")
        );
        assert!(
            reader
                .ready(db, &st, 6425.)
                .unwrap()
                .iter()
                .any(|j| j.kind == "context")
        );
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
            (
                150.,
                Error::Viewport(crate::cursor::navigation::REPAINT_RETRY.into()),
            ),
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
        record_failure(db, &row(db), &genuine, 280., Failure::Material).unwrap();
        db.execute(
            "UPDATE questions SET updated_at=124,next_try_at=0 WHERE id=1",
            [],
        )
        .unwrap();
        record_failure(db, &row(db), &genuine, 290., Failure::Material).unwrap();
        assert_eq!(row(db)["status"], "NEEDS_CONTEXT");
        record_failure(db, &row(db), &genuine, 300., Failure::Material).unwrap();
        assert_eq!(row(db)["status"], "READY");
        assert_eq!(row(db)["context_searched"], 1);
        assert_eq!(row(db)["ack_state"], "SENT");
    }

    #[test]
    fn fs_read_097_disconnected_history_retries_with_shorter_step_then_finishes() {
        let (_dir, mut store, _) = fixture();
        let db = store.connection_mut();
        let first = row(db);
        assert_eq!(sizes(db, &first), [5; 15]);
        let gap = Error::Viewport("CHAT_PAGE_DISCONTINUITY".into());
        record_failure(db, &first, &gap, 100., Failure::Disconnected(1, 5)).unwrap();
        let second = row(db);
        assert_eq!(second["status"], "NEEDS_CONTEXT");
        assert_eq!(second["next_try_at"], 110.);
        assert_eq!(sizes(db, &second)[..5], [1; 5]);
        let mut revised = second.clone();
        revised["updated_at"] = json!(124.);
        assert_eq!(sizes(db, &revised), [5; 15]);
        record_failure(db, &second, &gap, 110., Failure::Disconnected(1, 5)).unwrap();
        let done = row(db);
        assert_eq!(done["status"], "READY");
        assert_eq!(done["ack_state"], "SENT");
        assert_eq!(done["context_searched"], 1);
        assert!(ledger::kv(db, &key(&first)).unwrap().is_none());
    }

    #[test]
    fn fs_read_098_context_preserves_search_budget_before_title_and_bottom_confirmation() {
        let (_dir, mut store, _) = fixture();
        let db = store.connection_mut();
        for (time, error) in [
            (
                100.,
                Error::Viewport("打开空白会话页后目标群标题未确认".into()),
            ),
            (
                110.,
                Error::Viewport("最新位置未确认，保留已读位置等待重试".into()),
            ),
            (130., Error::Navigation("会话名称无法确认".into())),
            (170., Error::Navigation("搜索框内没有确认目标群名".into())),
        ] {
            failed(db, &row(db), &error, time).unwrap();
            let current = row(db);
            assert_eq!(current["status"], "NEEDS_CONTEXT");
            assert_eq!(current["context_searched"], 0);
            assert_eq!(previous(db, &current).unwrap()["misses"], 0);
        }
    }

    #[test]
    fn fs_read_099_context_retries_the_broken_turn_without_losing_prior_reach() {
        let (_dir, mut store, _) = fixture();
        let db = store.connection_mut();
        let first = row(db);
        let gap = Error::Viewport(crate::cursor::navigation::PAGE_GAP.into());
        record_failure(db, &first, &gap, 100., Failure::Disconnected(5, 5)).unwrap();
        let interrupted = row(db);
        db.execute(
            "UPDATE groups SET last_error=? WHERE name=?",
            params![history::GAP, GROUP],
        )
        .unwrap();
        failed(
            db,
            &interrupted,
            &Error::Navigation("WECOM_NOT_RUNNING".into()),
            110.,
        )
        .unwrap();
        let retry = row(db);
        let plan = sizes(db, &retry);
        assert_eq!(plan[..4], [5; 4]);
        assert_eq!(plan[4..9], [1; 5]);
        assert_eq!(plan[9..], [5; 10]);
        let mut offsets = vec![];
        let mut offset = 0;
        for step in &plan {
            offset += step;
            offsets.push(offset);
        }
        assert!(offsets.contains(&20));
        assert_eq!(offset, 75);
        assert_eq!(previous(db, &retry).unwrap()["misses"], 1);
        assert_eq!(retry["ack_state"], "SENT");
    }

    #[test]
    fn fs_read_100_context_reads_second_photo_before_ending_split_turn() {
        let (_dir, mut store, _) = fixture();
        let db = store.connection_mut();
        let gap = Error::Viewport(crate::cursor::navigation::PAGE_GAP.into());
        record_failure(db, &row(db), &gap, 100., Failure::Disconnected(5, 5)).unwrap();
        let photos = found();
        for (first, second, expected) in [(20, 23, 25), (21, 30, 30), (0, 5, 5)] {
            let mut after = false;
            let mut seen = Vec::new();
            let mut at = 0;
            for step in steps(db, &row(db)).unwrap() {
                at += step.notches;
                if at == first {
                    seen.push(photos[0].clone());
                }
                if at == second {
                    seen.push(photos[1].clone());
                }
                if step.done(&mut after, &seen) {
                    break;
                }
            }
            assert_eq!(seen.len(), 2);
            assert_eq!(at, expected);
        }
    }
}
