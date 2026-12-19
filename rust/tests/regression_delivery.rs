use answer_autopilot::{
    cursor::{
        delivery::{self, Composer, Error, Found, Settings as DeliverySettings, WindowDelivery},
        journal::{self, Recovery},
        ledger::{self, Receipt},
        queue,
    },
    store::Store,
};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::VecDeque;

struct MockWindow {
    now: f64,
    iso: String,
    paused: bool,
    views: VecDeque<Result<Composer, Error>>,
    recovered: VecDeque<Option<bool>>,
    replace_on_read: Option<(std::path::PathBuf, i64, Value)>,
    find: Found,
    before: Value,
    fail_on: Option<&'static str>,
    withdraw_on_type: Option<(std::path::PathBuf, i64)>,
    withdraw_on_inspect: Option<(usize, std::path::PathBuf, i64)>,
    inspections: Vec<bool>,
    editor: Vec<u16>,
    edit_on_inspect: Option<usize>,
    unreadable_draft: bool,
    missing_digest: bool,
    button_stuck: bool,
    send_on_inspect: Option<usize>,
    erasures: Vec<usize>,
    typed: Vec<String>,
    sent_clicks: usize,
    /// The window was resized, so the picture of the same draft is another one.
    resized: bool,
    /// The screen reads the draft with another punctuation mark.
    misread: bool,
    /// How many clicks on "send" find the window resized.
    resizes: usize,
    /// Readbacks so far, and the one right after which someone presses Enter on the draft.
    readbacks: usize,
    send_after_readback: Option<usize>,
}

impl MockWindow {
    fn new(now: f64) -> Self {
        Self {
            now,
            iso: "2026-12-01T10:10:00+09:00".into(),
            paused: false,
            views: VecDeque::new(),
            recovered: VecDeque::new(),
            replace_on_read: None,
            find: Found {
                receipt: None,
                after_anchor: false,
            },
            before: json!({"version": 4, "tail": [], "observed_edge": {}, "confirmed_edge": ""}),
            fail_on: None,
            withdraw_on_type: None,
            withdraw_on_inspect: None,
            inspections: vec![],
            editor: vec![],
            edit_on_inspect: None,
            unreadable_draft: false,
            missing_digest: false,
            button_stuck: false,
            send_on_inspect: None,
            erasures: vec![],
            typed: vec![],
            sent_clicks: 0,
            resized: false,
            misread: false,
            resizes: 0,
            readbacks: 0,
            send_after_readback: None,
        }
    }
}

impl WindowDelivery for MockWindow {
    fn now(&self) -> f64 {
        self.now
    }
    fn now_iso(&self) -> String {
        self.iso.clone()
    }
    fn paused(&self) -> bool {
        self.paused
    }
    fn read_boundary(
        &mut self,
        _: &str,
        _: &str,
        _: &rusqlite::Connection,
    ) -> delivery::Result<Value> {
        Ok(self.before.clone())
    }
    fn recover(&mut self, _: &str, _: &str, _: &Value) -> delivery::Result<Option<bool>> {
        if let Some((path, q, next)) = self.replace_on_read.take() {
            Store::open(&path)
                .unwrap()
                .put(&journal::pending_key(q), &next)
                .unwrap();
        }
        self.readbacks += 1;
        if self.send_after_readback == Some(self.readbacks) {
            self.editor.clear();
        }
        Ok(self.recovered.pop_front().flatten())
    }
    fn find_sent(&mut self, _: &str, _: &str, _: &rusqlite::Connection) -> delivery::Result<Found> {
        Ok(Found {
            receipt: self.find.receipt,
            after_anchor: self.find.after_anchor,
        })
    }
    fn inspect(&mut self, _: &str, open_group: bool) -> delivery::Result<Composer> {
        self.inspections.push(open_group);
        if self.edit_on_inspect == Some(self.inspections.len()) {
            self.editor.extend("老师草稿".encode_utf16());
        }
        if self.send_on_inspect == Some(self.inspections.len()) {
            // A teacher pressed Enter on the draft.
            self.editor.clear();
        }
        if let Some((at, path, q)) = &self.withdraw_on_inspect
            && *at == self.inspections.len()
        {
            Store::open(path)
                .unwrap()
                .connection()
                .execute("UPDATE questions SET status='SKIPPED' WHERE id=?", [q])
                .unwrap();
        }
        self.views.pop_front().unwrap_or(Ok(Composer {
            blank: self.editor.is_empty() || self.button_stuck,
            enabled: !self.editor.is_empty() && !self.button_stuck,
        }))
    }
    fn draft_digest(&self) -> Option<String> {
        (!self.missing_digest && !self.editor.is_empty())
            .then(|| format!("{:?}{}", self.editor, self.resized))
    }
    fn draft_text_matches(&self, body: &str) -> bool {
        !self.unreadable_draft
            && !self.misread
            && self.editor.iter().copied().eq(body.encode_utf16())
    }
    fn draft_present(&self) -> Option<bool> {
        Some(!self.editor.is_empty())
    }
    fn focus_draft_end(&mut self, body: &str) -> delivery::Result<bool> {
        self.focus_editor()?;
        if self.fail_on == Some("pause_after_focus") {
            self.paused = true;
        }
        Ok(self.draft_text_matches(body))
    }
    fn draft_is_ours(&self, body: &str) -> bool {
        // The screen reads a comma of ours as a full stop: ours, but not word for word.
        let seen = String::from_utf16_lossy(&self.editor).replace('。', "，");
        !self.unreadable_draft
            && seen
                == body
                    .replace("\r\n", "\n")
                    .replace('\n', "\u{2028}")
                    .replace('。', "，")
    }
    fn focus_own_draft_end(&mut self, body: &str) -> delivery::Result<bool> {
        self.focus_editor()?;
        Ok(self.draft_is_ours(body))
    }
    fn focus_editor(&mut self) -> delivery::Result<()> {
        if self.fail_on == Some("input") {
            return Err(Error::Input("synthetic input error".into()));
        }
        if self.fail_on == Some("focus") {
            return Err(Error::Navigation("focus failed".into()));
        }
        Ok(())
    }
    fn type_text(&mut self, body: &str) -> delivery::Result<()> {
        self.typed.push(body.to_owned());
        self.editor.extend(
            body.replace("\r\n", "\n")
                .replace('\n', "\u{2028}")
                .encode_utf16(),
        );
        if let Some((db_path, qid)) = self.withdraw_on_type.take() {
            let other = Store::open(&db_path).unwrap();
            other
                .connection()
                .execute("UPDATE questions SET status='SKIPPED' WHERE id=?", [qid])
                .unwrap();
        }
        if self.fail_on == Some("type") {
            return Err(Error::Navigation("type interrupted".into()));
        }
        Ok(())
    }
    fn erase_typed(&mut self, count: usize) -> delivery::Result<()> {
        self.erasures.push(count);
        if self.fail_on != Some("erase") {
            self.editor
                .truncate(self.editor.len().saturating_sub(count));
        }
        Ok(())
    }
    fn click_send(&mut self) -> delivery::Result<()> {
        if self.resizes > 0 {
            self.resizes -= 1;
            self.resized = true;
            return Err(Error::Navigation("WECOM_WINDOW_RESIZED：合成".into()));
        }
        self.sent_clicks += 1;
        if self.fail_on == Some("click_send") {
            return Err(Error::Navigation("crash right after click_send".into()));
        }
        self.editor.clear();
        Ok(())
    }
    fn wait(&mut self, ms: u64) {
        self.now += ms as f64 / 1000.0;
    }
}

fn cfg() -> DeliverySettings<'static> {
    DeliverySettings {
        limit: 1500,
        reply_prefix: "＠{name} ",
        ack_text: "收到，老师马上看～",
        answer_delay: 300.0,
        segment_interval: 10.0,
    }
}

fn seed_answered(
    store: &Store,
    group: &str,
    student: &str,
    status: &str,
    ack_state: &str,
    answer: &str,
) -> i64 {
    store
        .connection()
        .execute(
            "INSERT INTO questions(group_name,student,status,created_at,updated_at,answer,ack_state,ack_at,sent_segments) VALUES(?,?,?,'2026-12-01T10:00:00+09:00',1000.0,?,?,1000.0,0)",
            params![group, student, status, answer, ack_state],
        )
        .unwrap();
    store.connection().last_insert_rowid()
}

fn recovered_status(store: &Store, q: i64) -> (String, i64) {
    store
        .connection()
        .query_row(
            "SELECT status,sent_segments FROM questions WHERE id=?",
            [q],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

#[test]
fn fs_delivery_036_legacy_answer_without_revision_sends_and_finishes_once() {
    for complete in [false, true] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let (group, body) = ("测试", "合成讲解。");
        let q = seed_answered(
            &store,
            group,
            "学生甲",
            if complete { "SENDING" } else { "ANSWERED" },
            "SENT",
            body,
        );
        store
            .connection()
            .execute(
                "UPDATE questions SET updated_at=NULL,sent_segments=? WHERE id=?",
                params![complete, q],
            )
            .unwrap();
        let mut ui = MockWindow::new(2000.);
        ui.recovered.push_back(Some(true));
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
        assert_eq!(recovered_status(&store, q), ("SENT".to_owned(), 1));
        ui.now += 30.;
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
        assert_eq!(ui.sent_clicks, usize::from(!complete));
        assert!(store.get(&journal::pending_key(q)).unwrap().is_none());
    }
}

#[test]
fn fs_delivery_037_unknown_legacy_answer_keeps_one_timeout_across_restarts() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("legacy.db");
    let (group, body) = ("测试", "合成结尾。");
    let q = {
        let store = Store::open(&db).unwrap();
        seed_answered(&store, group, "学生甲", "SENDING", "SENT", body)
    };
    for at in [2000., 2599., 2600.] {
        let mut store = Store::open(&db).unwrap();
        let mut ui = MockWindow::new(at);
        ui.recovered.extend([None, Some(true)]);
        let result = delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None);
        if at < 2600. {
            assert!(result.is_err());
            assert_eq!(ui.sent_clicks, 0);
        } else {
            result.unwrap();
            assert_eq!(ui.sent_clicks, 1);
            assert_eq!(recovered_status(&store, q), ("SENT".to_owned(), 1));
            assert!(store.get(&journal::pending_key(q)).unwrap().is_none());
        }
    }
}

#[test]
fn fs_delivery_038_legacy_absence_must_be_consecutive_and_twenty_seconds_apart() {
    for confirmed in [false, true] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let group = "测试";
        let q = seed_answered(&store, group, "学生甲", "SENDING", "SENT", "合成结尾。");
        for (at, seen) in [
            (2000., Some(false)),
            (2019., Some(false)),
            (2021., None),
            (2022., Some(false)),
            (2041., Some(false)),
            (2042., Some(confirmed)),
        ] {
            let mut ui = MockWindow::new(at);
            ui.recovered.extend([None, Some(true)]);
            ui.find.receipt = seen;
            let result = delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None);
            if at < 2042. {
                assert_eq!(ui.sent_clicks, 0);
                assert!(result.is_err());
                assert_eq!(recovered_status(&store, q), ("SENDING".to_owned(), 0));
            } else {
                result.unwrap();
                assert_eq!(ui.sent_clicks, usize::from(!confirmed));
                assert_eq!(recovered_status(&store, q), ("SENT".to_owned(), 1));
                assert_eq!(
                    ledger::recent(store.connection(), group, 10).unwrap().len(),
                    1
                );
            }
        }
    }
}

#[test]
fn fs_delivery_039_invalid_pending_clock_repairs_once_including_acknowledgements() {
    for (kind, result) in [("answer", Recovery::Retry), ("ack", Recovery::SkipAck)] {
        for stamp in [Value::Null, json!(0), json!("x"), json!(9999999.)] {
            let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
            let q = seed_answered(
                &store,
                "测试",
                "学生甲",
                if kind == "ack" { "ANSWERED" } else { "SENDING" },
                if kind == "ack" { "DUE" } else { "SENT" },
                "合成内容。",
            );
            let key = journal::pending_key(q);
            store.put(&key,&json!({"kind":kind,"index":0,"phase":"submitting","at":stamp,"absent_at":1999.})).unwrap();
            for now in [2000., 2599., 2600.] {
                let old = store.get(&key).unwrap().unwrap();
                let got =
                    journal::settle(store.connection_mut(), q, &old, None, false, now).unwrap();
                if now < 2600. {
                    assert_eq!(got, Recovery::Wait);
                    let new = store.get(&key).unwrap().unwrap();
                    assert_eq!(new["at"], 2000.);
                    assert!(new.get("absent_at").is_none());
                } else {
                    assert_eq!(got, result);
                    assert!(store.get(&key).unwrap().is_none());
                }
            }
        }
    }
}

#[test]
fn fs_delivery_040_status_prefilter_keeps_only_eligible_receipts_and_answers() {
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let mut groups = Vec::new();
    let mut expected = std::collections::BTreeMap::new();
    for status in [
        "COLLECTING",
        "READY",
        "CLASSIFYING",
        "CLASSIFIED",
        "NEEDS_CONTEXT",
        "ANSWERING",
        "ANSWERED",
        "SENDING",
        "SENT",
        "SKIPPED",
        "HUMAN",
        "IGNORED",
        "FAILED",
    ] {
        for ack in ["PENDING", "SENT", "DUE", "FAILED", "SKIPPED"] {
            let group = format!("合成{}", groups.len());
            seed_answered(&store, &group, "学生甲", status, ack, "合成段落。");
            if status == "SENDING" || status == "ANSWERED" && ack != "DUE" {
                expected.insert(group.clone(), "answer");
            } else if ack == "DUE"
                && matches!(
                    status,
                    "READY"
                        | "CLASSIFYING"
                        | "CLASSIFIED"
                        | "NEEDS_CONTEXT"
                        | "ANSWERING"
                        | "ANSWERED"
                )
            {
                expected.insert(group.clone(), "ack");
            }
            groups.push(group);
        }
    }
    for summary in [true, false] {
        let jobs = queue::jobs(store.connection(), &groups, 2000., 300., summary).unwrap();
        assert_eq!(jobs.len(), expected.len());
        for group in &groups {
            let one = queue::jobs(
                store.connection(),
                std::slice::from_ref(group),
                2000.,
                300.,
                summary,
            )
            .unwrap();
            assert_eq!(jobs.get(group), one.get(group));
            assert_eq!(
                jobs.get(group).and_then(|j| j["kind"].as_str()),
                expected.get(group).copied()
            );
        }
    }
}

#[test]
fn fs_delivery_041_legacy_repeated_paragraph_needs_independent_evidence() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let (group, body) = (
        "测试",
        "这一段为测试而写的合成文字用于验证连续两段正文完全相同的情况。",
    );
    let q = seed_answered(&store, group, "学生甲", "SENDING", "SENT", body);
    store
        .connection()
        .execute(
            "UPDATE questions SET answer_messages=?,sent_segments=2 WHERE id=?",
            params![json!(["第一段。", body, body]).to_string(), q],
        )
        .unwrap();
    for at in [2000., 2599., 2600.] {
        let mut ui = MockWindow::new(at);
        // A global text search can only attest to the previous paragraph.
        ui.find.receipt = Some(true);
        ui.recovered.push_back(Some(true));
        let result = delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None);
        if at < 2600. {
            assert!(result.is_err());
            assert_eq!(recovered_status(&store, q), ("SENDING".into(), 2));
            assert!(
                ledger::recent(store.connection(), group, 10)
                    .unwrap()
                    .is_empty()
            );
        } else {
            result.unwrap();
            assert_eq!(ui.sent_clicks, 1);
            assert_eq!(recovered_status(&store, q), ("SENT".into(), 3));
        }
    }
}

#[test]
fn fs_delivery_042_supplement_during_readback_stops_the_obsolete_answer() {
    for seen in [false, true] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let (group, body) = ("测试", "合成末段。");
        let q = seed_answered(&store, group, "学生甲", "SENDING", "SENT", body);
        let initial = json!({"kind":"answer","index":0,"text":body,"phase":"submitting","at":1900.,"absent_at":1970.});
        store.put(&journal::pending_key(q), &initial).unwrap();
        store.put(&format!("incomplete:{q}"), &json!(true)).unwrap();
        store
            .put(&format!("interrupt:{q}"), &json!({"at":1999.}))
            .unwrap();
        let mut ui = MockWindow::new(2000.);
        ui.recovered.extend([Some(seen), Some(true)]);
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
        assert_eq!(ui.sent_clicks, 0);
        assert_eq!(recovered_status(&store, q), ("COLLECTING".into(), 0));
        assert!(store.get(&journal::pending_key(q)).unwrap().is_none());
        assert!(store.get(&format!("interrupt:{q}")).unwrap().is_none());
        assert_eq!(
            store.get(&format!("delivered_before:{q}")).unwrap(),
            seen.then(|| json!(body))
        );
        assert_eq!(
            ledger::recent(store.connection(), group, 10).unwrap().len(),
            usize::from(seen)
        );
    }
}

