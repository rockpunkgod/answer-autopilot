//! One owner for the Windows chat window. Model jobs and archive work use their own database connections.
use super::{
    delivery::{self, Error, Result},
    desktop::{DesktopDelivery, DesktopWindow},
    ledger,
    navigation::NativeNavigation,
    queue,
    reader::{ReadJob, Reader},
    reader_roles::s,
    wecom::Window,
};
use crate::{
    config::{Settings, truthy},
    duty::{group_on, in_duty},
    overview,
    service::{archive, ocr_files, probes},
    store::{Store, rows},
};
use answer_vision::detector::PageOcr;
use chrono::{Local, SecondsFormat, Utc};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn iso() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}
fn put(db: &Connection, k: &str, v: &Value) -> Result<()> {
    db.execute(
        "INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![k, v.to_string()],
    )?;
    Ok(())
}
fn event(db: &Connection, level: &str, text: &str, row: &Value) -> Result<()> {
    delivery::event(db, &iso(), level, text, row)
}
fn activity(db: &Connection, body: &str, group: &Value, q: &Value) -> Result<()> {
    put(
        db,
        "activity:window",
        &json!({"what":body,"group":group,"question_id":q,"since":epoch()}),
    )
}
fn error(msg: impl ToString) -> Error {
    Error::Input(msg.to_string())
}
fn number(st: &Settings, k: &str, n: f64) -> f64 {
    st.values[k].as_f64().unwrap_or(n)
}
pub(super) fn enabled(db: &Connection, st: &Settings) -> Result<(Vec<Value>, Vec<String>)> {
    let known = st.values["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>();
    let rows = rows(db, "SELECT name,enabled FROM groups ORDER BY name", [])?
        .into_iter()
        .filter(|r| known.contains(s(r, "name")))
        .collect::<Vec<_>>();
    let names = rows
        .iter()
        .filter(|g| group_on(st, g))
        .map(|g| s(g, "name").to_owned())
        .collect();
    Ok((rows, names))
}
fn idle_activity(db: &Connection, in_answer_window: bool) -> Result<()> {
    let message = if in_answer_window {
        "空闲，等待下一件到期的事或新消息".to_owned()
    } else {
        let sql = format!(
            "SELECT COUNT(*) FROM questions q WHERE {}",
            crate::worker::NOT_STARTED
        );
        let waiting: i64 = db.query_row(&sql, [], |row| row.get(0))?;
        format!("作答时段外：照常收题，{waiting} 单等作答时段开始")
    };
    activity(db, &message, &Value::Null, &Value::Null)
}
fn pause_reason(db: &Connection) -> Result<&'static str> {
    use crate::workbench_router::performance;
    Ok(if ledger::kv(db, performance::KEY)?.is_some() {
        performance::ACTIVITY
    } else {
        "已暂停"
    })
}

