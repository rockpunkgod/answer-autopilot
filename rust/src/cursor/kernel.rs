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
fn enabled(db: &Connection, st: &Settings) -> Result<(Vec<Value>, Vec<String>)> {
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
fn open_work(db: &Connection, groups: &[String]) -> Result<bool> {
    Ok(rows(db,"SELECT DISTINCT group_name FROM questions WHERE status IN ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED','SENDING')",[])?.iter().any(|r|groups.iter().any(|g|r["group_name"]==*g)))
}
fn calibrating(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM kv WHERE key LIKE 'calibrate:%')",
        [],
        |r| r.get(0),
    )?)
}
pub fn paused(db: &mut Connection, time: f64) -> Result<Option<&'static str>> {
    if ledger::kv(db, "paused")?.as_ref().is_some_and(truthy) {
        return Ok(Some("已暂停"));
    }
    if ledger::kv(db, "remote:takeover")?
        .as_ref()
        .is_none_or(|v| !truthy(v))
    {
        return Ok(None);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !overview::holder(&tx, time)
        .map_err(|e| error(e.message))?
        .is_null()
    {
        return Ok(Some("手机正在操作企业微信窗口，程序暂停读取和发送"));
    }
    if let Some(old) = ledger::kv(&tx, "remote:takeover")?.filter(truthy) {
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
    put(
        db,
        &key,
        &json!({"attempts":n,"first_at":old["first_at"].as_f64().unwrap_or(time),"retry_at":time+delay as f64,"error":msg.chars().take(300).collect::<String>()}),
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
    probe: Option<thread::JoinHandle<()>>,
    identity: Option<(String, String, bool)>,
}
impl Background {
    fn archive(&mut self, db: &Connection, st: &Settings, time: f64) -> Result<()> {
        if !truthy(&st.values["archive_enabled"])
            || st.values["archive_repo_dir"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            || self.archive.as_ref().is_some_and(|h| !h.is_finished())
        {
            return Ok(());
        }
        let last = ledger::kv(db, "archive:last_run")?
            .and_then(|v| ledger::event_timestamp_value(&v["at"]));
        if last.is_some_and(|v| time - v < 11. * 3600.) {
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
                        &format!("非值守整理：归档 {} 道题{result}{tail}", v["count"]),
                        &Value::Null,
                    );
                }
                Err(e) => {
                    let _ = event(db, "WARN", &format!("非值守整理失败：{e}"), &Value::Null);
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
#[derive(Default)]
struct State {
    reader: Reader,
    sends: BTreeMap<String, (f64, u64)>,
    last_deadline: f64,
    idle_checked: f64,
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
impl State {
    fn turn(
        &mut self,
        db: &mut Connection,
        ui: &mut WindowService,
        st: &Settings,
        groups: &[Value],
        names: &[String],
        on: bool,
        stop: &AtomicBool,
    ) -> Result<f64> {
        let time = epoch();
        if time - self.last_deadline >= 30. {
            self.last_deadline = time;
            watch_deadlines(db, st, time)?;
        }
        self.reader.scan(db, &mut ui.desktop, st)?;
        let ready = self.reader.ready(db, st, time, on)?;
        let sends = queue::schedule(
            db,
            names,
            time,
            number(st, "answer_delay_seconds", 300.),
            true,
        )?;
        let selected = select_job(&ready, &sends.ready, &self.sends);
        let (mut table, mut idle) = self.reader.table(db, st, time, on, &ready)?;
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
        if let Some((name, _)) = &selected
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
                activity(
                    db,
                    "空闲，等待下一件到期的事或新消息",
                    &Value::Null,
                    &Value::Null,
                )?;
                Ok(idle.max(0.3))
            }
            Some((name, false)) => {
                let job = ready.iter().find(|j| j.name == name).unwrap();
                self.reader
                    .run_job(db, &mut ui.desktop, &mut ui.navigation, st, job, stop)?;
                Ok(0.)
            }
            Some((name, true)) => {
                let g = name.strip_prefix("send:").unwrap();
                let entry = self.sends.entry(g.to_string()).or_default();
                entry.0 = time;
                entry.1 += 1;
                let job = &sends.ready[g];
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
                if let Err(e) = delivery::send_due(db, ui, g, &cfg, Some(job)) {
                    send_failed(db, row, &e.to_string(), epoch())?
                } else {
                    db.execute(
                        "DELETE FROM kv WHERE key=?",
                        [format!("delivery_retry:{}", row["id"])],
                    )?;
                    self.reader.mark_sent(g)
                }
                Ok(0.)
            }
        }
    }
}
/// Starts the production worker. Isolated shadow/replay programs use Reader or the pure state transitions directly.
pub fn run(
    home: &Path,
    stop: Arc<AtomicBool>,
    mut model_tick: impl FnMut(&Settings, &mut Store) -> std::result::Result<(), String>,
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
            background.probe(db, &st, time)?;
            let (groups, names) = enabled(db, &st)?;
            let on = in_duty(&st, Utc::now());
            let reason = paused(db, time)?;
            if reason.is_some() || !on && !open_work(db, &names)? && !calibrating(db)? {
                activity(
                    db,
                    reason.unwrap_or("非值守时段，手上的题已全部答完，等待值守开始"),
                    &Value::Null,
                    &Value::Null,
                )?;
                if reason.is_none() {
                    background.archive(db, &st, time)?
                }
                return Ok(number(&st, "poll_seconds", 15.).clamp(1., 4.));
            }
            if st.values["duty_hours"]
                .as_str()
                .unwrap_or("")
                .trim()
                .is_empty()
                && time - state.idle_checked >= 600.
            {
                state.idle_checked = time;
                if !open_work(db, &names)? {
                    background.archive(db, &st, time)?
                }
            }
            model_tick(&st, &mut store).map_err(error)?;
            let db = store.connection_mut();
            if window.is_none() {
                window = Some(open_window(&st, &stop)?)
            }
            state.turn(
                db,
                window.as_mut().unwrap(),
                &st,
                &groups,
                &names,
                on,
                &stop,
            )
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