#[test]
fn fs_delivery_043_positive_readback_cannot_consume_a_replaced_intent() {
    for kind in ["ack", "answer"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.db");
        let mut store = Store::open(&path).unwrap();
        let (group, body) = ("测试", "合成段。");
        let status = if kind == "ack" { "READY" } else { "SENDING" };
        let ack = if kind == "ack" { "DUE" } else { "SENT" };
        let q = seed_answered(&store, group, "学生甲", status, ack, body);
        let key = journal::pending_key(q);
        let initial = json!({"kind":kind,"index":0,"text":body,"phase":"submitting","at":1900.});
        store.put(&key, &initial).unwrap();
        let mut next = initial.clone();
        next["at"] = json!(1999.);
        let mut ui = MockWindow::new(2000.);
        ui.replace_on_read = Some((path, q, next.clone()));
        ui.recovered.push_back(Some(true));
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
        assert_eq!(ui.sent_clicks, 0);
        assert_eq!(store.get(&key).unwrap(), Some(next));
        assert_eq!(recovered_status(&store, q), (status.to_owned(), 0));
        let state: String = store
            .connection()
            .query_row("SELECT ack_state FROM questions WHERE id=?", [q], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(state, ack);
    }
}

#[test]
fn fs_delivery_044_short_legacy_paragraph_keeps_explicit_boundary_absence() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let group = "测试";
    let q = seed_answered(&store, group, "学生甲", "SENDING", "SENT", "短段。");
    for at in [2000., 2019., 2020.] {
        let mut ui = MockWindow::new(at);
        ui.recovered.extend([Some(false), Some(true)]);
        ui.find.receipt = None;
        let got = delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None);
        if at < 2020. {
            assert!(got.is_err());
            assert_eq!(ui.sent_clicks, 0);
        } else {
            got.unwrap();
            assert_eq!(ui.sent_clicks, 1);
            assert_eq!(recovered_status(&store, q), ("SENT".into(), 1));
        }
    }
}

#[test]
fn fs_delivery_045_older_unbounded_match_cannot_overrule_explicit_absence() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let q = seed_answered(
        &store,
        "测试",
        "学生甲",
        "SENDING",
        "SENT",
        "这段内容与另一张历史合成工单中的长讲解完全相同。",
    );
    let mut ui = MockWindow::new(2000.);
    ui.recovered.push_back(Some(false));
    ui.find.receipt = Some(true);
    assert!(delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).is_err());
    assert_eq!(recovered_status(&store, q), ("SENDING".into(), 0));
    assert_eq!(ui.sent_clicks, 0);
    assert_eq!(
        store.get(&journal::pending_key(q)).unwrap().unwrap()["absent_at"],
        2000.
    );
}

#[test]
fn fs_delivery_046_regenerated_answer_retires_a_stale_interruption() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let q = seed_answered(
        &store,
        "测试",
        "学生甲",
        "ANSWERED",
        "SENT",
        "重生成后的合成正文。",
    );
    let key = format!("interrupt:{q}");
    store.put(&key, &json!({"at":999.})).unwrap();
    let mut ui = MockWindow::new(2000.);
    ui.recovered.push_back(Some(true));
    delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).unwrap();
    assert_eq!(recovered_status(&store, q), ("SENT".into(), 1));
    assert_eq!(ui.sent_clicks, 1);
    assert!(store.get(&key).unwrap().is_none());
}

#[test]
fn fs_delivery_047_click_confirmed_after_replacement_keeps_receipt_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.db");
    let mut store = Store::open(&path).unwrap();
    let q = seed_answered(&store, "测试", "学生甲", "ANSWERED", "SENT", "合成讲解。");
    let mut ui = MockWindow::new(2000.);
    let next = json!({"kind":"answer","index":0,"phase":"prepared","text":"新稿。","at":2001.});
    ui.replace_on_read = Some((path, q, next.clone()));
    ui.recovered.push_back(Some(true));
    delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).unwrap();
    assert_eq!(ui.sent_clicks, 1);
    assert_eq!(store.get(&journal::pending_key(q)).unwrap(), Some(next));
    assert_eq!(recovered_status(&store, q), ("SENDING".into(), 0));
    let entries = ledger::recent(store.connection(), "测试", 10).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["text"], ui.typed[0]);
}

#[test]
fn fs_delivery_048_supplement_keeps_unverified_draft_and_releases_a_verified_old_draft() {
    for mode in [
        "verified",
        "changed",
        "unreadable",
        "missing_digest",
        "no_original_digest",
        "pausing",
        "unfocused",
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let body = "合成草稿。";
        let q = seed_answered(&store, "测试", "学生甲", "SENDING", "SENT", body);
        let mut ui = MockWindow::new(2000.);
        ui.editor = body.encode_utf16().collect();
        let key = journal::pending_key(q);
        let mut first = json!({"kind":"answer","index":0,"text":body,"phase":"prepared","composer_posted":true,"at":1900.,"draft_digest":ui.draft_digest()});
        if mode == "no_original_digest" {
            first.as_object_mut().unwrap().remove("draft_digest");
        }
        if mode == "pausing" {
            ui.fail_on = Some("pause_after_focus");
        }
        store.put(&key, &first).unwrap();
        store
            .put(&format!("interrupt:{q}"), &json!({"at":1999.}))
            .unwrap();
        if mode == "changed" {
            ui.editor.push(65);
        }
        ui.unreadable_draft = mode == "unreadable";
        ui.missing_digest = mode == "missing_digest";
        if mode == "unfocused" {
            ui.fail_on = Some("focus");
        }
        let before = ui.editor.clone();
        let result = delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None);
        // Stopped before the click, an attempt leaves no picture of its draft: the words tell.
        if matches!(mode, "verified" | "no_original_digest") {
            result.unwrap();
            assert_eq!(ui.erasures, [before.len()]);
            assert!(ui.editor.is_empty());
        } else {
            assert!(result.is_err());
            assert!(ui.erasures.is_empty());
            assert_eq!(ui.editor, before);
            assert_eq!(store.get(&key).unwrap(), Some(first));
            let n: i64 = store
                .connection()
                .query_row(
                    "SELECT count(*) FROM events WHERE level='WARN' AND question_id=?",
                    [q],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1);
            ui.paused = false;
            ui.editor.clear();
            ui.recovered.push_back(Some(true));
            delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).unwrap();
        }
        assert_eq!(ui.sent_clicks, 0);
        assert_eq!(recovered_status(&store, q), ("COLLECTING".into(), 0));
        assert!(store.get(&key).unwrap().is_none());
    }
}

#[test]
fn fs_delivery_025_resume_only_unchanged_draft_after_interrupted_click() {
    for case in ["unchanged", "changed", "late edit", "unreadable"] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let q = seed_answered(&store, "测试", "学生甲", "ANSWERED", "SENT", "合成讲解。");
        let mut ui = MockWindow::new(2000.0);
        ui.fail_on = Some("click_send");
        delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).unwrap_err();
        assert_eq!(ui.typed.len(), 1);
        assert!(!ui.editor.is_empty());
        ui.fail_on = None;
        ui.sent_clicks = 0;
        ui.now += 5.0;
        ui.recovered.extend([Some(false), Some(false), Some(true)]);
        delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).unwrap_err();
        assert_eq!(ui.sent_clicks, 0);
        if case == "changed" {
            ui.editor.extend("老师草稿".encode_utf16());
        }
        let mut previous = ui.editor.clone();
        if case == "late edit" {
            ui.edit_on_inspect = Some(ui.inspections.len() + 2);
            previous.extend("老师草稿".encode_utf16());
        }
        ui.unreadable_draft = case == "unreadable";
        ui.now += 21.0;
        let result = delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None);
        if case != "unchanged" {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("COMPOSER_DRAFT_PRESERVED")
            );
            assert_eq!(ui.editor, previous);
            assert_eq!(ui.sent_clicks, 0);
        } else {
            result.unwrap();
            assert_eq!(ui.sent_clicks, 1);
            assert!(store.get(&journal::pending_key(q)).unwrap().is_none());
        }
        assert_eq!(ui.typed.len(), 1);
        assert!(ui.erasures.is_empty());
    }
}

/// Ticket 903, 2026-12-19 18:38: the window was maximised while a segment was being sent. The
/// click missed the button; the draft stayed, its picture no longer matched and every retry
/// for forty minutes asked a teacher to clear it. Someone sent it by hand, and the next retry
/// typed the segment once more.
#[test]
fn fs_delivery_065_a_resized_window_neither_blocks_nor_doubles_a_segment() {
    let group = "合成练习群";
    let seed = || {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let q = seed_answered(
            &store,
            group,
            "学生甲",
            "ANSWERED",
            "SENT",
            "合成讲解第一句，第二句。",
        );
        (store, q)
    };
    let send = |store: &mut Store, ui: &mut MockWindow| {
        delivery::send_due(store.connection_mut(), ui, group, &cfg(), None)
            .map_err(|e| e.to_string())
    };

    // The click sees that the window changed and finds the button again.
    let (mut store, q) = seed();
    let mut ui = MockWindow::new(2000.0);
    ui.resizes = 2;
    ui.recovered.push_back(Some(true));
    send(&mut store, &mut ui).unwrap();
    assert_eq!(
        (ui.typed.len(), ui.sent_clicks, ui.erasures.len()),
        (1, 1, 0)
    );
    assert_eq!(recovered_status(&store, q), ("SENT".into(), 1));

    // It keeps changing: nothing is clicked, and the draft stays for the next attempt.
    let (mut store, q) = seed();
    let mut ui = MockWindow::new(2000.0);
    ui.resizes = 9;
    assert!(
        send(&mut store, &mut ui)
            .unwrap_err()
            .contains("WECOM_WINDOW_RESIZED")
    );
    assert_eq!((ui.sent_clicks, ui.editor.is_empty()), (0, false));
    assert_eq!(recovered_status(&store, q), ("SENDING".into(), 0));

    // Someone typing in the editor by then is not sent in our name.
    let (mut store, _) = seed();
    let mut ui = MockWindow::new(2000.0);
    ui.resizes = 1;
    ui.edit_on_inspect = Some(4);
    assert!(
        send(&mut store, &mut ui)
            .unwrap_err()
            .contains("WECOM_WINDOW_RESIZED")
    );
    assert_eq!((ui.sent_clicks, ui.erasures.len()), (0, 0));

    // A click that missed all the same. Absent from the group twice: the draft is recognised
    // although its picture changed and a comma reads differently, and taken back. The group is
    // read twice more before the segment is typed again: sent by hand just before the
    // Backspaces, it would have left the same empty editor.
    for (misread, by_hand) in [(false, false), (true, false), (true, true)] {
        let (mut store, q) = seed();
        let mut ui = MockWindow::new(2000.0);
        ui.fail_on = Some("click_send");
        send(&mut store, &mut ui).unwrap_err();
        (ui.fail_on, ui.sent_clicks, ui.resized, ui.misread) = (None, 0, true, misread);
        ui.now += 5.0;
        ui.recovered.extend([Some(false), Some(false)]);
        assert!(
            send(&mut store, &mut ui)
                .unwrap_err()
                .contains("发送结果待恢复")
        );
        ui.now += 21.0;
        assert!(
            send(&mut store, &mut ui)
                .unwrap_err()
                .contains("COMPOSER_DRAFT_CLEARED")
        );
        assert_eq!(ui.erasures, [ui.typed[0].encode_utf16().count()]);
        assert!(ui.editor.is_empty() && ui.typed.len() == 1);
        ui.now += 10.0;
        if by_hand {
            ui.recovered.push_back(Some(true));
            send(&mut store, &mut ui).unwrap();
            assert_eq!((ui.typed.len(), ui.sent_clicks), (1, 0));
        } else {
            ui.recovered.extend([Some(false), Some(false), Some(true)]);
            assert!(
                send(&mut store, &mut ui)
                    .unwrap_err()
                    .contains("发送结果待恢复")
            );
            assert_eq!(ui.typed.len(), 1);
            ui.now += 21.0;
            send(&mut store, &mut ui).unwrap();
            assert_eq!((ui.typed.len(), ui.sent_clicks), (2, 1), "{misread}");
        }
        assert_eq!(
            (ui.erasures.len(), recovered_status(&store, q)),
            (1, ("SENT".into(), 1))
        );
    }

    // Sent by hand in the seconds between the look at the editor and the attempt to send: the
    // attempt stops at the empty editor, and the group is still read from the boundary taken
    // while the draft was there.
    let (mut store, q) = seed();
    let key = journal::pending_key(q);
    let mut ui = MockWindow::new(2000.0);
    ui.fail_on = Some("click_send");
    send(&mut store, &mut ui).unwrap_err();
    (ui.fail_on, ui.sent_clicks, ui.resized, ui.unreadable_draft) = (None, 0, true, true);
    ui.now += 5.0;
    ui.recovered.extend([Some(false), Some(false), Some(false)]);
    send(&mut store, &mut ui).unwrap_err();
    ui.now += 21.0;
    assert!(
        send(&mut store, &mut ui)
            .unwrap_err()
            .contains("COMPOSER_DRAFT_PRESERVED")
    );
    let boundary = store.get(&key).unwrap().unwrap()["before"].clone();
    ui.before["confirmed_edge"] = "合成新边界".into();
    ui.send_on_inspect = Some(ui.inspections.len() + 2);
    ui.now += 40.0;
    assert!(
        send(&mut store, &mut ui)
            .unwrap_err()
            .contains("草稿已移出")
    );
    assert_eq!(store.get(&key).unwrap().unwrap()["before"], boundary);
    ui.now += 40.0;
    ui.recovered.push_back(Some(true));
    send(&mut store, &mut ui).unwrap();
    assert_eq!(
        (ui.typed.len(), ui.sent_clicks, recovered_status(&store, q)),
        (1, 0, ("SENT".into(), 1))
    );

    // The same seconds right after the group was found twice without the segment.
    let (mut store, q) = seed();
    let mut ui = MockWindow::new(2000.0);
    ui.fail_on = Some("click_send");
    send(&mut store, &mut ui).unwrap_err();
    (ui.fail_on, ui.sent_clicks, ui.resized) = (None, 0, true);
    let boundary = store.get(&journal::pending_key(q)).unwrap().unwrap()["before"].clone();
    ui.before["confirmed_edge"] = "合成新边界".into();
    ui.now += 5.0;
    ui.recovered.extend([Some(false), Some(false), Some(true)]);
    send(&mut store, &mut ui).unwrap_err();
    ui.now += 21.0;
    ui.send_on_inspect = Some(ui.inspections.len() + 2);
    assert!(
        send(&mut store, &mut ui)
            .unwrap_err()
            .contains("草稿已移出")
    );
    assert_eq!(
        store.get(&journal::pending_key(q)).unwrap().unwrap()["before"],
        boundary
    );
    ui.now += 10.0;
    send(&mut store, &mut ui).unwrap();
    assert_eq!(
        (ui.typed.len(), ui.sent_clicks, recovered_status(&store, q)),
        (1, 0, ("SENT".into(), 1))
    );

    // A click that missed, up to the second readback, which settles it as not sent.
    let missed = || {
        let (mut store, q) = seed();
        let mut ui = MockWindow::new(2000.0);
        ui.fail_on = Some("click_send");
        send(&mut store, &mut ui).unwrap_err();
        (ui.fail_on, ui.sent_clicks, ui.resized) = (None, 0, true);
        ui.now += 5.0;
        ui.recovered.extend([Some(false), Some(false)]);
        send(&mut store, &mut ui).unwrap_err();
        ui.now += 21.0;
        (store, q, ui)
    };
    // Sent by hand while that readback was still at work on its picture of the group.
    let (mut store, q, mut ui) = missed();
    ui.before["confirmed_edge"] = "合成新边界".into();
    ui.send_after_readback = Some(ui.readbacks + 1);
    assert!(
        send(&mut store, &mut ui)
            .unwrap_err()
            .contains("草稿已移出")
    );
    ui.now += 10.0;
    ui.recovered.push_back(Some(true));
    send(&mut store, &mut ui).unwrap();
    assert_eq!(
        (ui.typed.len(), ui.sent_clicks, recovered_status(&store, q)),
        (1, 0, ("SENT".into(), 1))
    );
    // The window fails at that very moment: the record of the draft is still there.
    let (mut store, q, mut ui) = missed();
    let record = store.get(&journal::pending_key(q)).unwrap();
    ui.views
        .push_back(Err(Error::Navigation("合成窗口错误".into())));
    assert!(
        send(&mut store, &mut ui)
            .unwrap_err()
            .contains("合成窗口错误")
    );
    assert!(record.is_some() && store.get(&journal::pending_key(q)).unwrap() == record);
    // With the button grey the draft is taken back, and never typed onto when it cannot be.
    for erased in [true, false] {
        let (mut store, _, mut ui) = missed();
        ui.button_stuck = true;
        ui.fail_on = (!erased).then_some("erase");
        let said = send(&mut store, &mut ui).unwrap_err();
        let expected = if erased {
            "COMPOSER_DRAFT_CLEARED"
        } else {
            "COMPOSER_DRAFT_PRESERVED"
        };
        assert!(said.contains(expected), "{said}");
        assert_eq!((ui.typed.len(), ui.sent_clicks), (1, 0));
    }
    // Nor onto a draft the screen does not recognise, at whichever step the button went grey.
    for settled in [false, true] {
        let (mut store, _, mut ui) = missed();
        if settled {
            // The attempt that gave up on it recorded what it looked like.
            ui.unreadable_draft = true;
            let said = send(&mut store, &mut ui).unwrap_err();
            assert!(said.contains("COMPOSER_DRAFT_PRESERVED"), "{said}");
        }
        ui.unreadable_draft = true;
        ui.button_stuck = true;
        for _ in 0..4 {
            ui.recovered.push_back(Some(false));
            let said = send(&mut store, &mut ui).map_err(|e| e.to_string());
            assert!(said.is_ok() || said.is_err_and(|e| !e.contains("NOT_READY")));
            ui.now += 25.0;
        }
        assert_eq!((ui.typed.len(), ui.sent_clicks), (1, 0), "{settled}");
        assert!(!ui.editor.is_empty());
    }
    // The student added something: the draft under the grey button goes as well.
    let (mut store, q, mut ui) = missed();
    ui.button_stuck = true;
    store
        .put(&format!("interrupt:{q}"), &json!({"at":2020.}))
        .unwrap();
    send(&mut store, &mut ui).unwrap();
    assert!(ui.editor.is_empty());
    assert_eq!(recovered_status(&store, q), ("COLLECTING".into(), 0));

    // The button went grey, so the editor passes for blank. Our text in it is taken back and
    // never typed onto; a stray mark the screen reads there does not hold the segment for good.
    for ours in [true, false] {
        let (mut store, q) = seed();
        let mut ui = MockWindow::new(2000.0);
        ui.fail_on = Some("click_send");
        send(&mut store, &mut ui).unwrap_err();
        (ui.fail_on, ui.sent_clicks, ui.resized, ui.unreadable_draft) = (None, 0, true, true);
        ui.now += 5.0;
        ui.recovered.extend([Some(false), Some(false)]);
        send(&mut store, &mut ui).unwrap_err();
        ui.now += 21.0;
        assert!(
            send(&mut store, &mut ui)
                .unwrap_err()
                .contains("COMPOSER_DRAFT_PRESERVED")
        );
        (ui.unreadable_draft, ui.button_stuck) = (false, true);
        if !ours {
            ui.editor = "，".encode_utf16().collect();
        }
        ui.now += 40.0;
        ui.recovered.extend([Some(false), Some(false)]);
        let said = send(&mut store, &mut ui).unwrap_err();
        if ours {
            // The mock reports a stuck button as blank, so emptiness shows in the text alone.
            assert!(said.contains("COMPOSER_DRAFT_CLEARED"), "{said}");
            assert!(ui.editor.is_empty() && ui.erasures.len() == 1);
        } else {
            assert!(said.contains("发送结果待恢复"), "{said}");
            assert!(ui.erasures.is_empty());
        }
        assert_eq!(
            (ui.typed.len(), ui.sent_clicks, recovered_status(&store, q)),
            (1, 0, ("SENDING".into(), 0))
        );
    }

    // The student added something while the draft was stuck: the draft goes, the answer is made
    // anew. Recorded as typed or not, whatever the picture says now.
    for posted in [true, false] {
        let (mut store, q) = seed();
        let body = "合成讲解第一句，第二句。";
        store
            .connection()
            .execute("UPDATE questions SET status='SENDING' WHERE id=?", [q])
            .unwrap();
        let mut ui = MockWindow::new(2000.0);
        ui.editor = body.encode_utf16().collect();
        let digest = if posted {
            "draft_digest"
        } else {
            "retry_draft"
        };
        store.put(&journal::pending_key(q), &json!({"kind":"answer","index":0,"text":body,"phase":"prepared","composer_posted":posted,"at":1900.,digest:"另一个尺寸"})).unwrap();
        store
            .put(&format!("interrupt:{q}"), &json!({"at":1999.}))
            .unwrap();
        ui.misread = true;
        send(&mut store, &mut ui).unwrap();
        assert!(ui.editor.is_empty() && ui.typed.is_empty(), "{posted}");
        assert_eq!(recovered_status(&store, q), ("COLLECTING".into(), 0));
        assert!(store.get(&journal::pending_key(q)).unwrap().is_none());
    }

    // An acknowledgment given up after ten minutes does not stay in the way of the answer.
    let (mut store, q) = seed();
    store
        .connection()
        .execute(
            "UPDATE questions SET ack_state='DUE',ack_at=NULL WHERE id=?",
            [q],
        )
        .unwrap();
    let mut ui = MockWindow::new(2000.0);
    ui.fail_on = Some("click_send");
    send(&mut store, &mut ui).unwrap_err();
    (ui.fail_on, ui.resized) = (None, true);
    assert!(!ui.editor.is_empty());
    ui.now += 700.0;
    send(&mut store, &mut ui).unwrap();
    assert!(ui.editor.is_empty() && ui.typed.len() == 1);

    // A teacher added words to the draft: it is theirs now and stays. Later it is gone from the
    // editor. Sent by hand, the segment counts as sent and is not typed again; deleted, it is
    // typed again, but only after the group was read twice.
    for by_hand in [true, false] {
        let (mut store, q) = seed();
        let mut ui = MockWindow::new(2000.0);
        ui.fail_on = Some("click_send");
        send(&mut store, &mut ui).unwrap_err();
        (ui.fail_on, ui.sent_clicks, ui.resized) = (None, 0, true);
        ui.editor.extend("老师补一句".encode_utf16());
        ui.now += 5.0;
        ui.recovered.extend([Some(false), Some(false), Some(false)]);
        send(&mut store, &mut ui).unwrap_err();
        for _ in 0..2 {
            ui.now += 21.0;
            assert!(
                send(&mut store, &mut ui)
                    .unwrap_err()
                    .contains("COMPOSER_DRAFT_PRESERVED")
            );
        }
        assert!(ui.erasures.is_empty() && ui.typed.len() == 1);
        ui.editor.clear();
        ui.now += 300.0;
        if by_hand {
            ui.recovered.push_back(Some(true));
            send(&mut store, &mut ui).unwrap();
            assert_eq!((ui.typed.len(), ui.sent_clicks), (1, 0));
        } else {
            ui.recovered.extend([Some(false), Some(false), Some(true)]);
            assert!(
                send(&mut store, &mut ui)
                    .unwrap_err()
                    .contains("发送结果待恢复")
            );
            assert_eq!(ui.typed.len(), 1);
            ui.now += 21.0;
            send(&mut store, &mut ui).unwrap();
            assert_eq!((ui.typed.len(), ui.sent_clicks), (2, 1));
        }
        assert_eq!(recovered_status(&store, q), ("SENT".into(), 1), "{by_hand}");
    }
}