fn paused_activity(db: &mut Connection, reason: &str, models_idle: bool) -> Result<()> {
    use crate::workbench_router::performance;
    if reason != performance::ACTIVITY {
        if !ledger::kv(db, "activity:window")?.is_some_and(|v| v["what"] == reason) {
            activity(db, reason, &Value::Null, &Value::Null)?;
        }
        return Ok(());
    }
    // Never acknowledge an earlier check after a quick stop and restart.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(check) = ledger::kv(&tx, performance::KEY)? else {
        return Ok(());
    };
    let prior = ledger::kv(&tx, "activity:window")?.unwrap_or_default();
    if prior["check_id"] != check["id"] || prior["models_idle"] != models_idle {
        ledger::put(
            &tx,
            "activity:window",
            &json!({"what":reason,"since":epoch(),
            "check_id":check["id"],"models_idle":models_idle}),
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn paused(db: &mut Connection, time: f64) -> Result<Option<&'static str>> {
    paused_with_clock(db, || time)
}
fn paused_with_clock(
    db: &mut Connection,
    clock: impl FnOnce() -> f64,
) -> Result<Option<&'static str>> {
    if ledger::kv(db, "paused")?.as_ref().is_some_and(truthy) {
        return Ok(Some(pause_reason(db)?));
    }
    if ledger::kv(db, "remote:takeover")?
        .as_ref()
        .is_none_or(|v| !truthy(v))
    {
        return Ok(None);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A phone can renew its lease while the worker waits for the writer.
    // Sample time and read both flags again under that same transaction.
    if ledger::kv(&tx, "paused")?.as_ref().is_some_and(truthy) {
        return Ok(Some(pause_reason(&tx)?));
    }
    if let Some(old) = ledger::kv(&tx, "remote:takeover")?.filter(truthy) {
        let active = overview::active_holder(old.clone(), clock());
        if !active.is_null() {
            if active != old {
                put(&tx, "remote:takeover", &active)?;
            }
            tx.commit()?;
            return Ok(Some("手机正在操作企业微信窗口，程序暂停读取和发送"));
        }
        tx.execute("DELETE FROM kv WHERE key='remote:takeover'", [])?;
        event(
            &tx,
            "INFO",
            &format!(
                "“{}”闲置或断开，自动交还企业微信窗口，程序继续读取和发送",
                s(&old, "name")
            ),
            &Value::Null,
        )?
    }
    tx.commit()?;
    Ok(None)
}
pub fn watch_deadlines(db: &mut Connection, st: &Settings, time: f64) -> Result<()> {
    for late in overview::late_questions(db, st, time).map_err(|e| error(e.message))? {
        let kind = s(&late, "kind");
        let key = format!("late:{}", late["id"]);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut seen = ledger::kv(&tx, &key)?.unwrap_or_else(|| json!({}));
        if seen.get(kind).is_some() {
            continue;
        }
        let answer = kind == "answer";
        let limit = if answer {
            "answer_deadline_minutes"
        } else {
            "ack_deadline_minutes"
        };
        let group = s(&late, "group");
        event(
            &tx,
            if answer { "ERROR" } else { "WARN" },
            &format!(
                "{group}：#{} {} 已等 {} 分钟{}（时限 {} 分钟），当前在“{}”",
                late["id"],
                s(&late, "student"),
                late["minutes"],
                if answer {
                    "还没答完"
                } else {
                    "还没回“收到”"
                },
                number(st, limit, 0.),
                s(&late, "status")
            ),
            &json!({"id":late["id"],"group_name":group}),
        )?;
        seen[kind] = time.into();
        ledger::put(&tx, &key, &seen)?;
        tx.commit()?;
    }
    Ok(())
}
pub fn send_failed(db: &Connection, row: &Value, msg: &str, time: f64) -> Result<()> {
    let key = format!("delivery_retry:{}", row["id"]);
    let old = ledger::kv(db, &key)?.unwrap_or(Value::Null);
    let current = old["attempts"].as_u64().unwrap_or(0);
    let (n, delay) = if msg.starts_with("GROUP_CHANGED") {
        (current, 10)
    } else {
        let n = current + 1;
        (n, (10u64 << current.min(5)).min(300))
    };
    // Backoff must leave a readback turn at the ten-minute boundary.
    // An expired deadline cannot make a failing window spin.
    let mut retry_at = time + delay as f64;
    if let Some(id) = row["id"].as_i64()
        && let Some(intent) = ledger::kv(db, &super::journal::pending_key(id))?
        && (intent["phase"] == "submitting"
            || intent["phase"] == "prepared" && intent["composer_posted"] == true)
        && let Some(start) = intent["at"].as_f64().filter(|&t| t > 0. && t <= time)
    {
        let deadline = start + super::journal::UNKNOWN_TIMEOUT;
        if deadline > time {
            retry_at = retry_at.min(deadline);
        } else if old["retry_at"]
            .as_f64()
            .is_some_and(|due| due >= start && due < deadline)
        {
            // This attempt crossed the deadline while navigating. Give it
            // one short retry. Its new timestamp prevents an expired loop.
            retry_at = retry_at.min(time + 10.);
        }
    }
    let delay = (retry_at - time).ceil() as u64;
    put(
        db,
        &key,
        &json!({"attempts":n,"first_at":old["first_at"].as_f64().unwrap_or(time),"retry_at":retry_at,"error":msg.chars().take(300).collect::<String>()}),
    )?;
    event(
        db,
        "WARN",
        &format!(
            "{}：#{} 发送出错：{msg}，{delay} 秒后重试这道题（群照常读取）",
            s(row, "group_name"),
            row["id"]
        ),
        row,
    )
}
fn wait(stop: &AtomicBool, seconds: f64) {
    let until = std::time::Instant::now() + Duration::from_secs_f64(seconds.clamp(0., 60.));
    while !stop.load(Ordering::Acquire) {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        thread::sleep(left.min(Duration::from_millis(100)))
    }
}
fn heartbeat(home: &Path) {
    let _ = fs::write(home.join("heartbeat"), iso());
}
fn read_config(cfg: &Settings) -> (String, PathBuf, i64, Vec<String>) {
    (
        cfg.values["read_cursor_mode"]
            .as_str()
            .unwrap_or("shadow")
            .into(),
        cfg.values["wecom_cache_root"].as_str().unwrap_or("").into(),
        cfg.values["image_lookback_hours"].as_i64().unwrap_or(72),
        cfg.values["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}
type WindowService = DesktopDelivery<NativeNavigation>;
pub mod routed;
fn open_window(st: &Settings, stop: &Arc<AtomicBool>) -> Result<WindowService> {
    let (dll, models) = ocr_files(&std::env::current_exe().map_err(error)?);
    let ocr = PageOcr::open(&dll, &models).map_err(error)?;
    let (mode, cache, hours, groups) = read_config(st);
    let d = DesktopWindow::new(Window::new(), Arc::new(Mutex::new(ocr)), groups);
    let mut nav = NativeNavigation::new(mode, cache, hours, Some(st.home.join("autopilot.db")));
    nav.ack_text = st.values["ack_text"].as_str().unwrap_or("收到").to_owned();
    let home = st.home.clone();
    nav.heartbeat = Some(Box::new(move || heartbeat(&home)));
    Ok(DesktopDelivery {
        desktop: d,
        navigation: nav,
        stopping: stop.clone(),
        paused: Arc::new(AtomicBool::new(false)),
    })
}
#[derive(Default)]
struct Background {
    archive: Option<thread::JoinHandle<()>>,
    idle_checked: f64,
    probe: Option<thread::JoinHandle<()>>,
    identity: Option<(String, String, bool)>,
}
impl Background {
    fn archive_due(
        &mut self,
        db: &Connection,
        st: &Settings,
        time: f64,
        in_answer_window: bool,
    ) -> Result<bool> {
        if !in_answer_window
            || !truthy(&st.values["archive_enabled"])
            || st.values["archive_repo_dir"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            || self.archive.as_ref().is_some_and(|h| !h.is_finished())
        {
            return Ok(false);
        }
        if st.values["duty_hours"]
            .as_str()
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            if time - self.idle_checked < 600. {
                return Ok(false);
            }
            self.idle_checked = time;
        }
        let last = ledger::kv(db, "archive:last_run")?
            .and_then(|v| ledger::event_timestamp_value(&v["at"]));
        if last.is_some_and(|v| time - v < 11. * 3600.) {
            return Ok(false);
        }
        let sql = format!(
            "SELECT NOT EXISTS(SELECT 1 FROM questions WHERE status IN ({}))",
            overview::OPEN
        );
        Ok(db.query_row(&sql, [], |row| row.get(0))?)
    }
    fn archive(
        &mut self,
        db: &Connection,
        st: &Settings,
        time: f64,
        in_answer_window: bool,
    ) -> Result<()> {
        if !self.archive_due(db, st, time, in_answer_window)? {
            return Ok(());
        }
        let home = st.home.clone();
        self.archive = Some(thread::spawn(move || {
            let st = Settings::load(&home);
            let Ok(store) = Store::open(&home.join("autopilot.db")) else {
                return;
            };
            let db = store.connection();
            match archive::run(&st, db, false) {
                Ok(v) => {
                    let result = if truthy(&v["pushed"]) {
                        "，已推送"
                    } else if truthy(&v["committed"]) {
                        "，已提交到本地仓库"
                    } else {
                        ""
                    };
                    let err = s(&v, "error");
                    let tail = if err.is_empty() {
                        String::new()
                    } else {
                        format!("；推送失败：{err}")
                    };
                    let _ = event(
                        db,
                        "INFO",
                        &format!("空闲整理：归档 {} 道题{result}{tail}", v["count"]),
                        &Value::Null,
                    );
                }
                Err(e) => {
                    let _ = event(db, "WARN", &format!("空闲整理失败：{e}"), &Value::Null);
                }
            }
        }));
        Ok(())
    }
    fn probe(&mut self, db: &Connection, st: &Settings, time: f64) -> Result<()> {
        if !truthy(&st.values["writing_vision"])
            || self.probe.as_ref().is_some_and(|h| !h.is_finished())
        {
            return Ok(());
        }
        let model = probes::vision_model(st).to_owned();
        let base = st.values["deepseek_base_url"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let has_key =
            !crate::settings_view::key(&st.home, "deepseek.key", "DEEPSEEK_API_KEY").is_empty();
        let id = (model.clone(), base.clone(), has_key);
        if self.identity.as_ref() == Some(&id) {
            return Ok(());
        }
        let first = self.identity.is_none();
        self.identity = Some(id);
        let old = ledger::kv(db, "writing_vision_status")?.unwrap_or(Value::Null);
        if has_key
            && old["available"] == true
            && old["model"] == model
            && old["base_url"] == base
            && old["checked_at"]
                .as_f64()
                .is_some_and(|at| {
                    (0. ..86400.).contains(&(time - at))
                        // The first native cutover can reuse the verified capability on
                        // the same real endpoint without sending another synthetic image.
                        || (at > 0. && at <= time && first
                            && std::env::var_os("ANSWER_AUTOPILOT_REUSE_VISION_RECEIPT").as_deref()
                                == Some(std::ffi::OsStr::new("1")))
                })
        {
            return Ok(());
        }
        let cfg = Settings {
            home: st.home.clone(),
            values: st.values.clone(),
        };
        self.probe = Some(thread::spawn(move || {
            let ok = has_key && probes::probe_vision(&cfg).unwrap_or(false);
            if let Ok(store) = Store::open(&cfg.home.join("autopilot.db")) {
                let db = store.connection();
                let _ = put(
                    db,
                    "writing_vision_status",
                    &json!({"model":model,"base_url":base,"available":ok,"checked_at":epoch()}),
                );
                if !ok {
                    let _ = event(
                        db,
                        "WARN",
                        "作文模型未能读取合成图，作文暂用文字识别",
                        &Value::Null,
                    );
                }
            }
        }));
        Ok(())
    }
}
/// A turn can lose its ticket while scrolling, waiting on a readback, or
/// taking a pause. Ok(()) alone does not mean a new bubble appeared.
struct DeliveryProgress {
    ack: String,
    segments: i64,
    status: String,
}

impl DeliveryProgress {
    fn get(db: &Connection, id: i64, group: &str) -> rusqlite::Result<Self> {
        db.query_row(
            "SELECT COALESCE(ack_state,''),COALESCE(sent_segments,0),status
             FROM questions WHERE id=? AND group_name=?",
            params![id, group],
            |row| {
                Ok(Self {
                    ack: row.get(0)?,
                    segments: row.get(1)?,
                    status: row.get(2)?,
                })
            },
        )
    }

    fn confirmed(&self, kind: &str, after: &Self) -> bool {
        match kind {
            "ack" => self.ack != "SENT" && after.ack == "SENT",
            "answer" => {
                after.segments > self.segments
                    || (self.status != "SENT" && after.status == "SENT")
            }
            _ => false,
        }
    }
}

#[derive(Default)]
struct State {
    reader: Reader,
    sends: BTreeMap<String, (f64, u64)>,
    send_slots: BTreeMap<String, (f64, u64)>,
    answer_order: Vec<String>,
    last_deadline: f64,
}
pub fn select_job(
    ready: &[ReadJob],
    sends: &serde_json::Map<String, Value>,
    ran: &BTreeMap<String, (f64, u64)>,
) -> Option<(String, bool)> {
    let mut all = ready
        .iter()
        .map(|r| (r.priority, r.last_run, r.first_unread, r.name.clone(), false))
        .chain(
            sends
                .keys()
                .map(|g| (3, ran.get(g).map_or(0., |v| v.0), false, format!("send:{g}"), true)),
        )
        .collect::<Vec<_>>();
    all.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.total_cmp(&b.1))
            .then(b.2.cmp(&a.2))
            .then(a.3.cmp(&b.3))
    });
    all.into_iter()
        .next()
        .map(|(_, _, _, name, send)| (name, send))
}
/// Keep read slots independent from which group uses each send slot.
pub fn urgent_send(
    selected: Option<(String, bool)>,
    sends: &serde_json::Map<String, Value>,
) -> Option<(String, bool, Option<String>)> {
    send_turn(selected, sends, &[])
}
/// The oldest ticket wins the first turn. Every actual answer attempt
/// rotates that group, even if the first paragraph needs readback. ACKs
/// take priority without moving any group's answer position.
pub fn send_turn(
    selected: Option<(String, bool)>,
    sends: &serde_json::Map<String, Value>,
    order: &[String],
) -> Option<(String, bool, Option<String>)> {
    let (name, send) = selected?;
    let slot = name
        .strip_prefix("send:")
        .filter(|_| send)
        .map(str::to_owned);
    Some(
        match queue::pick_rotating(sends, order).filter(|_| slot.is_some()) {
            Some(g) => (format!("send:{g}"), send, slot),
            None => (name, send, slot),
        },
    )
}
impl State {
    fn charge_turn(&mut self, slot: &str, group: &str, job: &Value, time: f64) {
        // Charge the scheduler slot even if an ACK borrowed it. Otherwise a
        // stream of ACKs can starve an equally urgent read. Attribute the
        // observable attempt and answer rotation to the actual destination.
        self.send_slots.entry(slot.to_owned()).or_default().0 = time;
        let served = self.sends.entry(group.to_owned()).or_default();
        served.0 = time;
        served.1 += 1;
        if job["kind"] == "answer" {
            self.answer_order.retain(|g| g != group);
            self.answer_order.push(group.to_owned());
        }
    }

    fn turn(
        &mut self,
        db: &mut Connection,
        ui: &mut WindowService,
        st: &Settings,
        groups: &[Value],
        names: &[String],
        in_answer_window: bool,
        stop: &AtomicBool,
    ) -> Result<f64> {
        self.reader.scan(db, &mut ui.desktop, st)?;
        let check_at = epoch();
        if check_at < self.last_deadline || check_at - self.last_deadline >= 30. {
            self.last_deadline = check_at;
            watch_deadlines(db, st, check_at)?;
            if let Err(e) = crate::worker::prune_writing_progress(db) {
                let _ = event(db, "WARN", &format!("清理已失效的作文进度失败，稍后重试：{e}"), &Value::Null);
            }
        }
        // Deadline queries can wait on SQLite. Pair a fresh wall time with
        // the reader's monotonic sample after that wait.
        let time = epoch();
        let ready = self.reader.ready(db, st, time)?;
        let sends = queue::schedule(
            db,
            names,
            time,
            number(st, "answer_delay_seconds", 300.),
            true,
        )?;
        self.answer_order.retain(|g| sends.due.contains_key(g));
        let selected = send_turn(
            select_job(&ready, &sends.ready, &self.send_slots),
            &sends.ready,
            &self.answer_order,
        );
        let (mut table, mut idle) = self.reader.table(db, st, time, &ready)?;
        for group in groups {
            let g = s(group, "name");
            let name = format!("send:{g}");
            let job = sends.ready.get(g);
            let due = sends.due.get(g).and_then(Value::as_f64);
            let (last, runs) = self.sends.get(g).copied().unwrap_or_default();
            let (state, note) = if !names.iter().any(|n| n == g) {
                (
                    "SUSPENDED",
                    if truthy(&group["enabled"]) {
                        "测试模式：只开测试群".into()
                    } else {
                        "群已关闭".into()
                    },
                )
            } else if let Some(j) = job {
                let r = &j["row"];
                (
                    "READY",
                    format!(
                        "#{} {} 的{}",
                        r["id"],
                        s(r, "student"),
                        if j["kind"] == "ack" {
                            "“收到”".into()
                        } else {
                            format!("第 {} 段", r["sent_segments"].as_u64().unwrap_or(0) + 1)
                        }
                    ),
                )
            } else if due.is_some_and(|t| t != 0.) {
                ("BLOCKED", "等段间隔、“收到”后的等待或重试".into())
            } else {
                ("BLOCKED", "没有待发内容".into())
            };
            let wake = due.filter(|_| state == "BLOCKED").filter(|t| *t > time);
            if let Some(w) = wake {
                idle = idle.min(w - time)
            }
            table.push(json!({"name":name,"kind":"send","group":g,"state":state,"priority":3,"wait":wake.map(|w|(w-time).round_ties_even()as i64),"last_run":last,"runs":runs,"note":note}));
        }
        if let Some((name, _, _)) = &selected
            && let Some(t) = table.iter_mut().find(|t| t["name"] == *name)
        {
            t["state"] = "RUNNING".into()
        }
        let rank = |t: &Value| match s(t, "state") {
            "RUNNING" => 0,
            "READY" => 1,
            "BLOCKED" => 2,
            _ => 3,
        };
        table.sort_by(|a, b| {
            rank(a)
                .cmp(&rank(b))
                .then(b["priority"].as_u64().cmp(&a["priority"].as_u64()))
                .then(s(a, "name").cmp(s(b, "name")))
        });
        put(
            db,
            "scheduler",
            &json!({"at":time,"scan_seconds":4,"tasks":table}),
        )?;
        match selected {
            None => {
                idle_activity(db, in_answer_window)?;
                Ok(idle.max(0.3))
            }
            Some((name, false, _)) => {
                let job = ready.iter().find(|j| j.name == name).unwrap();
                self.reader
                    .run_job(db, &mut ui.desktop, &mut ui.navigation, st, job, stop)?;
                Ok(0.)
            }
            Some((name, true, slot)) => {
                let g = name.strip_prefix("send:").unwrap();
                let job = &sends.ready[g];
                self.charge_turn(slot.as_deref().unwrap_or(g), g, job, time);
                let row = &job["row"];
                if sends.ready.len() > 1 {
                    event(
                        db,
                        "INFO",
                        &format!(
                            "同时有 {} 个群待发（{}），本轮发送到 {g}",
                            sends.ready.len(),
                            sends.ready.keys().cloned().collect::<Vec<_>>().join("、")
                        ),
                        &json!({"group_name":g}),
                    )?
                }
                activity(
                    db,
                    &format!(
                        "发送：{g} #{} {} 的{}",
                        row["id"],
                        s(row, "student"),
                        if job["kind"] == "ack" {
                            "“收到”".into()
                        } else {
                            format!(
                                "回答第 {} 段",
                                row["sent_segments"].as_u64().unwrap_or(0) + 1
                            )
                        }
                    ),
                    &row["group_name"],
                    &row["id"],
                )?;
                let cfg = delivery::Settings {
                    limit: st.values["max_message_chars"].as_i64().unwrap_or(500),
                    reply_prefix: st.values["reply_prefix"].as_str().unwrap_or(""),
                    ack_text: st.values["ack_text"].as_str().unwrap_or(""),
                    answer_delay: number(st, "answer_delay_seconds", 300.),
                    segment_interval: number(st, "segment_interval_seconds", 2.),
                };
                let before = DeliveryProgress {
                    ack: s(row, "ack_state").to_owned(),
                    status: s(row, "status").to_owned(),
                    segments: row["sent_segments"].as_i64().unwrap_or(0),
                };
                if let Err(e) = delivery::send_due(db, ui, g, &cfg, Some(job)) {
                    let msg = e.to_string();
                    // Keep the first screen examined after a clicked send that could not be
                    // confirmed, with its pending record, so the reason can be told afterwards.
                    if msg.starts_with(delivery::UNCONFIRMED) {
                        let pending = row["id"]
                            .as_i64()
                            .and_then(|q| ledger::kv(db, &super::journal::pending_key(q)).ok())
                            .flatten()
                            .unwrap_or(Value::Null);
                        ui.navigation.record_unconfirmed_send(g, &pending);
                    }
                    send_failed(db, row, &msg, epoch())?
                } else if before.confirmed(
                    s(job, "kind"),
                    &DeliveryProgress::get(db, row["id"].as_i64().unwrap_or(0), g)?,
                ) {
                    // confirm_at cleared this attempt's retry in the same
                    // transaction. Never clear a later retry on a stale turn.
                    self.reader.mark_sent(g)
                }
                Ok(0.)
            }
        }
    }
}
/// Tells the dispatch helper to stop when the window job ends, including by a panic, so the
/// scope never waits on it.
struct Finish<'a>(&'a AtomicBool, thread::Thread);
impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
        self.1.unpark();
    }
}
/// While a window job runs long (paging through history, a slow send), keep moving settled
/// tickets to the model workers on a connection of their own. Short jobs never start a tick.
fn keep_dispatching(
    done: &AtomicBool,
    stop: &AtomicBool,
    st: &Settings,
    tick: &mut impl FnMut(&Settings, &mut Store, Option<&str>) -> std::result::Result<(), String>,
    store: &mut Store,
    (first, every): (Duration, Duration),
) {
    let mut next = std::time::Instant::now() + first;
    let mut warned = false;
    loop {
        let left = next.saturating_duration_since(std::time::Instant::now());
        if !left.is_zero() {
            thread::park_timeout(left);
        }
        if done.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
            return;
        }
        if std::time::Instant::now() < next {
            continue;
        }
        next = std::time::Instant::now() + every;
        let db = store.connection();
        if ledger::kv(db, "paused")
            .ok()
            .flatten()
            .as_ref()
            .is_some_and(truthy)
        {
            continue;
        }
        // Tickets of the group the window is reading stay in collection until the read ends.
        let busy = ledger::kv(db, "activity:window")
            .ok()
            .flatten()
            .and_then(|v| v["group"].as_str().map(str::to_owned));
        if let Err(e) = tick(st, store, busy.as_deref())
            && !std::mem::replace(&mut warned, true)
        {
            let msg = format!("窗口忙时分派模型任务出错：{e}");
            let _ = event(store.connection(), "WARN", &msg, &Value::Null);
        }
    }
}
/// Starts the production worker. Isolated shadow/replay programs use Reader or the pure state transitions directly.
pub fn run(
    home: &Path,
    stop: Arc<AtomicBool>,
    model_tick: impl FnMut(&Settings, &mut Store, Option<&str>) -> std::result::Result<(), String>
    + Send,
) -> std::result::Result<(), String> {
    run_with_idle(home, stop, model_tick, || true)
}