// AA-175: after a long segment was typed, the send button did not light up in
// time. The draft stayed in the editor, could not be read back whole, and held
// the group until a teacher cleared it. The attempt now takes back what it typed;
// the group is read back before the segment is typed again.
#[test]
fn fs_delivery_063_unready_send_button_takes_back_its_own_draft() {
    let body = "合成长段讲解，".repeat(60);
    let taken_back = |store: &Store, q: i64| {
        store.connection().query_row(
            "SELECT COUNT(*) FROM events WHERE question_id=? AND level='INFO' AND text LIKE '%已删掉刚输入的这段%'",
            [q], |r| r.get::<_, i64>(0)).unwrap()
    };
    for case in ["taken back", "erase unconfirmed", "teacher sent it"] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let group = "合成练习群";
        let q = seed_answered(&store, group, "学生甲", "ANSWERED", "SENT", &body);
        let key = journal::pending_key(q);
        let mut ui = MockWindow::new(2000.0);
        // The button stays grey, which also looks like an empty editor.
        ui.button_stuck = true;
        // Longer than the editor shows: it cannot be read back whole.
        ui.unreadable_draft = true;
        ui.fail_on = (case == "erase unconfirmed").then_some("erase");
        // Open, check blank, type, then the third wait.
        ui.send_on_inspect = (case == "teacher sent it").then_some(5);
        let err = delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("COMPOSER_SEND_NOT_READY"), "{case}: {err}");
        assert_eq!(ui.typed.len(), 1);
        assert_eq!(ui.sent_clicks, 0);
        let units = ui.typed[0].encode_utf16().count();
        // It waited ten seconds more than before for the button.
        assert!(ui.now - 2000.0 >= 13.0 + body.chars().count() as f64 / 150.0);
        // The record still says typed: the next attempt reads the group first.
        assert_eq!(store.get(&key).unwrap().unwrap()["composer_posted"], true);
        ui.button_stuck = false;
        ui.now += 30.0;
        match case {
            "erase unconfirmed" => {
                // The editor still shows the text: draft and record stay as before.
                assert_eq!(ui.erasures, [units]);
                assert_eq!(ui.editor.len(), units);
                assert_eq!(taken_back(&store, q), 0);
            }
            "teacher sent it" => {
                // Nothing to take back; the readback finds the bubble, no second copy.
                assert!(ui.erasures.is_empty());
                assert_eq!(taken_back(&store, q), 0);
                ui.recovered.push_back(Some(true));
                delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
                assert_eq!(ui.typed.len(), 1);
                assert_eq!(ui.sent_clicks, 0);
                assert_eq!(recovered_status(&store, q), ("SENT".to_owned(), 1));
            }
            _ => {
                assert_eq!(ui.erasures, [units]);
                assert!(ui.editor.is_empty());
                assert!(err.contains("已删掉刚输入的这段"));
                assert_eq!(taken_back(&store, q), 1);
                // Absent from the group twice, twenty seconds apart: typed again, sent once.
                ui.recovered.extend([Some(false), Some(false), Some(true)]);
                let wait = delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None)
                    .unwrap_err()
                    .to_string();
                assert!(wait.contains("发送结果待恢复"), "{wait}");
                assert_eq!(ui.typed.len(), 1);
                ui.now += 25.0;
                delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
                assert_eq!(ui.typed.len(), 2);
                assert_eq!(ui.typed[0], ui.typed[1]);
                assert_eq!(ui.sent_clicks, 1);
                assert_eq!(ui.erasures.len(), 1);
                assert_eq!(recovered_status(&store, q), ("SENT".to_owned(), 1));
            }
        }
    }

    // A draft typed by an earlier attempt waits for the button as long, and then goes too, if
    // it is ours. A grey button with text in the editor is not taken for an empty editor.
    let group = "合成练习群";
    let typed_before = || {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let q = seed_answered(&store, group, "学生甲", "ANSWERED", "SENT", &body);
        let mut ui = MockWindow::new(2000.0);
        let blank = Composer {
            blank: true,
            enabled: false,
        };
        ui.views.extend([
            Ok(blank),
            Ok(blank),
            Err(Error::Navigation("打字后窗口关闭".into())),
        ]);
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap_err();
        assert_eq!(
            store.get(&journal::pending_key(q)).unwrap().unwrap()["composer_posted"],
            true
        );
        ui.now += 5.0;
        ui.button_stuck = true;
        (store, q, ui)
    };
    let again = |store: &mut Store, ui: &mut MockWindow| {
        ui.now += 30.0;
        delivery::send_due(store.connection_mut(), ui, group, &cfg(), None)
            .map_err(|e| e.to_string())
    };
    let (mut store, q, mut ui) = typed_before();
    ui.recovered
        .extend([Some(false), Some(false), Some(false), Some(true)]);
    let said = again(&mut store, &mut ui).unwrap_err();
    assert!(said.contains("COMPOSER_DRAFT_CLEARED"), "{said}");
    assert_eq!((ui.typed.len(), ui.erasures.len()), (1, 1));
    ui.button_stuck = false;
    again(&mut store, &mut ui).unwrap_err();
    again(&mut store, &mut ui).unwrap();
    assert_eq!(
        (ui.typed.len(), ui.sent_clicks, recovered_status(&store, q)),
        (2, 1, ("SENT".into(), 1))
    );
    // Not recognised as ours, it stays, with a note for a teacher, who may well send it.
    let (mut store, q, mut ui) = typed_before();
    ui.unreadable_draft = true;
    ui.recovered.extend([Some(false), Some(false), Some(true)]);
    for _ in 0..2 {
        let said = again(&mut store, &mut ui).unwrap_err();
        assert!(said.contains("COMPOSER_DRAFT_PRESERVED"), "{said}");
    }
    ui.editor.clear();
    again(&mut store, &mut ui).unwrap();
    assert!(ui.erasures.is_empty());
    assert_eq!(
        (ui.typed.len(), ui.sent_clicks, recovered_status(&store, q)),
        (1, 0, ("SENT".into(), 1))
    );
}

#[test]
fn fs_delivery_026_prepared_draft_must_still_match_before_click() {
    for case in [
        "unchanged",
        "changed",
        "late edit",
        "unreadable",
        "missing digest",
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let group = "合成练习群";
        let q = seed_answered(&store, group, "学生甲", "ANSWERED", "SENT", "合成讲解。");
        let key = journal::pending_key(q);
        let mut ui = MockWindow::new(2000.0);
        let blank = Composer {
            blank: true,
            enabled: false,
        };
        ui.views.extend([
            Ok(blank),
            Ok(blank),
            Err(Error::Navigation("打字后窗口关闭".into())),
        ]);
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap_err();
        let pending = store.get(&key).unwrap().unwrap();
        assert_eq!(pending["phase"], "prepared");
        assert_eq!(pending["composer_posted"], true);
        assert_eq!(ui.typed.len(), 1);
        assert_eq!(ui.sent_clicks, 0);

        ui.now += 5.0;
        ui.recovered.push_back(Some(false));
        if case == "unchanged" {
            ui.recovered.push_back(Some(true));
        } else if case == "changed" {
            ui.editor = "老师另写的草稿".encode_utf16().collect();
        }
        let mut previous = ui.editor.clone();
        if case == "late edit" {
            // Open for recovery, inspect for submission, recheck after OCR.
            ui.edit_on_inspect = Some(ui.inspections.len() + 3);
            previous.extend("老师草稿".encode_utf16());
        }
        ui.unreadable_draft = case == "unreadable";
        ui.missing_digest = case == "missing digest";
        let result = delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None);
        assert_eq!(ui.typed.len(), 1);
        assert!(ui.erasures.is_empty());
        if case == "unchanged" {
            result.unwrap();
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("COMPOSER_DRAFT_PRESERVED"),
                "{case}"
            );
            assert_eq!(ui.sent_clicks, 0);
            assert_eq!(ui.editor, previous);
            assert_eq!(store.get(&key).unwrap().unwrap()["composer_posted"], true);
            assert!(
                ledger::recent(store.connection(), group, 10)
                    .unwrap()
                    .is_empty()
            );

            // Once the user removes the draft and readback confirms no send,
            // a fresh attempt must be able to finish the same part exactly once.
            ui.editor.clear();
            ui.now += 25.0;
            ui.recovered.push_back(Some(false));
            delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap_err();
            assert_eq!(ui.sent_clicks, 0);
            assert_eq!(ui.typed.len(), 1);
            assert_eq!(store.get(&key).unwrap().unwrap()["absent_at"], ui.now);
            ui.now += 20.0;
            ui.recovered.extend([Some(false), Some(true)]);
            delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
            assert_eq!(ui.typed.len(), 2);
            assert_eq!(ui.typed[0], ui.typed[1]);
        }
        assert_eq!(ui.sent_clicks, 1);
        assert!(ui.erasures.is_empty());
        assert!(store.get(&key).unwrap().is_none());
        let receipts = ledger::recent(store.connection(), group, 10).unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["text"], pending["text"]);
    }
}

#[test]
fn fs_delivery_027_empty_prepared_draft_respects_reader_evidence_and_absence_window() {
    let group = "合成回读群";
    let body = "这段合成讲解在窗口中断后已由人工发出，请确认不会重复发送。";
    for read_after in [false, true] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let ticket = seed_answered(&store, group, "学生甲", "ANSWERED", "SENT", body);
        let key = journal::pending_key(ticket);
        let mut ui = MockWindow::new(2000.0);
        let blank = Composer {
            blank: true,
            enabled: false,
        };
        ui.views.extend([
            Ok(blank),
            Ok(blank),
            Err(Error::Navigation("输入完成后窗口中断".into())),
        ]);
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap_err();
        let pending = store.get(&key).unwrap().unwrap();
        assert_eq!(pending["phase"], "prepared");
        assert_eq!(pending["composer_posted"], true);
        ui.editor.clear();

        // The first empty frame is not permission to type again.
        ui.now += 2.0;
        ui.recovered.push_back(Some(false));
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap_err();
        assert_eq!(store.get(&key).unwrap().unwrap()["absent_at"], ui.now);
        assert_eq!((ui.typed.len(), ui.sent_clicks), (1, 0));
        if read_after {
            store
                .connection()
                .execute(
                    "INSERT INTO messages(group_name,side,kind,text,role,seen_at)
                 VALUES(?,'right','text',?,'self',?)",
                    params![group, pending["text"].as_str().unwrap(), ui.now_iso()],
                )
                .unwrap();
            assert!(
                store.connection().last_insert_rowid()
                    > pending["reader_after_id"].as_i64().unwrap()
            );
        } else {
            ui.now += 19.0;
            ui.recovered.push_back(Some(false));
            delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap_err();
            assert_eq!((ui.typed.len(), ui.sent_clicks), (1, 0));
        }
        ui.now = 2022.0;
        ui.recovered.push_back(Some(false));
        if !read_after {
            ui.recovered.push_back(Some(true));
        }
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
        assert_eq!(ui.sent_clicks, usize::from(!read_after));
        assert_eq!(ui.typed.len(), 1 + usize::from(!read_after));
        assert!(ui.erasures.is_empty());
        assert!(store.get(&key).unwrap().is_none());
        let receipts = ledger::recent(store.connection(), group, 10).unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["text"], pending["text"]);
    }
}

#[test]
fn fs_delivery_020_alias_salutation() {
    for (student, frozen, expected) in [
        ("甲C", None, "＠甲 "),
        ("甲C", Some("＠甲C "), "＠甲 "),
        ("甲💭", Some("＠甲💭 "), "＠甲 "),
        ("💭", None, "＠💭 "),
        ("乙C", None, "＠乙C "),
        ("wx-blank-0123456789abcdef0123456789abcdef", None, "＠ "),
        ("wx-visual-0123456789abcdef0123456789abcdef", None, ""),
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let group = "合成群";
        let id = seed_answered(&store, group, student, "ANSWERED", "SENT", "合成讲解。");
        store
            .connection()
            .execute(
                "INSERT INTO kv VALUES(?,?)",
                params![
                    format!("sender_aliases:{group}"),
                    json!({"甲":"甲💭","甲C":"甲💭"}).to_string()
                ],
            )
            .unwrap();
        if let Some(old) = frozen {
            store
                .connection()
                .execute(
                    "UPDATE questions SET answer_messages=? WHERE id=?",
                    params![
                        json!([format!("{old}合成讲解。"), "原有的第二段。"]).to_string(),
                        id
                    ],
                )
                .unwrap();
        }
        let mut ui = MockWindow::new(2000.);
        ui.recovered.push_back(Some(true));
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
        assert_eq!(ui.typed, [format!("{expected}合成讲解。")]);
        if frozen.is_some() {
            let saved: String = store
                .connection()
                .query_row(
                    "SELECT answer_messages FROM questions WHERE id=?",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&saved).unwrap(),
                json!([ui.typed[0], "原有的第二段。"])
            );
        }
    }
}

#[test]
fn fs_delivery_001_wrong_group_title_aborts_before_typing_or_sending() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let qid = seed_answered(&store, "测试", "学生甲", "ANSWERED", "SENT", "第一段解析。");

    let mut ui = MockWindow::new(2000.0);
    ui.views.push_back(Err(Error::Navigation(
        "GROUP_CHANGED_DURING_DELIVERY:别的群".into(),
    )));
    let err =
        delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).unwrap_err();
    assert!(err.to_string().contains("GROUP_CHANGED_DURING_DELIVERY"));
    assert!(ui.typed.is_empty());
    assert_eq!(ui.sent_clicks, 0);

    let sent: i64 = store
        .connection()
        .query_row(
            "SELECT sent_segments FROM questions WHERE id=?",
            [qid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sent, 0);
}

#[test]
fn fs_delivery_002_existing_unrelated_draft_is_preserved_without_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let q = seed_answered(&store, "测试", "学生甲", "ANSWERED", "SENT", "第一段解析。");

    let mut ui = MockWindow::new(2000.0);
    // Composer is NOT blank -> human draft exists.
    ui.views.push_back(Ok(Composer {
        blank: false,
        enabled: true,
    }));
    let err =
        delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).unwrap_err();
    assert!(err.to_string().contains("COMPOSER_DRAFT_PRESERVED"));
    assert!(ui.typed.is_empty());
    assert_eq!(ui.sent_clicks, 0);
    let warnings = |store: &Store| {
        store.connection().query_row(
        "SELECT COUNT(*) FROM events WHERE question_id=? AND level='WARN' AND text LIKE '%输入框里有草稿挡住发送，需要老师清空%'",
        [q], |r| r.get::<_,i64>(0)).unwrap()
    };
    assert_eq!(warnings(&store), 1);
    ui.views.push_back(Ok(Composer {
        blank: false,
        enabled: true,
    }));
    let err =
        delivery::send_due(store.connection_mut(), &mut ui, "测试", &cfg(), None).unwrap_err();
    assert!(err.to_string().contains("COMPOSER_DRAFT_PRESERVED"));
    assert_eq!(warnings(&store), 1);
    assert!(ui.erasures.is_empty());
}

#[test]
fn fs_delivery_019_withdrawn_draft() {
    let body = "甲\r\n🌱\n乙"; // 1 + 1 line separator + 2 UTF-16 units + 1 separator + 1
    for case in [
        "typed",
        "submitting",
        "restored",
        "erase failed",
        "wrong title",
        "normal",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("autopilot.db");
        let mut store = Store::open(&db_path).unwrap();
        let group = "合成练习群";
        let q = seed_answered(&store, group, "同学乙", "ANSWERED", "SENT", body);
        store
            .connection()
            .execute(
                "UPDATE questions SET answer_messages=? WHERE id=?",
                params![json!([body]).to_string(), q],
            )
            .unwrap();
        let mut ui = MockWindow::new(2000.);
        match case {
            "restored" => {
                store
                    .put(
                        &format!("delivery_pending:{q}"),
                        &json!({"kind":"answer","index":0,"text":body,
                    "phase":"prepared","composer_posted":true,"before":{"tail":[]},"at":1900.}),
                    )
                    .unwrap();
                ui.editor.extend(body.encode_utf16());
                ui.recovered.push_back(Some(false));
                ui.withdraw_on_inspect = Some((2, db_path, q));
            }
            "submitting" => ui.withdraw_on_inspect = Some((3, db_path, q)),
            "normal" => ui.recovered.push_back(Some(true)),
            _ => {
                ui.withdraw_on_type = Some((db_path, q));
                if case == "wrong title" {
                    let blank = Composer {
                        blank: true,
                        enabled: false,
                    };
                    ui.views.extend([
                        Ok(blank),
                        Ok(blank),
                        Err(Error::Navigation(
                            "GROUP_CHANGED_DURING_DELIVERY:别群".into(),
                        )),
                    ]);
                } else if case == "erase failed" {
                    ui.fail_on = Some("erase");
                }
            }
        }
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
        let sent: i64 = store
            .connection()
            .query_row("SELECT sent_segments FROM questions WHERE id=?", [q], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(sent, i64::from(case == "normal"), "{case}");
        assert_eq!(ui.sent_clicks, usize::from(case == "normal"), "{case}");
        assert_eq!(
            ui.erasures,
            if matches!(case, "typed" | "submitting" | "erase failed") {
                vec![6]
            } else {
                vec![]
            },
            "{case}"
        );
        if case == "normal" {
            continue;
        }
        let cleared = matches!(case, "typed" | "submitting");
        assert_eq!(ui.editor.is_empty(), cleared, "{case}");
        if cleared {
            assert!(ui.inspections.ends_with(&[false, false]));
        }
        if case == "restored" {
            assert!(ui.typed.is_empty());
        }
        let (level, note) = if cleared {
            ("INFO", "已清掉输入框里没发出的这段".into())
        } else {
            (
                "WARN",
                format!("{group}输入框里还留着 #{q} 没发出的草稿，请老师手动删掉，不要按回车"),
            )
        };
        let logged:bool=store.connection().query_row("SELECT EXISTS(SELECT 1 FROM events WHERE question_id=? AND level=? AND instr(text,?)>0)",
            params![q,level,note],|r|r.get(0)).unwrap();
        assert!(logged, "{case}");
    }
}

#[test]
fn fs_delivery_003_crash_after_submit_recovers_without_duplicate_when_found_in_chat() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let qid = seed_answered(
        &store,
        "测试",
        "学生甲",
        "ANSWERED",
        "SENT",
        "第一段解析。\n\n第二段解析。",
    );

    // Step 1: Process crashes right after clicking send on segment 1.
    let mut crash_ui = MockWindow::new(2000.0);
    crash_ui.views.push_back(Ok(Composer {
        blank: true,
        enabled: false,
    }));
    crash_ui.views.push_back(Ok(Composer {
        blank: true,
        enabled: false,
    }));
    crash_ui.views.push_back(Ok(Composer {
        blank: false,
        enabled: true,
    }));
    crash_ui.fail_on = Some("click_send");
    let err = delivery::send_due(store.connection_mut(), &mut crash_ui, "测试", &cfg(), None)
        .unwrap_err();
    assert!(
        err.to_string().contains("crash right after click_send"),
        "unexpected err: {err}"
    );
    assert!(
        store
            .get(&format!("delivery_pending:{qid}"))
            .unwrap()
            .is_some(),
        "submitting checkpoint must persist across crash"
    );

    // Step 2: Restarted process sees pending receipt and readback confirms segment 1 already landed.
    let mut recover_ui = MockWindow::new(2030.0);
    recover_ui.recovered.push_back(Some(true));
    delivery::send_due(
        store.connection_mut(),
        &mut recover_ui,
        "测试",
        &cfg(),
        None,
    )
    .unwrap();
    assert!(
        recover_ui.typed.is_empty(),
        "must NOT re-type already delivered segment"
    );
    assert_eq!(recover_ui.sent_clicks, 0);

    let (status, sent): (String, i64) = store
        .connection()
        .query_row(
            "SELECT status, sent_segments FROM questions WHERE id=?",
            [qid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(status, "SENDING");
    assert_eq!(sent, 1);
    assert!(
        store
            .get(&format!("delivery_pending:{qid}"))
            .unwrap()
            .is_none()
    );

    // Step 3: Next turn sends segment 2 cleanly and marks SENT.
    let mut seg2_ui = MockWindow::new(2060.0);
    seg2_ui.views.push_back(Ok(Composer {
        blank: true,
        enabled: false,
    }));
    seg2_ui.views.push_back(Ok(Composer {
        blank: true,
        enabled: false,
    }));
    seg2_ui.views.push_back(Ok(Composer {
        blank: false,
        enabled: true,
    }));
    seg2_ui.recovered.push_back(Some(true));
    delivery::send_due(store.connection_mut(), &mut seg2_ui, "测试", &cfg(), None).unwrap();
    assert_eq!(seg2_ui.typed, vec!["第二段解析。"]);
    assert_eq!(seg2_ui.sent_clicks, 1);

    let (final_status, final_sent): (String, i64) = store
        .connection()
        .query_row(
            "SELECT status, sent_segments FROM questions WHERE id=?",
            [qid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(final_status, "SENT");
    assert_eq!(final_sent, 2);
}

#[test]
fn fs_delivery_004_multi_group_round_robin_and_ledger_idempotency() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    seed_answered(&store, "群A", "学生1", "ANSWERED", "SENT", "群A答案");
    seed_answered(&store, "群B", "学生2", "ANSWERED", "SENT", "群B答案");

    let groups = vec!["群A".to_owned(), "群B".to_owned()];
    let first = queue::next_job(store.connection_mut(), &groups, 2000.0, 300.0)
        .unwrap()
        .unwrap();
    let first_group = first["group"].as_str().unwrap().to_owned();
    // Yielding first_group moves it to the tail and applies segment_interval cooldown.
    queue::yielded(store.connection_mut(), &first_group, 10.0, 2000.0).unwrap();

    let second = queue::next_job(store.connection_mut(), &groups, 2001.0, 300.0)
        .unwrap()
        .unwrap();
    assert_ne!(
        second["group"].as_str().unwrap(),
        first_group,
        "second turn must serve the other group fairly"
    );

    // Send ledger append is idempotent for identical (question_id, kind, index, text).
    let tx = store.connection_mut().transaction().unwrap();
    let receipt = Receipt {
        group: "测试",
        text: "＠学生1 群A答案",
        question_id: Some(1),
        index: Some(0),
        kind: "answer",
    };
    let id1 = ledger::append_at(&tx, &receipt, "2026-12-01T10:10:00+09:00").unwrap();
    let id2 = ledger::append_at(&tx, &receipt, "2026-12-01T10:10:05+09:00").unwrap();
    tx.commit().unwrap();
    assert_eq!(id1, id2, "duplicate receipt append must return existing id");
}

#[test]
fn fs_delivery_006_two_strike_absent_resends_and_mid_typing_withdrawal_aborts() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("autopilot.db");
    let mut store = Store::open(&db_path).unwrap();

    // Part A: 2-strike absent readback (>= 20s apart) clears stale pending and resends safely.
    let q1 = seed_answered(&store, "测试", "学生甲", "ANSWERED", "SENT", "重发段落。");
    store
        .put(
            &format!("delivery_pending:{q1}"),
            &json!({
                "kind": "answer", "index": 0, "text": "＠学生甲 重发段落。", "phase": "submitting", "at": 2000.0,
                "before": {"version": 4, "tail": [], "observed_edge": {}, "confirmed_edge": ""}
            }),
        )
        .unwrap();

    // 1st absent check -> waits without resending yet.
    let mut ui1 = MockWindow::new(2005.0);
    ui1.recovered.push_back(Some(false));
    let err1 =
        delivery::send_due(store.connection_mut(), &mut ui1, "测试", &cfg(), None).unwrap_err();
    assert!(
        err1.to_string().contains("稍后再核对一次"),
        "expected first absent check to wait, got: {err1}"
    );
    assert_eq!(ui1.sent_clicks, 0);

    // 2nd absent check >= 20s later -> confirms absent, clears pending, and resends once.
    let mut ui2 = MockWindow::new(2030.0);
    ui2.recovered.push_back(Some(false));
    ui2.views.push_back(Ok(Composer {
        blank: true,
        enabled: false,
    }));
    ui2.views.push_back(Ok(Composer {
        blank: true,
        enabled: false,
    }));
    ui2.views.push_back(Ok(Composer {
        blank: false,
        enabled: true,
    }));
    ui2.recovered.push_back(Some(true));
    delivery::send_due(store.connection_mut(), &mut ui2, "测试", &cfg(), None).unwrap();
    assert_eq!(ui2.sent_clicks, 1);
    let st1: String = store
        .connection()
        .query_row("SELECT status FROM questions WHERE id=?", [q1], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(st1, "SENT");

    // Part B: Ticket marked SKIPPED in workbench mid-typing MUST abort before click_send.
    let q2 = seed_answered(&store, "测试", "学生乙", "ANSWERED", "SENT", "待撤回段落。");
    let mut ui3 = MockWindow::new(2100.0);
    ui3.views.push_back(Ok(Composer {
        blank: true,
        enabled: false,
    }));
    ui3.views.push_back(Ok(Composer {
        blank: true,
        enabled: false,
    }));
    ui3.withdraw_on_type = Some((db_path.clone(), q2));
    delivery::send_due(store.connection_mut(), &mut ui3, "测试", &cfg(), None).unwrap();
    assert_eq!(
        ui3.sent_clicks, 0,
        "must NEVER click send after mid-typing withdrawal"
    );
    assert!(
        store
            .get(&format!("delivery_pending:{q2}"))
            .unwrap()
            .is_none(),
        "withdrawn pending checkpoint must be cleared"
    );
    let withdraw_note: String = store
        .connection()
        .query_row(
            "SELECT text FROM events WHERE question_id=? ORDER BY id DESC LIMIT 1",
            [q2],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        withdraw_note.contains("已跳过") && withdraw_note.contains("已停止提交"),
        "expected withdrawal event, got: {withdraw_note}"
    );
}

#[test]
fn fs_delivery_022_answer_readback_requires_consecutive_absence_or_times_out() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let body = "这段合成讲解用于核对当前段是否确实出现在原群。";
    let group = "合成回读群";
    let ticket = seed_answered(&store, group, "学生甲", "SENDING", "SENT", body);
    let key = journal::pending_key(ticket);
    store
        .put(
            &key,
            &json!({
                "kind": "answer", "index": 0, "text": format!("＠学生甲 {body}"),
                "phase": "submitting", "at": 2000.0, "before": {"version": 4}
            }),
        )
        .unwrap();

    for (now, note, expected_absent_at) in [
        (2005.0, Some(false), Some(2005.0)),
        (2025.0, None, None),
        (2030.0, Some(false), Some(2030.0)),
        (2049.0, Some(false), Some(2030.0)),
    ] {
        let mut ui = MockWindow::new(now);
        ui.recovered.push_back(note);
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap_err();
        assert_eq!(ui.sent_clicks, 0, "observation at {now}");
        let pending = store.get(&key).unwrap().unwrap();
        assert_eq!(pending["absent_at"].as_f64(), expected_absent_at);
    }

    let mut ui = MockWindow::new(2050.0);
    ui.recovered.extend([Some(false), Some(true)]);
    delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
    assert_eq!(ui.sent_clicks, 1);
    assert!(store.get(&key).unwrap().is_none());

    for (kind, group, expected_clicks, expected_ack) in [
        ("answer", "合成超时讲解群", 1, "SENT"),
        ("ack", "合成超时回执群", 0, "FAILED"),
    ] {
        let ack = if kind == "ack" { "DUE" } else { "SENT" };
        let ticket = seed_answered(&store, group, "学生甲", "ANSWERED", ack, body);
        let key = journal::pending_key(ticket);
        let text = if kind == "ack" {
            format!("＠学生甲 {}", cfg().ack_text)
        } else {
            format!("＠学生甲 {body}")
        };
        store
            .put(
                &key,
                &json!({
                    "kind": kind, "index": 0, "text": text, "phase": "submitting",
                    "at": 2000.0, "before": {"version": 4}
                }),
            )
            .unwrap();

        let mut waiting = MockWindow::new(2599.0);
        waiting.find.after_anchor = true;
        delivery::send_due(store.connection_mut(), &mut waiting, group, &cfg(), None).unwrap_err();
        assert_eq!(waiting.sent_clicks, 0);
        assert!(store.get(&key).unwrap().is_some());

        let mut expired = MockWindow::new(2600.0);
        expired.find.after_anchor = true;
        expired.recovered.extend([None, Some(true)]);
        delivery::send_due(store.connection_mut(), &mut expired, group, &cfg(), None).unwrap();
        assert_eq!(expired.sent_clicks, expected_clicks, "{kind}");
        assert!(store.get(&key).unwrap().is_none());
        assert_eq!(
            ledger::recent(store.connection(), group, 5).unwrap().len(),
            expected_clicks
        );
        let (ack, segments): (String, i64) = store
            .connection()
            .query_row(
                "SELECT ack_state,sent_segments FROM questions WHERE id=?",
                [ticket],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(ack, expected_ack);
        assert_eq!(usize::try_from(segments).unwrap(), expected_clicks);
    }
}

#[test]
fn fs_delivery_030_failed_ack_does_not_delay_the_answer_with_an_old_retry() {
    for timed_out in [false, true] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let group = "合成重试群";
        let id = seed_answered(&store, group, "甲", "ANSWERED", "DUE", "合成讲解");
        let retry = format!("delivery_retry:{id}");
        store
            .put(&retry, &json!({"attempts":8,"retry_at":2500.}))
            .unwrap();
        let pending = journal::pending_key(id);
        let mut ui = MockWindow::new(2600.);
        if timed_out {
            let text = format!("＠甲 {}", cfg().ack_text);
            store
                .put(
                    &pending,
                    &json!({
                        "kind":"ack","at":2000.,"text":text,"index":0,
                        "before":{"version":4},"phase":"submitting"
                    }),
                )
                .unwrap();
            ui.find.after_anchor = true;
        } else {
            ui.fail_on = Some("input");
        }
        delivery::send_due(store.connection_mut(), &mut ui, group, &cfg(), None).unwrap();
        assert_eq!(ui.sent_clicks, 0);
        assert!(store.get(&pending).unwrap().is_none());
        assert!(store.get(&retry).unwrap().is_none());
        let mut answer = MockWindow::new(2601.);
        answer.recovered.push_back(Some(true));
        delivery::send_due(store.connection_mut(), &mut answer, group, &cfg(), None).unwrap();
        assert_eq!(answer.sent_clicks, 1);
        assert_eq!(answer.typed, ["＠甲 合成讲解"]);
    }
}

#[test]
fn fs_delivery_023_superseded_readback_preserves_live_checkpoint() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let ticket = seed_answered(&store, "合成回读群", "学生甲", "READY", "DUE", "");
    let key = journal::pending_key(ticket);
    let captured = json!({
        "kind": "ack", "index": 0, "text": "旧的合成确认", "phase": "submitting", "at": 2000.0
    });

    // The workbench can withdraw an intent while the window examines its old boundary.
    let (observed, now) = (Some(false), 2005.0);
    assert_eq!(
        journal::settle(
            store.connection_mut(),
            ticket,
            &captured,
            observed,
            false,
            now
        )
        .unwrap(),
        Recovery::Superseded
    );
    assert!(store.get(&key).unwrap().is_none());

    // While that same read is in flight the live journal can instead hold a different intent.
    let replacement = json!({
        "kind": "ack", "index": 0, "text": "新的合成确认", "phase": "submitting", "at": 2030.0
    });
    store.put(&key, &replacement).unwrap();
    let mut previously_absent = captured.clone();
    previously_absent["absent_at"] = json!(2005.0);
    for (snapshot, observed, now, reader_recorded) in [
        (&captured, Some(false), 2035.0, false),
        (&previously_absent, Some(false), 2035.0, false),
        (&previously_absent, None, 2035.0, false),
        (&captured, None, 2600.0, false),
        (&captured, None, 2035.0, true),
    ] {
        assert_eq!(
            journal::settle(
                store.connection_mut(),
                ticket,
                snapshot,
                observed,
                reader_recorded,
                now
            )
            .unwrap(),
            Recovery::Superseded
        );
        assert_eq!(store.get(&key).unwrap().as_ref(), Some(&replacement));
    }
    let ack: String = store
        .connection()
        .query_row(
            "SELECT ack_state FROM questions WHERE id=?",
            [ticket],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(ack, "DUE");
}

#[test]
fn fs_delivery_024_answer_reader_watermark_excludes_prior_identical_segment() {
    use chrono::{Local, SecondsFormat, TimeZone};

    let group = "合成回读群";
    let body = "这段相同的合成讲解用于验证发送器区分先后两条消息。";
    let at = 1_800_000_000_i64;
    let stamp = |epoch| {
        Local
            .timestamp_opt(epoch, 0)
            .single()
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::Secs, false)
    };
    let read_message = |store: &Store, epoch| {
        store
            .connection()
            .execute(
                "INSERT INTO messages(group_name,side,kind,text,role,seen_at)
                 VALUES(?,'right','text',?,'self',?)",
                params![group, body, stamp(epoch)],
            )
            .unwrap();
        store.connection().last_insert_rowid()
    };

    for (legacy, newly_seen, expected) in [
        (false, false, false),
        (false, true, true),
        (true, true, false),
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let ticket = seed_answered(&store, group, "学生甲", "SENDING", "SENT", body);
        store
            .connection()
            .execute(
                "UPDATE questions SET answer_messages=?,sent_segments=2 WHERE id=?",
                params![
                    json!(["＠学生甲 开始讲解。", body, body]).to_string(),
                    ticket
                ],
            )
            .unwrap();
        store
            .put(&journal::confirmed_key(ticket), &json!(2))
            .unwrap();
        let previous = read_message(&store, at - 2);
        let tx = store.connection_mut().transaction().unwrap();
        ledger::append_at(
            &tx,
            &Receipt {
                group,
                text: body,
                question_id: Some(ticket),
                index: Some(1),
                kind: "answer",
            },
            &stamp(at - 2),
        )
        .unwrap();
        tx.commit().unwrap();

        let mut sending = MockWindow::new(at as f64);
        sending.iso = stamp(at);
        sending.fail_on = Some("click_send");
        let err = delivery::send_due(store.connection_mut(), &mut sending, group, &cfg(), None)
            .unwrap_err();
        assert!(err.to_string().contains("crash right after click_send"));
        let key = journal::pending_key(ticket);
        let mut pending = store.get(&key).unwrap().unwrap();
        assert_eq!(pending["reader_after_id"], previous);
        if legacy {
            pending.as_object_mut().unwrap().remove("reader_after_id");
            store.put(&key, &pending).unwrap();
        }
        if newly_seen {
            assert!(read_message(&store, at + 1) > previous);
        }

        let mut recovering = MockWindow::new((at + 3) as f64);
        recovering.iso = stamp(at + 3);
        recovering.recovered.push_back(None);
        let result =
            delivery::send_due(store.connection_mut(), &mut recovering, group, &cfg(), None);
        assert_eq!(
            result.is_ok(),
            expected,
            "legacy={legacy}, newly_seen={newly_seen}"
        );
        assert_eq!(recovering.sent_clicks, 0);
        assert_eq!(store.get(&key).unwrap().is_none(), expected);
        assert_eq!(
            ledger::recent(store.connection(), group, 10).unwrap().len(),
            if expected { 2 } else { 1 }
        );

        if legacy {
            // Older journals still accept a receipt verified against the chat boundary.
            let mut visible = MockWindow::new((at + 4) as f64);
            visible.iso = stamp(at + 4);
            visible.recovered.push_back(Some(true));
            delivery::send_due(store.connection_mut(), &mut visible, group, &cfg(), None).unwrap();
            assert_eq!(visible.sent_clicks, 0);
            assert!(store.get(&key).unwrap().is_none());
        }
    }
}

const ACK_BODY: &str = "\u{6536}\u{5230}";
const ACK_GROUP: &str = "fixture-ack-readback";
const ACK_STUDENT: &str = "FixtureOne";
const ACK_START: &str = "2026-01-10T10:10:13+09:00";
const ACK_SEEN: &str = "2026-01-10T10:10:30+09:00";

#[test]
fn fs_read_052_only_named_ack_ledger_entries_cover_readback() {
    use answer_autopilot::cursor::fingerprint::ledger_covers;

    for (sent, observed, covered) in [
        ("＠ 收到", "＠ 收到", false),
        ("＠学生甲 收到", "@ 学生甲收到", true),
    ] {
        let bubble = json!({"side":"right","kind":"text","text":observed});
        let receipt = json!({"kind":"ack","text":sent});
        assert_eq!(ledger_covers(&bubble, &receipt), covered, "{sent}");
    }
}

#[test]
fn fs_read_052_blank_ack_has_its_own_send_boundary() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let student = "wx-blank-0123456789abcdef0123456789abcdef";
    seed_answered(&store, ACK_GROUP, student, "READY", "DUE", "");
    let mut ui = MockWindow::new(2000.);
    ui.before["tail"] = json!([{"side":"right","kind":"text","fingerprint":"收到"}]);
    ui.recovered.push_back(Some(true));
    let mut settings = cfg();
    settings.ack_text = ACK_BODY;
    delivery::send_due(store.connection_mut(), &mut ui, ACK_GROUP, &settings, None).unwrap();
    assert_eq!(ui.typed, ["＠ 收到"]);
    assert_eq!(ui.sent_clicks, 1);
}