pub fn run_with_idle(
    home: &Path,
    stop: Arc<AtomicBool>,
    mut model_tick: impl FnMut(&Settings, &mut Store, Option<&str>) -> std::result::Result<(), String>
    + Send,
    models_idle: impl Fn() -> bool,
) -> std::result::Result<(), String> {
    let mut st = Settings::load(home);
    let mut store = Store::open(&home.join("autopilot.db")).map_err(|e| e.to_string())?;
    crate::worker::recover(&mut store, &st).map_err(|e| e.to_string())?;
    let db = store.connection();
    event(db, "INFO", "工作进程已启动", &Value::Null).map_err(|e| e.to_string())?;
    let held = rows(
        db,
        "SELECT key FROM kv WHERE key LIKE 'delivery_hold:%'",
        [],
    )
    .map_err(|e| e.to_string())?;
    if !held.is_empty() {
        db.execute("DELETE FROM kv WHERE key LIKE 'delivery_hold:%'", [])
            .map_err(|e| e.to_string())?;
        let ids = held
            .iter()
            .filter_map(|r| s(r, "key").split_once(':').map(|(_, i)| i))
            .collect::<Vec<_>>();
        event(
            db,
            "INFO",
            &format!(
                "解除旧版本留下的发送暂停：#{}，由程序自己核对后续发",
                ids.join("、#")
            ),
            &Value::Null,
        )
        .map_err(|e| e.to_string())?;
    }
    let mut state = State::default();
    let mut background = Background::default();
    let mut window: Option<WindowService> = None;
    let mut side: Option<Store> = None;
    let config_file = home.join("config.json");
    let mtime = || fs::metadata(&config_file).and_then(|m| m.modified()).ok();
    let mut stamp = mtime();
    while !stop.load(Ordering::Acquire) {
        heartbeat(home);
        let result = (|| -> Result<f64> {
            let db = store.connection_mut();
            let time = epoch();
            if stamp != mtime() {
                stamp = mtime();
                st = Settings::load(home);
                for g in st.values["groups"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    db.execute(
                        "INSERT OR IGNORE INTO groups(name,enabled) VALUES(?,?)",
                        params![g, st.initially_enabled(g)],
                    )?;
                }
                if let Some(ui) = &mut window {
                    let (mode, cache, hours, groups) = read_config(&st);
                    ui.desktop.groups = groups;
                    ui.navigation.read_cursor_mode = mode;
                    ui.navigation.cache_root = cache;
                    ui.navigation.lookback_hours = hours;
                    ui.navigation.ack_text =
                        st.values["ack_text"].as_str().unwrap_or("收到").into();
                }
            }
            if let Some(reason) = paused_with_clock(db, epoch)? {
                paused_activity(db, reason, models_idle())?;
                return Ok(number(&st, "poll_seconds", 15.).clamp(1., 4.));
            }
            let in_answer_window = in_duty(&st, Utc::now());
            if in_answer_window {
                background.probe(db, &st, time)?;
            }
            let (groups, names) = enabled(db, &st)?;
            background.archive(db, &st, time, in_answer_window)?;
            model_tick(&st, &mut store, None).map_err(error)?;
            let db = store.connection_mut();
            if window.is_none() {
                window = Some(open_window(&st, &stop)?)
            }
            if side.is_none() {
                side = Some(Store::open(&home.join("autopilot.db")).map_err(error)?)
            }
            let (ui, other) = (window.as_mut().unwrap(), side.as_mut().unwrap());
            let done = AtomicBool::new(false);
            let pace = (Duration::from_secs(5), Duration::from_secs(3));
            thread::scope(|scope| {
                let helper = scope
                    .spawn(|| keep_dispatching(&done, &stop, &st, &mut model_tick, other, pace));
                let finish = Finish(&done, helper.thread().clone());
                let result = state.turn(db, ui, &st, &groups, &names, in_answer_window, &stop);
                drop(finish);
                if helper.join().is_err() {
                    let _ = event(
                        db,
                        "WARN",
                        "窗口忙时分派模型任务的线程异常退出",
                        &Value::Null,
                    );
                }
                result
            })
        })();
        match result {
            Ok(delay) => wait(&stop, delay),
            Err(e) => {
                if !stop.load(Ordering::Acquire) {
                    let _ = event(
                        store.connection(),
                        "ERROR",
                        &format!("窗口任务出错，5 秒后继续：{e}"),
                        &Value::Null,
                    );
                    wait(&stop, 5.);
                }
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod dispatch_tests {
    use super::*;
    #[test]
    fn fs_delivery_050_unknown_readback_is_scheduled_by_its_own_deadline() {
        use crate::cursor::journal::{self, Recovery};
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let db = store.connection_mut();
        db.execute("INSERT INTO questions(id,group_name,student,status,ack_state,answer) VALUES(1,'G','S','ANSWERED','DUE','reply')", []).unwrap();
        let row = json!({"id":1,"student":"S","group_name":"G"});
        let groups = ["G".to_owned()];
        let start = 1000.25;
        let pending = json!({"kind":"ack","phase":"submitting","composer_posted":true,"at":start,"index":0,"text":"＠S 收到"});
        let key = journal::pending_key(1);
        let retry = "delivery_retry:1";
        put(db, &key, &pending).unwrap();
        let seed =
            |db: &Connection| put(db, retry, &json!({"attempts":5,"first_at":start+13.})).unwrap();
        seed(db);
        send_failed(db, &row, "等待目标群回读", start + 385.).unwrap();
        let due = start + 600.;
        assert_eq!(
            queue::next_due(db, &groups, due - 1., 0.).unwrap(),
            Some(due)
        );
        assert!(
            queue::jobs(db, &groups, due - 0.1, 0., true)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            queue::jobs(db, &groups, due, 0., true).unwrap()["G"]["kind"],
            "ack"
        );
        assert_eq!(
            journal::settle(db, 1, &pending, None, false, due).unwrap(),
            Recovery::SkipAck
        );
        assert_eq!(
            queue::jobs(db, &groups, due, 0., true).unwrap()["G"]["kind"],
            "answer"
        );
        assert!(ledger::kv(db, retry).unwrap().is_none());

        let mut answer = pending.clone();
        answer["kind"] = "answer".into();
        put(db, &key, &answer).unwrap();
        seed(db);
        send_failed(db, &row, "等待目标群回读", start + 585.).unwrap();
        assert_eq!(ledger::kv(db, retry).unwrap().unwrap()["retry_at"], due);
        assert_eq!(
            journal::settle(db, 1, &answer, Some(true), false, due).unwrap(),
            Recovery::Confirmed
        );

        put(db, retry, &json!({"attempts":5,"retry_at":due-1.})).unwrap();
        send_failed(db, &row, "窗口不可用", due + 1.).unwrap();
        assert_eq!(
            ledger::kv(db, retry).unwrap().unwrap()["retry_at"],
            due + 11.
        );
        send_failed(db, &row, "窗口不可用", due + 11.).unwrap();
        assert_eq!(
            ledger::kv(db, retry).unwrap().unwrap()["retry_at"],
            due + 311.
        );

        // A navigation error after the deadline must not create a busy loop.
        for intent in [
            answer,
            json!({"kind":"ack","phase":"prepared","composer_posted":false,"at":due}),
            json!({"kind":"answer","phase":"submitting","at":due+2.}),
            json!({"kind":"answer","phase":"submitting"}),
        ] {
            put(db, &key, &intent).unwrap();
            seed(db);
            send_failed(db, &row, "窗口不可用", due).unwrap();
            assert_eq!(
                ledger::kv(db, retry).unwrap().unwrap()["retry_at"],
                due + 300.
            );
        }
    }

    #[test]
    fn fs_delivery_033_first_attempts_rotate_and_receipts_do_not_steal_reads() {
        let mut state = State::default();
        let mut jobs = json!({"A":{"kind":"answer","since":1.,"row":{"status":"SENDING","sent_segments":0}},"B":{"kind":"answer","since":2.,"row":{"status":"SENDING","sent_segments":2}}});
        let mut served = vec![];
        for time in 1..=6 {
            let ready = jobs.as_object().unwrap();
            let (name, _, slot) = send_turn(
                select_job(&[], ready, &state.send_slots),
                ready,
                &state.answer_order,
            )
            .unwrap();
            let group = name.strip_prefix("send:").unwrap();
            served.push(group.to_owned());
            state.charge_turn(&slot.unwrap(), group, &ready[group], time as f64);
            // A failed start and a succession of older single-paragraph answers
            // must each leave B another chance on the next turn.
            if time == 3 {
                jobs["A"]["row"]["status"] = "ANSWERED".into();
            }
        }
        assert_eq!(served, ["A", "B", "A", "B", "A", "B"]);
        let old = state.answer_order.clone();
        jobs["B"]["kind"] = "ack".into();
        let ready = jobs.as_object().unwrap();
        let mut read = ReadJob::dispatched("C", Value::Null);
        read.last_run = 7.;
        read.priority = 3;
        for time in [8., 9.] {
            let (name, send, slot) = send_turn(
                select_job(std::slice::from_ref(&read), ready, &state.send_slots),
                ready,
                &state.answer_order,
            )
            .unwrap();
            assert_eq!(name, "send:B");
            assert!(send);
            state.charge_turn(&slot.unwrap(), "B", &ready["B"], time);
        }
        assert_eq!(state.answer_order, old);
        assert_eq!(state.sends["A"], (5., 3));
        assert_eq!(state.sends["B"], (9., 5));
        assert_eq!(
            send_turn(
                select_job(&[read], ready, &state.send_slots),
                ready,
                &state.answer_order
            ),
            Some(("read:C".into(), false, None))
        );
    }

    #[test]
    fn fs_delivery_029_noop_or_superseded_turn_does_not_mask_incoming_messages() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("fixture.db")).unwrap();
        let db = store.connection();
        db.execute("INSERT INTO questions(id,student,group_name,status,ack_state,sent_segments)
            VALUES(1,'A','fixture','ANSWERED','DUE',0)", []).unwrap();
        let progress = || DeliveryProgress::get(db, 1, "fixture").unwrap();
        let before = progress();
        assert!(DeliveryProgress::get(db, 1, "other").is_err());
        assert!(!before.confirmed("ack", &progress()));
        assert!(!before.confirmed("answer", &progress()));
        for state in ["FAILED", "SKIPPED", "SENT"] {
            db.execute("UPDATE questions SET ack_state=?", [state]).unwrap();
            assert_eq!(before.confirmed("ack", &progress()), state == "SENT");
            assert!(!before.confirmed("answer", &progress()));
        }
        let acknowledged = progress();
        db.execute("UPDATE questions SET status='SENDING'", []).unwrap();
        assert!(!acknowledged.confirmed("answer", &progress()));
        db.execute("UPDATE questions SET sent_segments=1", []).unwrap();
        assert!(acknowledged.confirmed("answer", &progress()));
        assert!(!acknowledged.confirmed("ack", &progress()));
        let sent = progress();
        for state in ["HUMAN", "SKIPPED", "COLLECTING", "SENT"] {
            db.execute("UPDATE questions SET status=?", [state]).unwrap();
            assert_eq!(sent.confirmed("answer", &progress()), state == "SENT");
        }
        assert!(!progress().confirmed("answer", &progress()));
    }
    #[test]
    fn fs_infra_078_review_ready_waits_for_the_current_window_and_model_pool() {
        use crate::workbench_router::performance::{ACTIVITY, KEY};
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let db = store.connection_mut();
        put(db, "paused", &json!(true)).unwrap();
        put(db, KEY, &json!({"id":10})).unwrap();
        paused_activity(db, ACTIVITY, false).unwrap();
        let (paused, pending) = overview::pause_state(db, true).unwrap();
        assert!(paused);
        assert_eq!(pending["window_ready"], true);
        assert_eq!(pending["ready"], false);
        paused_activity(db, ACTIVITY, true).unwrap();
        assert_eq!(overview::pause_state(db, true).unwrap().1["ready"], true);
        assert_eq!(overview::pause_state(db, false).unwrap().1["ready"], false);
        put(db, KEY, &json!({"id":11})).unwrap();
        assert_eq!(overview::pause_state(db, true).unwrap().1["ready"], false);
        assert!(!overview::window_yielded(db).unwrap());
        paused_activity(db, ACTIVITY, true).unwrap();
        assert_eq!(overview::pause_state(db, true).unwrap().1["ready"], true);
        assert!(overview::window_yielded(db).unwrap());
        db.execute("DELETE FROM kv WHERE key=?", [KEY]).unwrap();
        paused_activity(db, "已暂停", true).unwrap();
        assert!(overview::window_yielded(db).unwrap());
        put(db, "paused", &json!(false)).unwrap();
        assert!(!overview::window_yielded(db).unwrap());
    }

    #[test]
    fn fs_infra_043_takeover_clock_is_sampled_under_lock_and_keeps_new_heartbeat() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autopilot.db");
        let mut store = Store::open(&path).unwrap();
        let other = Connection::open(&path).unwrap();
        other.busy_timeout(Duration::ZERO).unwrap();
        let key = "remote:takeover";
        let mixed =
            json!({"name":"fixture","device":"phone","since":9900.,"input":9990.,"seen":6401.});
        store.put(key, &mixed).unwrap();
        let reason = paused_with_clock(store.connection_mut(), || {
            let err = other.execute_batch("BEGIN IMMEDIATE").unwrap_err();
            assert_eq!(
                err.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
            6402.
        })
        .unwrap();
        assert!(reason.is_some());
        let corrected = store.get(key).unwrap().unwrap();
        assert_eq!(corrected["seen"], 6401.);
        assert_eq!(corrected["input"], 6401.);
        assert_eq!(corrected["since"], 6311.);
        drop(store);
        let mut restarted = Store::open(&path).unwrap();
        assert!(paused(restarted.connection_mut(), 6446.).unwrap().is_some());
        assert_eq!(restarted.get(key).unwrap(), Some(corrected));
        assert!(
            paused(restarted.connection_mut(), 6446.1)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn archive_idle_sweep_and_waiting_activity() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = Settings::load(dir.path());
        st.values["archive_enabled"] = json!(true);
        st.values["archive_repo_dir"] = json!(dir.path().join("unused"));
        st.values["duty_hours"] = json!("");
        let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
        let db = store.connection();
        let mut bg = Background::default();
        db.execute(
            "INSERT INTO questions(group_name,student,status,ack_state) VALUES
             ('fixture','甲','READY','PENDING'), ('fixture','乙','COLLECTING','PENDING'),
             ('fixture','丙','READY','SENT'), ('fixture','丁','ANSWERING','PENDING')",
            [],
        )
        .unwrap();
        idle_activity(db, false).unwrap();
        assert_eq!(
            ledger::kv(db, "activity:window").unwrap().unwrap()["what"],
            "作答时段外：照常收题，2 单等作答时段开始"
        );
        assert!(!bg.archive_due(db, &st, 1000., true).unwrap());
        db.execute("UPDATE questions SET status='SENT'", []).unwrap();
        assert!(!bg.archive_due(db, &st, 1599., true).unwrap());
        assert!(bg.archive_due(db, &st, 1600., true).unwrap());

        st.values["duty_hours"] = json!("12:00-13:00");
        assert!(!bg.archive_due(db, &st, 1601., false).unwrap());
        assert!(bg.archive_due(db, &st, 1601., true).unwrap());
        put(db, "archive:last_run", &json!({"at":1601.})).unwrap();
        assert!(!bg.archive_due(db, &st, 1602., true).unwrap());
    }

    fn run_for(store: &mut Store, busy: Duration) -> usize {
        let st = Settings::load(Path::new("."));
        let (done, stop) = (AtomicBool::new(false), AtomicBool::new(false));
        let mut ticks = 0;
        let mut tick = |_: &Settings, _: &mut Store, busy: Option<&str>| {
            ticks += 1;
            assert_eq!(busy, Some("fixture-busy"));
            Ok::<(), String>(())
        };
        let pace = (Duration::from_millis(60), Duration::from_millis(20));
        thread::scope(|scope| {
            let helper =
                scope.spawn(|| keep_dispatching(&done, &stop, &st, &mut tick, store, pace));
            let finish = Finish(&done, helper.thread().clone());
            thread::sleep(busy);
            drop(finish);
            helper.join().unwrap();
        });
        ticks
    }
    #[test]
    fn fs_infra_014_model_work_keeps_being_dispatched_while_a_window_job_runs_long() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
        // The group the window is reading is passed on so its tickets stay in collection.
        put(
            store.connection(),
            "activity:window",
            &json!({"what":"读取","group":"fixture-busy"}),
        )
        .unwrap();
        // A short window job never starts a tick of its own: the loop already ticked before it.
        assert_eq!(run_for(&mut store, Duration::from_millis(10)), 0);
        // A long one keeps dispatching at the set pace until the job ends.
        let long = run_for(&mut store, Duration::from_millis(300));
        assert!((2..=20).contains(&long), "{long} ticks");
        // A pause set while the job runs stops the extra ticks, as it stops the main loop's.
        put(store.connection(), "paused", &json!(true)).unwrap();
        assert_eq!(run_for(&mut store, Duration::from_millis(300)), 0);
        // A window job that panics still releases the helper; the panic reaches the caller.
        let st = Settings::load(Path::new("."));
        let (done, stop) = (AtomicBool::new(false), AtomicBool::new(false));
        let mut tick = |_: &Settings, _: &mut Store, _: Option<&str>| Ok::<(), String>(());
        let pace = (Duration::from_secs(60), Duration::from_secs(60));
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            thread::scope(|scope| {
                let helper = scope
                    .spawn(|| keep_dispatching(&done, &stop, &st, &mut tick, &mut store, pace));
                // Should the guard fail, stop the helper after a while so the test fails, not hangs.
                let (waker, finished, halt) = (helper.thread().clone(), &done, &stop);
                scope.spawn(move || {
                    let until = std::time::Instant::now() + Duration::from_secs(3);
                    while !finished.load(Ordering::Acquire) && std::time::Instant::now() < until {
                        thread::sleep(Duration::from_millis(20));
                    }
                    halt.store(true, Ordering::Release);
                    waker.unpark();
                });
                let _finish = Finish(&done, helper.thread().clone());
                panic!("window job failed");
            })
        }));
        assert!(caught.is_err() && done.load(Ordering::Acquire));
    }
}