fn ack_checkpoint(store: &mut Store) -> (i64, f64) {
    let tail = [
        json!({"side":"left","kind":"text","sender":ACK_STUDENT,"fingerprint":"fixturecontext"}),
        json!({"side":"left","kind":"text","sender":ACK_STUDENT,"fingerprint":"fixturequestion"}),
    ];
    ack_checkpoint_with(store, &tail, 2)
}

fn ack_checkpoint_with(store: &mut Store, tail: &[Value], stored: usize) -> (i64, f64) {
    ack_checkpoint_for(store, tail, stored, ACK_STUDENT)
}

fn ack_checkpoint_for(
    store: &mut Store,
    tail: &[Value],
    stored: usize,
    student: &str,
) -> (i64, f64) {
    let qid = seed_answered(store, ACK_GROUP, student, "READY", "DUE", "");
    for row in &tail[..stored] {
        store.connection().execute(
            "INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,role,question_id,seen_at) VALUES(?,?,?,?,?,?,?,?,?)",
            params![ACK_GROUP,row["side"].as_str(), row["sender"].as_str(),row["kind"].as_str(),
                row["fingerprint"].as_str(),row["fingerprint"].as_str(),if row["side"]=="right" {"self"}else{"student"},qid,ACK_START],
        ).unwrap();
    }
    let at = ledger::event_timestamp(ACK_START).unwrap();
    let mut ui = MockWindow::new(at);
    ui.iso = ACK_START.into();
    ui.before["tail"] = json!(tail);
    ui.views.extend([
        Ok(Composer {
            blank: true,
            enabled: false,
        }),
        Ok(Composer {
            blank: true,
            enabled: false,
        }),
        Ok(Composer {
            blank: false,
            enabled: true,
        }),
    ]);
    ui.fail_on = Some("click_send");
    let mut settings = cfg();
    settings.ack_text = ACK_BODY;
    assert!(
        delivery::send_due(store.connection_mut(), &mut ui, ACK_GROUP, &settings, None)
            .unwrap_err()
            .to_string()
            .contains("crash right after")
    );
    assert_eq!(ui.sent_clicks, 1);
    let pending = store
        .get(&format!("delivery_pending:{qid}"))
        .unwrap()
        .unwrap();
    assert_eq!(pending["phase"], "submitting");
    (qid, at)
}

const DASH_STUDENT: &str = "甲乙丙丁—小同学";
const ONE_STUDENT: &str = "甲乙丙丁一小同学";
const ONE_ACK: &str = "@甲乙丙丁一小同学收到";

fn ack_state(store: &Store, id: i64) -> String {
    store
        .connection()
        .query_row("SELECT ack_state FROM questions WHERE id=?", [id], |r| {
            r.get(0)
        })
        .unwrap()
}

fn dash_case(store: &mut Store) -> (i64, i64, f64, Vec<Value>) {
    let tail = vec![
        json!({"side":"left","kind":"text","sender":DASH_STUDENT,"fingerprint":"fixturecontext"}),
        json!({"side":"left","kind":"text","sender":DASH_STUDENT,"fingerprint":"fixturequestion"}),
    ];
    let (a, at) = ack_checkpoint_for(store, &tail, 2, DASH_STUDENT);
    let b = seed_answered(store, ACK_GROUP, ONE_STUDENT, "READY", "DUE", "");
    (a, b, at, tail)
}

#[test]
fn fs_read_142_uncertain_dash_ack_is_not_a_teacher_reply_to_another_ticket() {
    for state in [
        "submitting",
        "prepared",
        "confirmed",
        "fresh",
        "quoted",
        "original",
        "different",
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let (a, b, at, _) = dash_case(&mut store);
        let key = format!("delivery_pending:{a}");
        if state == "prepared" {
            let mut p = store.get(&key).unwrap().unwrap();
            p["phase"] = "prepared".into();
            store
                .connection()
                .execute(
                    "UPDATE kv SET value=? WHERE key=?",
                    params![p.to_string(), key],
                )
                .unwrap();
        }
        if matches!(state, "confirmed" | "fresh") {
            let mut ui = MockWindow::new(at + 2.);
            ui.recovered.push_back(Some(true));
            delivery::send_due(store.connection_mut(), &mut ui, ACK_GROUP, &cfg(), None).unwrap();
            assert_eq!(ui.sent_clicks, 0);
            assert_eq!(ack_state(&store, a), "SENT");
        }
        if state == "fresh" {
            read_ack(
                &mut store,
                ACK_GROUP,
                "10:10",
                "＠甲乙丙丁—小同学 收到",
                false,
                false,
                false,
            );
        }
        if state == "quoted" {
            ingest_ack_view(
                &mut store,
                ACK_GROUP,
                &[
                    json!({"side":"right","kind":"text","text":ONE_ACK,"fingerprint":answer_autopilot::cursor::fingerprint::text_key(ONE_ACK),"extra":{"quote":{"sender":ONE_STUDENT,"text":"新问题"}}}),
                ],
                false,
            );
        } else {
            let observed = match state {
                "original" => "＠甲乙丙丁—小同学 收到",
                "different" => "＠甲乙丙丁一小同学 收到，稍等",
                _ => ONE_ACK,
            };
            read_ack(
                &mut store, ACK_GROUP, "10:10", observed, false, false, false,
            );
        }
        let protected = matches!(state, "submitting" | "confirmed" | "original");
        assert_eq!(
            ack_state(&store, b),
            if protected { "DUE" } else { "SENT" },
            "{state}"
        );
        if !matches!(state, "confirmed" | "fresh") {
            let p = store.get(&key).unwrap().unwrap();
            assert_eq!(p["reader_ack_id"].is_i64(), state == "original", "{state}");
            assert_eq!(ack_state(&store, a), "DUE");
        }
    }
}

#[test]
fn fs_read_144_pending_and_confirmed_receipts_keep_separate_manual_replies() {
    use answer_autopilot::cursor::journal;
    for mode in ["read_first", "student_gap", "replaced", "other_receipt"] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let (a, b, at, _) = dash_case(&mut store);
        let key = format!("delivery_pending:{a}");
        let pending = store.get(&key).unwrap().unwrap();
        if mode == "read_first" {
            read_ack(
                &mut store,
                ACK_GROUP,
                "10:10",
                "＠甲乙丙丁—小同学 收到",
                false,
                false,
                false,
            );
            assert!(store.get(&key).unwrap().unwrap()["reader_ack_id"].is_i64());
        } else {
            if mode == "replaced" {
                store
                    .put(&key, &json!({"kind":"ack","phase":"prepared","at":at+2.}))
                    .unwrap();
            }
            let row =
                json!({"id":a,"student":DASH_STUDENT,"group_name":ACK_GROUP,"sent_segments":0});
            let result = journal::confirm_at(
                store.connection_mut(),
                &row,
                &pending,
                true,
                ACK_SEEN,
                at + 3.,
            )
            .unwrap();
            assert_eq!(
                result == journal::Confirmation::Superseded,
                mode == "replaced"
            );
            if mode == "other_receipt" {
                let key = format!("send_ledger:{ACK_GROUP}");
                let mut entries = store.get(&key).unwrap().unwrap();
                entries.as_array_mut().unwrap().push(json!({
                    "id":2, "kind":"ack", "text":"＠第三位同学 收到", "question_id":99
                }));
                store.put(&key, &entries).unwrap();
            }
            if mode == "student_gap" {
                store.connection().execute("INSERT INTO messages(group_name,side,sender,kind,text,role,seen_at) VALUES(?,'left','甲','text','还有一道','student',?)",params![ACK_GROUP,ACK_SEEN]).unwrap();
            }
        }
        read_ack(&mut store, ACK_GROUP, "10:10", ONE_ACK, false, false, false);
        assert_eq!(
            ack_state(&store, b),
            if mode == "read_first" { "SENT" } else { "DUE" },
            "{mode}"
        );
    }
}

fn one_receipt_page(rows: Vec<Value>) -> impl answer_autopilot::cursor::receipts::Pages {
    use answer_autopilot::cursor::receipts::{ChatPage, Pages};
    struct Screen(Option<ChatPage>);
    impl Pages for Screen {
        fn page(&mut self, _: usize) -> delivery::Result<Option<ChatPage>> {
            Ok(self.0.take())
        }
        fn content_shift(&mut self, _: usize, _: usize) -> delivery::Result<Option<i32>> {
            panic!("one screen")
        }
    }
    Screen(Some(ChatPage {
        rows,
        chat: Default::default(),
    }))
}

#[test]
fn fs_delivery_054_verified_pause_allows_the_other_students_short_ack_readback() {
    use answer_autopilot::cursor::{fingerprint::text_key, receipts};
    for mode in [
        "verified",
        "same",
        "draft",
        "missing",
        "old",
        "zero",
        "different target",
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let tail = vec![
            json!({"side":"right","kind":"text","fingerprint":"knownparagraph","text":"known paragraph"}),
            json!({"side":"left","kind":"text","sender":"甲乙","fingerprint":"samequestion","text":"same question"}),
        ];
        ack_checkpoint_with(&mut store, &tail, 2);
        let who = if mode == "same" {
            ACK_STUDENT
        } else {
            "另一同学"
        };
        let q = seed_answered(&store, ACK_GROUP, who, "SENDING", "SENT", "known paragraph");
        let done = if mode == "zero" { 0 } else { 1 };
        store
            .connection()
            .execute(
                "UPDATE questions SET sent_segments=? WHERE id=?",
                params![done, q],
            )
            .unwrap();
        if mode != "missing" {
            store
                .put(
                    &format!("delivery_confirmed:{q}"),
                    &json!(if mode == "old" { done + 1 } else { done }),
                )
                .unwrap();
        }
        let body = format!("＠{ACK_STUDENT} 收到");
        if mode == "draft" {
            store
                .put(
                    &format!("delivery_pending:{q}"),
                    &json!({"kind":"answer","phase":"submitting","text":body}),
                )
                .unwrap();
        }
        let mut visible = tail;
        visible[1]["sender"] = "丙丁".into();
        let observed = if mode == "different target" {
            "＠SomeoneElse 收到"
        } else {
            &body
        };
        visible.push(
            json!({"side":"right","kind":"text","fingerprint":text_key(observed),"text":observed}),
        );
        let mut screen = one_receipt_page(visible);
        let found =
            receipts::find_sent(store.connection(), ACK_GROUP, &mut screen, &body, 12).unwrap();
        assert_eq!(
            found.receipt,
            (mode == "verified").then_some(true),
            "{mode}"
        );
    }
}

#[test]
fn fs_read_145_noisy_submitted_ack_is_not_a_manual_answer() {
    for (observed, comment) in [
        ("＠甲乙 收到1", false),
        ("＠甲乙 收到，1 题要用一般过去时", true),
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let (q, _) = ack_checkpoint_for(&mut store, &[], 0, "甲乙");
        read_ack(
            &mut store, ACK_GROUP, "10:10", observed, false, false, false,
        );
        assert_eq!(
            recovered_status(&store, q).0,
            if comment { "HUMAN" } else { "READY" }
        );
        assert_eq!(ack_state(&store, q), "DUE");
        let p = store
            .get(&format!("delivery_pending:{q}"))
            .unwrap()
            .unwrap();
        assert!(!p["reader_ack_id"].is_i64());
    }
}

#[test]
fn fs_read_143_manual_received_and_please_wait_does_not_cancel_the_answer() {
    for (text, ack) in [
        ("＠甲同学 收到，稍等", true),
        ("@甲同学收到, 稍等一下～", true),
        ("＠甲同学 收到了，稍等一下", true),
        ("＠甲同学 收到 稍等！", true),
        ("＠甲同学 收到，稍等，这道题选 A", false),
        ("＠甲同学 这里填稍等一下的英文", false),
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let q = seed_answered(&store, ACK_GROUP, "甲同学", "READY", "DUE", "");
        read_ack(&mut store, ACK_GROUP, "10:10", text, false, false, false);
        assert_eq!(
            recovered_status(&store, q).0,
            if ack { "READY" } else { "HUMAN" },
            "{text}"
        );
        assert_eq!(
            ack_state(&store, q),
            if ack { "SENT" } else { "DUE" },
            "{text}"
        );
    }
}

#[test]
fn fs_delivery_057_obsolete_skipped_ack_cannot_hide_a_later_teacher_reply() {
    const BLANK: &str = "wx-blank-00000000000000000000000000000001";
    for (first, next, observed) in [
        (BLANK, "另一位同学", "收到"),
        (DASH_STUDENT, ONE_STUDENT, ONE_ACK),
    ] {
        for (status, age, expected) in [
            ("SKIPPED", 86400., "SENT"),
            ("HUMAN", 86400., "SENT"),
            ("SKIPPED", 10., "DUE"),
            ("READY", 86400., "DUE"),
        ] {
            let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
            let (old, now) = ack_checkpoint_for(&mut store, &[], 0, first);
            let key = format!("delivery_pending:{old}");
            let mut pending = store.get(&key).unwrap().unwrap();
            pending["at"] = json!(now - age);
            pending.as_object_mut().unwrap().remove("reader_after_id");
            store.put(&key, &pending).unwrap();
            store
                .connection()
                .execute(
                    "UPDATE questions SET status=? WHERE id=?",
                    params![status, old],
                )
                .unwrap();
            earlier_ack_read(&store, Some("2026-01-10T10:10:12+09:00"));
            let current = seed_answered(&store, ACK_GROUP, next, "READY", "DUE", "");
            store
                .connection()
                .execute(
                    "UPDATE questions SET created_at=?,updated_at=? WHERE id=?",
                    params![ACK_START, now, current],
                )
                .unwrap();
            read_ack(
                &mut store, ACK_GROUP, "10:10", observed, false, false, false,
            );
            assert_eq!(
                ack_state(&store, current),
                expected,
                "{status} {age} {observed}"
            );
            assert_eq!(ack_state(&store, old), "DUE");
            assert_eq!(store.get(&key).unwrap(), Some(pending));
        }
    }
}

#[test]
fn fs_delivery_058_skipped_copy_does_not_block_a_new_anchored_ack() {
    use answer_autopilot::cursor::{fingerprint::text_key, receipts};
    for (old_age, created, confirmed) in [
        (Some(86400.), ACK_START, true),
        (Some(600.), ACK_START, false),
        (Some(30.), ACK_START, false),
        (None, ACK_START, false),
        (Some(86400.), "unknown", false),
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        earlier_ack_read(&store, Some("2026-01-10T10:10:12+09:00"));
        let mut view = vec![
            json!({"side":"right","kind":"text","fingerprint":"knownparagraph","text":"known paragraph"}),
            json!({"side":"left","kind":"text","sender":"甲乙","fingerprint":"samequestion","text":"same question"}),
        ];
        let prior = seed_answered(&store, ACK_GROUP, ACK_STUDENT, "SKIPPED", "DUE", "");
        let (current, now) = ack_checkpoint_with(&mut store, &view, 2);
        store
            .connection()
            .execute(
                "UPDATE questions SET created_at=?,updated_at=? WHERE id=?",
                params![created, now, current],
            )
            .unwrap();
        let body = format!("＠{ACK_STUDENT} 收到");
        let key = format!("delivery_pending:{prior}");
        let old =
            json!({"kind":"ack","phase":"submitting","at":old_age.map(|age|now-age),"text":body});
        store.put(&key, &old).unwrap();
        view[1]["sender"] = "丙丁".into();
        view.push(json!({"side":"right","kind":"text","text":body,"fingerprint":text_key(&body)}));
        let mut screen = one_receipt_page(view);
        let result =
            receipts::find_sent(store.connection(), ACK_GROUP, &mut screen, &body, 12).unwrap();
        assert_eq!(
            result.receipt,
            confirmed.then_some(true),
            "{old_age:?} {created}"
        );
        assert_eq!(store.get(&key).unwrap(), Some(old));
    }
}

fn earlier_ack_read(store: &Store, last: Option<&str>) {
    store
        .connection()
        .execute(
            "INSERT OR REPLACE INTO groups(name,last_ok_at) VALUES(?,?)",
            params![ACK_GROUP, last],
        )
        .unwrap();
}

#[test]
fn fs_delivery_059_a_delayed_skip_requires_a_completed_read_and_the_right_recipient() {
    let before = Some("2026-01-10T10:10:12+09:00");
    for (skip_age, last_read, expected) in [
        (700., before, "SENT"),
        (600., before, "DUE"),
        (60., before, "DUE"),
        (700., Some("2026-01-10T10:08:33+09:00"), "DUE"),
        (700., None, "DUE"),
        (700., Some("unreadable"), "DUE"),
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let (old, now) = ack_checkpoint_for(&mut store, &[], 0, DASH_STUDENT);
        let key = format!("delivery_pending:{old}");
        let mut pending = store.get(&key).unwrap().unwrap();
        pending["at"] = json!(now - 86400.);
        pending.as_object_mut().unwrap().remove("reader_after_id");
        store.put(&key, &pending).unwrap();
        store
            .connection()
            .execute(
                "UPDATE questions SET status='SKIPPED',updated_at=? WHERE id=?",
                params![now - skip_age, old],
            )
            .unwrap();
        earlier_ack_read(&store, last_read);
        let unrelated = seed_answered(&store, ACK_GROUP, "路人甲", "READY", "PENDING", "");
        let current = seed_answered(&store, ACK_GROUP, ONE_STUDENT, "READY", "DUE", "");
        store
            .connection()
            .execute(
                "UPDATE questions SET created_at='2026-01-09T10:20:03+09:00' WHERE id=?",
                [unrelated],
            )
            .unwrap();
        store
            .connection()
            .execute(
                "UPDATE questions SET created_at=?,updated_at=? WHERE id=?",
                params![ACK_START, now, current],
            )
            .unwrap();
        read_ack(&mut store, ACK_GROUP, "10:10", ONE_ACK, false, false, false);
        assert_eq!(
            ack_state(&store, current),
            expected,
            "{skip_age} {last_read:?}"
        );
        assert_eq!(ack_state(&store, unrelated), "PENDING");
        assert_eq!(store.get(&key).unwrap(), Some(pending));
    }
}

#[test]
fn fs_delivery_060_skipped_submitting_ack_does_not_close_a_lookalike_before_send() {
    use answer_autopilot::cursor::fingerprint::text_key;
    for state in [
        "same",
        "clipped",
        "recorded",
        "legacy",
        "separate",
        "recorded separate",
        "prepared",
        "expired",
    ] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let (a, b, at, mut tail) = dash_case(&mut store);
        let key = format!("delivery_pending:{a}");
        if state.starts_with("recorded") {
            read_ack(
                &mut store,
                ACK_GROUP,
                "10:10",
                "＠甲乙丙丁—小同学 收到",
                false,
                false,
                false,
            );
        }
        let mut old = store.get(&key).unwrap().unwrap();
        assert_eq!(old["reader_ack_id"].is_i64(), state.starts_with("recorded"));
        if state == "legacy" {
            old.as_object_mut().unwrap().remove("reader_after_id");
        }
        if state == "prepared" {
            old["phase"] = "prepared".into();
        }
        if state == "expired" {
            old["at"] = json!(at - 86400.);
            earlier_ack_read(&store, Some("2026-01-10T10:10:12+09:00"));
        }
        store.put(&key, &old).unwrap();
        store
            .connection()
            .execute(
                "UPDATE questions SET status='SKIPPED',updated_at=? WHERE id=?",
                params![old["at"].as_f64(), a],
            )
            .unwrap();
        store
            .connection()
            .execute(
                "UPDATE questions SET created_at=?,updated_at=? WHERE id=?",
                params![ACK_START, at, b],
            )
            .unwrap();
        if state == "clipped" {
            tail.clear();
        }
        if state.ends_with("separate") {
            tail.push(json!({"side":"left","kind":"text","fingerprint":"anothermessage"}));
        }
        tail.push(json!({"side":"right","kind":"text","fingerprint":text_key(ONE_ACK)}));
        let mut ui = MockWindow::new(at + 30.);
        ui.before["tail"] = json!(tail);
        ui.recovered.push_back(Some(true));
        let mut settings = cfg();
        settings.ack_text = ACK_BODY;
        delivery::send_due(store.connection_mut(), &mut ui, ACK_GROUP, &settings, None).unwrap();
        assert_eq!(
            ui.sent_clicks,
            usize::from(matches!(state, "same" | "clipped" | "recorded" | "legacy")),
            "{state}"
        );
        assert_eq!(ack_state(&store, b), "SENT");
        assert_eq!(store.get(&key).unwrap(), Some(old));
    }
}

#[test]
fn fs_delivery_061_a_ticket_with_its_own_submission_is_not_a_bare_ack_waiter() {
    const BLANK: &str = "wx-blank-00000000000000000000000000000001";
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let (old, now) = ack_checkpoint_for(&mut store, &[], 0, BLANK);
    let key = format!("delivery_pending:{old}");
    let mut pending = store.get(&key).unwrap().unwrap();
    pending["at"] = json!(now - 86400.);
    pending.as_object_mut().unwrap().remove("reader_after_id");
    store.put(&key, &pending).unwrap();
    store
        .connection()
        .execute(
            "UPDATE questions SET status='SKIPPED',updated_at=? WHERE id=?",
            params![now - 86400., old],
        )
        .unwrap();
    earlier_ack_read(&store, Some("2026-01-10T10:10:12+09:00"));
    let (other, _) = ack_checkpoint_for(&mut store, &[], 0, "路人甲");
    store
        .connection()
        .execute(
            "UPDATE questions SET created_at='2026-01-09T10:11:30+09:00' WHERE id=?",
            [other],
        )
        .unwrap();
    let current = seed_answered(&store, ACK_GROUP, "另一位同学", "READY", "DUE", "");
    store
        .connection()
        .execute(
            "UPDATE questions SET created_at=?,updated_at=? WHERE id=?",
            params![ACK_START, now, current],
        )
        .unwrap();
    read_ack(&mut store, ACK_GROUP, "10:10", "收到", false, false, false);
    assert_eq!(ack_state(&store, current), "SENT");
    assert_eq!(ack_state(&store, other), "DUE");
    assert_eq!(store.get(&key).unwrap(), Some(pending));
}

#[test]
fn fs_delivery_062_only_valid_consumed_blank_proof_releases_a_new_teacher_ack() {
    const BLANK: &str = "wx-blank-00000000000000000000000000000001";
    for state in ["valid", "recalled", "wrong text", "wrong group", "quoted"] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let tail = [
            json!({"side":"left","kind":"text","sender":BLANK,"fingerprint":"syntheticcontext"}),
            json!({"side":"left","kind":"text","sender":BLANK,"fingerprint":"syntheticquestion"}),
        ];
        let (old, now) = ack_checkpoint_for(&mut store, &tail, 2, BLANK);
        let key = format!("delivery_pending:{old}");
        read_ack(
            &mut store,
            ACK_GROUP,
            "10:10",
            "＠ 收到",
            false,
            false,
            false,
        );
        let pending = store.get(&key).unwrap().unwrap();
        let mid = pending["reader_ack_id"].as_i64().unwrap();
        let db = store.connection();
        db.execute(
            "UPDATE questions SET status='SKIPPED',updated_at=? WHERE id=?",
            params![now, old],
        )
        .unwrap();
        let change = match state {
            "recalled" => "role='human'",
            "wrong text" => "text='另外一段'",
            "wrong group" => "group_name='另一群'",
            "quoted" => "quote='{}'",
            _ => "role='self'",
        };
        db.execute(&format!("UPDATE messages SET {change} WHERE id=?"), [mid])
            .unwrap();
        let current = seed_answered(&store, ACK_GROUP, "另一位同学", "READY", "DUE", "");
        db.execute(
            "UPDATE questions SET created_at=?,updated_at=? WHERE id=?",
            params![ACK_START, now, current],
        )
        .unwrap();
        db.execute("INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,role,question_id,seen_at) VALUES(?,'left','另一位同学','text','nextquestion','next question','student',?,?)", params![ACK_GROUP,current,ACK_SEEN]).unwrap();
        read_ack(&mut store, ACK_GROUP, "10:10", "收到", false, false, false);
        assert_eq!(
            ack_state(&store, current),
            if state == "valid" { "SENT" } else { "DUE" },
            "{state}"
        );
        assert_eq!(store.get(&key).unwrap(), Some(pending), "{state}");
    }
}

#[test]
fn fs_delivery_052_one_ack_bubble_cannot_confirm_two_students() {
    use answer_autopilot::cursor::fingerprint::text_key;
    for (extra, dropped) in [(false, 0), (true, 0), (false, 1), (false, 2)] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let (a, b, at, mut tail) = dash_case(&mut store);
        let mut ui = MockWindow::new(at + 2.);
        ui.recovered.push_back(Some(true));
        delivery::send_due(store.connection_mut(), &mut ui, ACK_GROUP, &cfg(), None).unwrap();
        assert_eq!(ui.sent_clicks, 0);
        assert_eq!(ack_state(&store, a), "SENT");
        assert_eq!(ack_state(&store, b), "DUE");
        if extra {
            // After the claimed bubble a real second teacher reply is independent.
            tail.push(json!({"side":"right","kind":"text","fingerprint":text_key("＠甲乙丙丁—小同学 收到")}));
        }
        tail.push(json!({"side":"right","kind":"text","fingerprint":text_key(ONE_ACK)}));
        let mut ui = MockWindow::new(at + 30.);
        tail.drain(..dropped);
        ui.before["tail"] = json!(tail);
        ui.recovered.push_back(Some(true));
        let mut settings = cfg();
        settings.ack_text = ACK_BODY;
        delivery::send_due(store.connection_mut(), &mut ui, ACK_GROUP, &settings, None).unwrap();
        assert_eq!(ui.sent_clicks, usize::from(!extra));
        assert_eq!(ack_state(&store, b), "SENT");
        let entries = ledger::recent(store.connection(), ACK_GROUP, 10).unwrap();
        assert_eq!(entries.len(), if extra { 1 } else { 2 });
        assert_eq!(entries[0]["question_id"], a);
        if !extra {
            assert_eq!(entries[1]["question_id"], b);
            assert_eq!(entries[1]["text"], "＠甲乙丙丁一小同学 收到");
        }
    }
}

#[test]
fn fs_read_052_readback_does_not_credit_the_other_blank_recipient() {
    let first = "wx-blank-00000000000000000000000000000001";
    let second = "wx-blank-00000000000000000000000000000002";
    for observed in ["＠ 收到", "收到"] {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let tail = [
            json!({"side":"left","kind":"text","sender":first,"fingerprint":"syntheticcontext"}),
            json!({"side":"left","kind":"text","sender":first,"fingerprint":"syntheticquestion"}),
        ];
        let (qid, at) = ack_checkpoint_for(&mut store, &tail, 2, first);
        let next = seed_answered(&store, ACK_GROUP, second, "READY", "DUE", "");
        read_ack(
            &mut store, ACK_GROUP, "10:10", observed, false, false, false,
        );
        let state = |store: &Store, id| {
            store
                .connection()
                .query_row("SELECT ack_state FROM questions WHERE id=?", [id], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap()
        };
        assert_eq!(state(&store, next), "DUE");
        let pending = store
            .get(&format!("delivery_pending:{qid}"))
            .unwrap()
            .unwrap();
        let proven = observed.starts_with('＠');
        assert_eq!(pending["reader_ack_id"].is_i64(), proven);
        let mut ui = MockWindow::new(at + 30.);
        let result = delivery::send_due(store.connection_mut(), &mut ui, ACK_GROUP, &cfg(), None);
        assert_eq!(result.is_ok(), proven);
        assert_eq!(ui.sent_clicks, 0);
        assert_eq!(state(&store, qid), if proven { "SENT" } else { "DUE" });
        assert_eq!(state(&store, next), "DUE");
        let entries = ledger::recent(store.connection(), ACK_GROUP, 10).unwrap();
        assert_eq!(entries.len(), usize::from(proven));
        if proven {
            assert_eq!(entries[0]["question_id"], qid);
        }
    }
}

fn read_ack(
    store: &mut Store,
    group: &str,
    clock: &str,
    text: &str,
    first: bool,
    cut: bool,
    multiple: bool,
) {
    use answer_autopilot::cursor::fingerprint::text_key;
    let mut view = vec![];
    if !clock.is_empty() {
        view.push(json!({"side":"center","kind":"text","text":clock,"fingerprint":text_key(clock),"cut":false}));
    }
    let bubble =
        json!({"side":"right","kind":"text","text":text,"fingerprint":text_key(text),"cut":cut});
    view.push(bubble.clone());
    if multiple {
        view.push(bubble);
    }
    ingest_ack_view(store, group, &view, first);
}

fn ingest_ack_view(store: &mut Store, group: &str, view: &[Value], first: bool) {
    use answer_autopilot::cursor::{
        read_anchor::Changes, reader_data, reader_roles::TeacherMemory,
    };
    struct NoMaterial;
    impl reader_data::Material for NoMaterial {
        fn photo(
            &mut self,
            _: &rusqlite::Connection,
            _: usize,
        ) -> delivery::Result<(String, Option<String>)> {
            Ok(("合成图片".into(), None))
        }
        fn save_thumb(&mut self, _: usize, _: i64) {}
        fn teacher_ack(&mut self, _: &str) -> Option<bool> {
            panic!("local intent disabled")
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut settings = answer_autopilot::config::Settings::load(dir.path());
    settings.values["local_intent_enabled"] = json!(false);
    settings.values["ack_text"] = ACK_BODY.into();
    settings.values["reply_prefix"] = cfg().reply_prefix.into();
    reader_data::ingest(
        store.connection_mut(),
        &mut TeacherMemory::default(),
        &settings,
        group,
        view,
        first,
        ACK_SEEN,
        ledger::event_timestamp(ACK_SEEN).unwrap(),
        &mut NoMaterial,
        &mut Changes::default(),
    )
    .unwrap();
}
fn recover_ack(store: &mut Store, qid: i64, now: f64, confirmed: bool) {
    let mut ui = MockWindow::new(now);
    ui.iso = ACK_SEEN.into();
    let mut settings = cfg();
    settings.ack_text = ACK_BODY;
    let result = delivery::send_due(store.connection_mut(), &mut ui, ACK_GROUP, &settings, None);
    assert_eq!(
        ui.sent_clicks, 0,
        "never submit a second time while settling unknown"
    );
    assert_eq!(result.is_ok(), confirmed, "unexpected recovery: {result:?}");
    let ack: String = store
        .connection()
        .query_row("SELECT ack_state FROM questions WHERE id=?", [qid], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(ack, if confirmed { "SENT" } else { "DUE" });
    let receipts = ledger::recent(store.connection(), ACK_GROUP, 10).unwrap();
    assert_eq!(receipts.len(), usize::from(confirmed));
    if confirmed {
        assert_eq!(
            receipts[0]["text"],
            format!("\u{ff20}{ACK_STUDENT} {ACK_BODY}")
        );
        assert!(
            store
                .get(&format!("delivery_pending:{qid}"))
                .unwrap()
                .is_none()
        );
    } else {
        assert!(
            store
                .get(&format!("delivery_pending:{qid}"))
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn fs_delivery_012_short_ack_reader_exact_new_clock_recovers_without_resend() {
    // These are new right bubbles, not fuzzy nickname aliases or old receipts.
    for prefix in ["@", "\u{ff20}"] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
        let (qid, at) = ack_checkpoint(&mut store);
        read_ack(
            &mut store,
            ACK_GROUP,
            "10:10",
            &format!("{prefix}{ACK_STUDENT}{ACK_BODY}"),
            false,
            false,
            false,
        );
        recover_ack(&mut store, qid, at + 30.0, true);
    }

    // Without an OCR-visible @, require the entire pre-send capture in the
    // same selected sequence before the new receipt, not just a DB boundary.
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
    let (qid, at) = ack_checkpoint(&mut store);
    let key = format!("delivery_pending:{qid}");
    let mut pending = store.get(&key).unwrap().unwrap();
    let a = json!({"side":"right","kind":"text","text":"example context first","fingerprint":"examplecontextfirst"});
    let b = json!({"side":"right","kind":"text","text":"example context second","fingerprint":"examplecontextsecond"});
    pending["before"]["tail"] = json!([a.clone(), b.clone()]);
    store.put(&key, &pending).unwrap();
    ingest_ack_view(
        &mut store,
        ACK_GROUP,
        &[
            a,
            b,
            json!({"side":"center","kind":"text","text":"10:10","fingerprint":"1010"}),
            json!({"side":"right","kind":"text","text":format!("{ACK_STUDENT}{ACK_BODY}"),"fingerprint":format!("fixtureone{ACK_BODY}")}),
        ],
        false,
    );
    recover_ack(&mut store, qid, at + 30.0, true);
}

#[test]
fn fs_delivery_013_short_ack_ambiguous_or_absent_reader_bubbles_do_not_confirm() {
    let exact = format!("@{ACK_STUDENT}{ACK_BODY}");
    let wrong_name = format!("@FixtureOn{ACK_BODY}");
    let no_at = format!("{ACK_STUDENT}{ACK_BODY}");
    for (group, clock, text, first, cut, duplicate) in [
        (ACK_GROUP, "10:10", wrong_name.as_str(), false, false, false),
        (ACK_GROUP, "10:10", ACK_BODY, false, false, false),
        (ACK_GROUP, "10:10", no_at.as_str(), false, false, false),
        (
            "fixture-other-group",
            "10:10",
            exact.as_str(),
            false,
            false,
            false,
        ),
        (ACK_GROUP, "10:09", exact.as_str(), false, false, false),
        (ACK_GROUP, "10:11", exact.as_str(), false, false, false),
        (ACK_GROUP, "", exact.as_str(), false, false, false),
        (ACK_GROUP, "10:10", exact.as_str(), true, false, false),
        (ACK_GROUP, "10:10", exact.as_str(), false, true, false),
        (ACK_GROUP, "10:10", exact.as_str(), false, false, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
        let (qid, at) = ack_checkpoint(&mut store);
        read_ack(&mut store, group, clock, text, first, cut, duplicate);
        recover_ack(&mut store, qid, at + 30.0, false);
    }
    // A fresh read of a receipt already in the group's DB during the same minute
    // is not proof of this attempt: duplicates may be re-read old bubbles.
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
    let (qid, at) = ack_checkpoint(&mut store);
    store.connection().execute(
        "INSERT INTO messages(group_name,side,kind,text,role,seen_at) VALUES(?,'right','text',?,'self',?)",
        params![ACK_GROUP, exact, ACK_START],
    ).unwrap();
    read_ack(&mut store, ACK_GROUP, "10:10", &exact, false, false, false);
    recover_ack(&mut store, qid, at + 30.0, false);

    // The reader's previous boundary must cover the actual pre-send capture.
    // A late reader may replay an old ACK in the same minute, even if it has
    // never been recorded in the DB. Mere new insertion and time are not proof.
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
    let (qid, at) = ack_checkpoint(&mut store);
    let key = format!("delivery_pending:{qid}");
    let mut pending = store.get(&key).unwrap().unwrap();
    pending["before"]["tail"][0]["fingerprint"] = json!("laterunreadanchor");
    store.put(&key, &pending).unwrap();
    read_ack(&mut store, ACK_GROUP, "10:10", &exact, false, false, false);
    recover_ack(&mut store, qid, at + 30.0, false);

    // Even if the old capture is identifiable, an ACK that occurs before
    // the actual pre-send boundary is not evidence of the new submission.
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
    let (qid, at) = ack_checkpoint(&mut store);
    let key = format!("delivery_pending:{qid}");
    let mut pending = store.get(&key).unwrap().unwrap();
    let a = json!({"side":"right","kind":"text","text":"example context first","fingerprint":"examplecontextfirst"});
    let b = json!({"side":"right","kind":"text","text":"example context second","fingerprint":"examplecontextsecond"});
    pending["before"]["tail"] = json!([a.clone(), b.clone()]);
    store.put(&key, &pending).unwrap();
    ingest_ack_view(
        &mut store,
        ACK_GROUP,
        &[
            json!({"side":"center","kind":"text","text":"10:10","fingerprint":"1010"}),
            json!({"side":"right","kind":"text","text":exact,"fingerprint":format!("fixtureone{ACK_BODY}")}),
            a,
            b,
        ],
        false,
    );
    recover_ack(&mut store, qid, at + 30.0, false);

    // No observation at all remains unknown rather than marking an unsent ACK.
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
    let (qid, at) = ack_checkpoint(&mut store);
    recover_ack(&mut store, qid, at + 30.0, false);
}

#[test]
fn fs_delivery_021_short_ack_across_reader_watermark() {
    use answer_autopilot::cursor::{
        fingerprint::text_key,
        receipts::{self, ChatPage, Pages},
    };
    struct Screen(Option<ChatPage>);
    impl Pages for Screen {
        fn page(&mut self, _: usize) -> delivery::Result<Option<ChatPage>> {
            Ok(self.0.take())
        }
        fn content_shift(&mut self, _: usize, _: usize) -> delivery::Result<Option<i32>> {
            panic!("one screen")
        }
    }
    let bubble = |side: &str, kind: &str, sender: &str, text: &str| json!({"side":side,"kind":kind,"sender":sender,"text":text,"fingerprint":text_key(text)});
    let body = format!("＠{ACK_STUDENT} {ACK_BODY}");
    for case in [
        "adjacent",
        "student",
        "new clock",
        "left only",
        "right gap",
        "staff",
        "old",
        "old in database",
        "weak anchor",
        "late preparation",
        "same body answer",
        "recipient",
        "known",
        "ambiguous",
        "wrong text",
        "wrong anchor",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("synthetic.db")).unwrap();
        let mut tail = vec![
            bubble("right", "text", "", "first synthetic explanation"),
            bubble("right", "text", "", "second synthetic explanation"),
            bubble("left", "image", "甲", "capture thumbnail"),
            bubble("left", "text", "甲", "synthetic student question"),
        ];
        if case == "left only" {
            tail.drain(..2);
        }
        if case == "weak anchor" {
            for (row, letter) in tail.iter_mut().zip(["a", "b", "image", "c"]) {
                row["fingerprint"] = json!(letter);
            }
        }
        let stored = tail.len() - 2;
        let (qid, at) = ack_checkpoint_with(&mut store, &tail, stored);
        let mut delta = tail[stored..].to_vec();
        delta[0]["sender"] = json!("乙");
        delta[0]["fingerprint"] = json!("originalcachefingerprint");
        delta[1]["sender"] = json!("乙");
        let ack = bubble("right", "text", "", &body);
        match case {
            "student" => delta.push(bubble("left", "text", "丙", "one more question")),
            "new clock" => delta.push(bubble("center", "text", "", "10:10")),
            "staff" => delta.push(bubble("left", "text", "合成助教", "manual reply")),
            "right gap" => delta.push(bubble("right", "text", "", "another outgoing message")),
            "known" => store
                .put(
                    &format!("sender_labels:{ACK_GROUP}"),
                    &json!([["label1", "甲"], ["label2", "乙"]]),
                )
                .unwrap(),
            "old" | "old in database" => {
                store
                    .connection()
                    .execute(
                        "INSERT INTO messages(group_name,side,kind,text,role,seen_at)
                    VALUES(?,'right','text',?,'self','2026-01-10T10:10:05+09:00')",
                        params![ACK_GROUP, body],
                    )
                    .unwrap();
            }
            "ambiguous" => delta.extend(tail.clone()),
            "wrong text" => delta[1]["fingerprint"] = json!("differentquestion"),
            "wrong anchor" => {
                store
                    .connection()
                    .execute(
                        "UPDATE messages SET fingerprint='differentanchor' WHERE fingerprint=?",
                        [tail[0]["fingerprint"].as_str().unwrap()],
                    )
                    .unwrap();
            }
            "same body answer" | "late preparation" => {
                let key = format!("delivery_pending:{qid}");
                let mut intent = store.get(&key).unwrap().unwrap();
                if case == "late preparation" {
                    intent["at"] = json!(ledger::event_timestamp(ACK_SEEN).unwrap() + 1.);
                } else {
                    intent["kind"] = json!("answer");
                }
                store.put(&key, &intent).unwrap();
            }
            _ => {}
        }
        delta.push(if case == "recipient" {
            bubble("right", "text", "", "＠FixtureTwo 收到")
        } else {
            ack.clone()
        });
        let mut visible = tail[..stored].to_vec();
        if case == "wrong anchor" {
            visible[0]["fingerprint"] = json!("differentanchor");
        }
        if case == "old" {
            visible.insert(0, ack);
        }
        visible.extend(delta.iter().cloned());
        let mut screen = Screen(Some(ChatPage {
            rows: visible,
            chat: Default::default(),
        }));
        // The screen source has no timestamp. Exercise that boundary through intake below.
        if case != "late preparation" {
            let found =
                receipts::find_sent(store.connection(), ACK_GROUP, &mut screen, &body, 12).unwrap();
            assert_eq!(
                found.receipt,
                (case == "adjacent").then_some(true),
                "screen: {case}"
            );
        }
        ingest_ack_view(&mut store, ACK_GROUP, &delta, false);
        let confirmed = matches!(case, "adjacent" | "student" | "new clock");
        let pending = store
            .get(&format!("delivery_pending:{qid}"))
            .unwrap()
            .unwrap();
        assert_eq!(
            pending["reader_ack_id"].is_i64(),
            confirmed,
            "reader: {case}"
        );
        if case != "same body answer" {
            recover_ack(&mut store, qid, at + 30., confirmed);
        }
    }
}

#[test]
fn fs_delivery_035_supplement_keeps_the_group_reserved_until_receipt_resumes() {
    let s = Store::open(std::path::Path::new(":memory:")).unwrap();
    let first = seed_answered(&s, "甲群", "学生甲", "SENDING", "SENT", "上。下。");
    let receipt = seed_answered(&s, "甲群", "学生乙", "COLLECTING", "DUE", "");
    let other = seed_answered(&s, "乙群", "学生乙", "ANSWERED", "SENT", "合成。");
    let db = s.connection();
    db.execute("UPDATE questions SET sent_segments=1 WHERE id=?", [first])
        .unwrap();
    let groups = ["甲群", "乙群"].map(str::to_string);
    let jobs = queue::jobs(db, &groups, 2030., 0., true).unwrap();
    assert_eq!(jobs["甲群"]["row"]["id"], first);
    db.execute(
        "INSERT INTO kv VALUES(?,?)",
        params![
            format!("delivery_pending:{receipt}"),
            r#"{"phase":"submitting","kind":"ack","index":0}"#
        ],
    )
    .unwrap();
    for summary in [false, true] {
        let held = queue::schedule(db, &groups, 2030., 0., summary).unwrap();
        assert!(!held.ready.contains_key("甲群"));
        assert!(!held.due.contains_key("甲群"));
        assert_eq!(held.ready["乙群"]["row"]["id"], other);
    }
    db.execute("UPDATE questions SET status='READY' WHERE id=?", [receipt])
        .unwrap();
    let ready = queue::jobs(db, &groups, 2150., 0., false).unwrap();
    assert_eq!(ready["甲群"]["row"]["id"], receipt);
    assert_eq!(ready["甲群"]["kind"], "ack");
}

#[test]
fn fs_delivery_034_pending_receipt_owns_group_during_readback_and_backoff() {
    let s = Store::open(std::path::Path::new(":memory:")).unwrap();
    let first = seed_answered(&s, "甲群", "学生甲", "SENDING", "SENT", "一。二。");
    let receipt = seed_answered(&s, "甲群", "学生乙", "READY", "DUE", "");
    let third = seed_answered(&s, "甲群", "学生丙", "READY", "DUE", "");
    let other = seed_answered(&s, "乙群", "学生乙", "ANSWERED", "SENT", "合成。");
    let db = s.connection();
    db.execute("UPDATE questions SET sent_segments=1 WHERE id=?", [first])
        .unwrap();
    db.execute(
        "INSERT INTO kv VALUES(?,?)",
        params![
            format!("delivery_pending:{receipt}"),
            r#"{"phase":"submitting","kind":"ack"}"#
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO kv VALUES(?,?)",
        params![
            format!("delivery_retry:{receipt}"),
            r#"{"retry_at":2030.0}"#
        ],
    )
    .unwrap();
    let groups = ["甲群", "乙群"].map(str::to_string);
    for summary in [false, true] {
        let earlier = queue::schedule(db, &groups, 2029., 300., summary).unwrap();
        assert_eq!(earlier.due["甲群"], 2030.);
        assert!(!earlier.ready.contains_key("甲群"));
        assert_eq!(earlier.ready["乙群"]["row"]["id"], other);
        let due = queue::schedule(db, &groups, 2030., 300., summary).unwrap();
        assert_eq!(due.ready["甲群"]["row"]["id"], receipt);
    }
    db.execute(
        "DELETE FROM kv WHERE key=?",
        [format!("delivery_pending:{receipt}")],
    )
    .unwrap();
    db.execute(
        "UPDATE questions SET ack_state='SENT' WHERE id=?",
        [receipt],
    )
    .unwrap();
    let ready = queue::jobs(db, &groups, 2031., 300., true).unwrap();
    assert_eq!(ready["甲群"]["row"]["id"], third);
}

#[test]
fn fs_delivery_053_waiting_on_work_without_a_due_send_still_holds_its_student() {
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let groups = ["合成甲群".to_owned(), "合成乙群".to_owned()];
    let first = seed_answered(&store, &groups[0], "甲", "COLLECTING", "PENDING", "");
    let later = seed_answered(&store, &groups[0], "甲", "READY", "DUE", "");
    let other = seed_answered(&store, &groups[0], "乙", "CLASSIFIED", "DUE", "");
    let other_group = seed_answered(&store, &groups[1], "甲", "READY", "DUE", "");
    let db = store.connection();
    for (status, ack) in [
        ("COLLECTING", "PENDING"),
        ("COLLECTING", "DUE"),
        ("READY", "PENDING"),
        ("CLASSIFYING", "SENT"),
        ("NEEDS_CONTEXT", "SENT"),
        ("CLASSIFIED", "SENT"),
        ("ANSWERING", "FAILED"),
    ] {
        db.execute(
            "UPDATE questions SET status=?,ack_state=? WHERE id=?",
            params![status, ack, first],
        )
        .unwrap();
        for summary in [true, false] {
            let ready = queue::jobs(db, &groups, 2000., 300., summary).unwrap();
            assert_eq!(
                ready[&groups[0]]["row"]["id"], other,
                "earlier {status} {ack}"
            );
            assert_eq!(ready[&groups[1]]["row"]["id"], other_group);
        }
    }
    db.execute("UPDATE questions SET ack_state='SENT' WHERE id=?", [other])
        .unwrap();
    let only = std::slice::from_ref(&groups[0]);
    assert_eq!(queue::next_due(db, only, 2000., 300.).unwrap(), None);
    for done in ["SENT", "HUMAN", "IGNORED", "FAILED", "SKIPPED"] {
        db.execute(
            "UPDATE questions SET status=? WHERE id=?",
            params![done, first],
        )
        .unwrap();
        let ready = queue::jobs(db, only, 2000., 300., false).unwrap();
        assert_eq!(ready[&groups[0]]["row"]["id"], later);
    }
}

#[test]
fn fs_delivery_031_ack_between_paragraphs_keeps_same_student_and_readback_serial() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let a = seed_answered(&store, "甲群", "学生甲", "SENDING", "SENT", "合成甲。");
    let second = seed_answered(&store, "甲群", "学生乙", "ANSWERED", "SENT", "合成乙。");
    let same = seed_answered(&store, "甲群", "学生甲", "READY", "DUE", "");
    let other = seed_answered(&store, "甲群", "学生丙", "CLASSIFYING", "DUE", "");
    let db = store.connection();
    db.execute("UPDATE questions SET sent_segments=1 WHERE id=?", [a])
        .unwrap();
    let groups = ["甲群".to_owned()];
    let key = format!("delivery_pending:{a}");
    db.execute(
        "INSERT INTO kv(key,value) VALUES(?,?)",
        params![key, r#"{"posted":true}"#],
    )
    .unwrap();
    for summary in [true, false] {
        let ready = queue::schedule(db, &groups, 2000., 300., summary)
            .unwrap()
            .ready;
        assert_eq!(
            ready["甲群"]["row"]["id"], a,
            "finish previous readback before ack"
        );
    }
    db.execute(
        "INSERT INTO kv(key,value) VALUES(?,?)",
        params![format!("delivery_retry:{a}"), r#"{"retry_at":2005.0}"#],
    )
    .unwrap();
    assert!(
        queue::jobs(db, &groups, 2001., 300., true)
            .unwrap()
            .is_empty()
    );
    db.execute("DELETE FROM kv WHERE key=?", [key]).unwrap();
    assert_eq!(
        queue::jobs(db, &groups, 2001., 300., true).unwrap()["甲群"]["row"]["id"],
        other
    );
    queue::yielded(store.connection_mut(), "甲群", 10., 2000.).unwrap();
    let db = store.connection();
    let jobs = |time| {
        queue::schedule(db, &groups, time, 300., true)
            .unwrap()
            .ready
    };
    assert!(jobs(2009.99).is_empty());
    let due = jobs(2010.);
    assert_eq!(due["甲群"]["kind"], "ack");
    assert_eq!(due["甲群"]["row"]["id"], other);
    db.execute("UPDATE questions SET ack_state='SENT' WHERE id=?", [other])
        .unwrap();
    let next = jobs(2010.);
    assert_eq!(next["甲群"]["row"]["id"], a);
    assert_ne!(next["甲群"]["row"]["id"], second);
    db.execute("UPDATE questions SET status='SENT' WHERE id=?", [a])
        .unwrap();
    assert_eq!(jobs(2010.)["甲群"]["row"]["id"], second);
    db.execute(
        "UPDATE questions SET status='SENDING',sent_segments=1 WHERE id=?",
        [second],
    )
    .unwrap();
    assert_eq!(jobs(2010.)["甲群"]["row"]["id"], same);
    db.execute("UPDATE questions SET ack_state='SENT' WHERE id=?", [same])
        .unwrap();
    assert_eq!(jobs(2010.)["甲群"]["row"]["id"], second);
}
#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_delivery_032_other_groups_get_turns_even_with_an_older_long_answer() {
    use answer_autopilot::cursor::kernel::{select_job, send_turn};
    use std::collections::BTreeMap;
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let groups = ["甲群", "乙群", "丙群"].map(str::to_string);
    for (i, g) in groups.iter().enumerate() {
        let id = seed_answered(&store, g, "学生", "SENDING", "SENT", "合成讲解。");
        store
            .connection()
            .execute(
                "UPDATE questions SET sent_segments=1, created_at=? WHERE id=?",
                params![format!("2026-12-01T10:0{i}:00+09:00"), id],
            )
            .unwrap();
    }
    let mut ran = BTreeMap::new();
    let mut served = vec![];
    for turn in 0usize..12 {
        let now = 2000. + turn as f64 * 30.;
        let ready = queue::schedule(store.connection(), &groups, now, 300., true)
            .unwrap()
            .ready;
        let (selected, send, _) = send_turn(
            select_job(&[], &ready, &ran),
            &ready,
            &served[turn.saturating_sub(3)..],
        )
        .unwrap();
        assert!(send);
        let g = selected.strip_prefix("send:").unwrap();
        served.push(g.to_owned());
        let entry = ran.entry(g.to_owned()).or_default();
        entry.0 = now;
        entry.1 += 1;
        queue::yielded(store.connection_mut(), g, 5., now).unwrap();
    }
    for round in served.chunks_exact(3) {
        assert!(groups.iter().all(|g| round.contains(g)));
    }
    let ack = seed_answered(&store, "甲群", "另一位", "READY", "DUE", "");
    let ready = queue::schedule(store.connection(), &groups, 3000., 300., true)
        .unwrap()
        .ready;
    assert_eq!(
        send_turn(Some(("send:乙群".into(), true)), &ready, &served[9..])
            .unwrap()
            .0,
        "send:甲群"
    );
    assert_eq!(
        queue::next_job(store.connection_mut(), &groups, 3000., 300.)
            .unwrap()
            .unwrap()["row"]["id"],
        ack
    );
}

#[test]
fn fs_delivery_014_tickets_keep_their_order_in_a_group_and_a_retry_wait_lets_only_acks_through() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    let group = |name: &str| vec![name.to_owned()];
    let started = |id: i64, at: &str| {
        db.execute(
            "UPDATE questions SET created_at=? WHERE id=?",
            params![at, id],
        )
        .unwrap();
    };
    let ready_in = |name: &str| {
        queue::schedule(db, &group(name), 2000.0, 300.0, true)
            .unwrap()
            .ready
    };
    // A later receipt does not precede the earlier answer's first paragraph.
    let answer = seed_answered(&store, "群A", "合成学生甲", "ANSWERED", "SENT", "第一段。");
    let other = seed_answered(&store, "群A", "合成学生丙", "ANSWERED", "SENT", "第一段。");
    let ack = seed_answered(&store, "群A", "合成学生乙", "READY", "DUE", "");
    let ready = ready_in("群A");
    assert_eq!(ready["群A"]["kind"], "answer");
    assert_eq!(ready["群A"]["row"]["id"], answer);
    // An answer part-way sent goes on first for that same student.
    db.execute(
        "UPDATE questions SET student='合成学生甲' WHERE id=?",
        [ack],
    )
    .unwrap();
    db.execute(
        "UPDATE questions SET status='SENDING',sent_segments=1 WHERE id=?",
        [answer],
    )
    .unwrap();
    assert_eq!(ready_in("群A")["群A"]["row"]["id"], answer);
    // A different student's receipt is due between paragraphs.
    db.execute(
        "UPDATE questions SET student='合成学生乙' WHERE id=?",
        [ack],
    )
    .unwrap();
    assert_eq!(ready_in("群A")["群A"]["row"]["id"], ack);
    // While it waits to retry, only the “收到” may go out; the other answer does not start.
    db.execute(
        "INSERT INTO kv(key,value) VALUES(?,?)",
        params![
            format!("delivery_retry:{answer}"),
            r#"{"attempts":1,"retry_at":2300.0}"#
        ],
    )
    .unwrap();
    let ready = ready_in("群A");
    assert_eq!(ready["群A"]["kind"], "ack");
    assert_eq!(ready["群A"]["row"]["id"], ack);
    db.execute("UPDATE questions SET ack_state='SENT' WHERE id=?", [ack])
        .unwrap();
    assert!(ready_in("群A").is_empty(), "{other} must not start");
    db.execute("DELETE FROM kv WHERE key LIKE 'delivery_retry:%'", [])
        .unwrap();
    db.execute(
        "UPDATE questions SET status='SENT' WHERE id IN (?,?)",
        [answer, other],
    )
    .unwrap();

    // Across groups: any “收到” first, then the ticket that started earliest.
    let b = seed_answered(&store, "群B", "合成学生丙", "ANSWERED", "SENT", "第一段。");
    let c = seed_answered(&store, "群C", "合成学生丁", "ANSWERED", "SENT", "第一段。");
    started(answer, "2026-12-01T10:05:00+09:00");
    started(b, "2026-12-01T10:02:00+09:00");
    started(c, "2026-12-01T10:03:00+09:00");
    let groups = ["群A", "群B", "群C"].map(str::to_owned);
    let pick = || {
        let ready = queue::schedule(db, &groups, 2000.0, 300.0, true)
            .unwrap()
            .ready;
        queue::pick(&ready).map(str::to_owned)
    };
    db.execute("UPDATE questions SET ack_state='DUE' WHERE id=?", [ack])
        .unwrap();
    assert_eq!(pick().as_deref(), Some("群A"), "the due “收到” goes first");
    db.execute("UPDATE questions SET ack_state='SENT' WHERE id=?", [ack])
        .unwrap();
    assert_eq!(pick().as_deref(), Some("群B"), "then the earliest ticket");
    // A regenerated answer counts from its restart.
    let restart = ledger::event_timestamp_value(&json!("2026-12-01T10:04:00+09:00")).unwrap();
    db.execute(
        "INSERT INTO kv(key,value) VALUES(?,?)",
        params![format!("deadline_from:{b}"), restart.to_string()],
    )
    .unwrap();
    assert_eq!(pick().as_deref(), Some("群C"));
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_delivery_015_a_send_turn_goes_to_the_most_urgent_group_and_reads_keep_theirs() {
    use answer_autopilot::cursor::kernel::urgent_send;
    let sends = |jobs: &[(&str, &str, f64)]| {
        jobs.iter()
            .map(|(g, kind, since)| ((*g).to_owned(), json!({"kind":kind,"since":since,"row":{}})))
            .collect::<serde_json::Map<String, Value>>()
    };
    let ready = sends(&[("群A", "answer", 100.0), ("群B", "ack", 300.0)]);
    // The rotation chose 群A's turn; the due “收到” in 群B is sent with it.
    assert_eq!(
        urgent_send(Some(("send:群A".into(), true)), &ready),
        Some(("send:群B".into(), true, Some("群A".into())))
    );
    let ready = sends(&[("群A", "answer", 300.0), ("群B", "answer", 100.0)]);
    assert_eq!(
        urgent_send(Some(("send:群A".into(), true)), &ready),
        Some(("send:群B".into(), true, Some("群A".into())))
    );
    // Reads and context jobs are left as chosen.
    for job in ["read:群A", "context"] {
        assert_eq!(
            urgent_send(Some((job.into(), false)), &ready),
            Some((job.into(), false, None))
        );
    }
    assert_eq!(urgent_send(None, &ready), None);
}
