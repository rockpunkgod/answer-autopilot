//! Read-only overview assembled from the same store as the worker.
mod architecture;
use crate::{
    config::{Settings, truthy},
    cursor::{ledger::kv, queue, reader_data},
    duty::{group_on, in_duty},
    history_api::{ApiError, rows, status_text},
    settings_view::key,
};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, time::UNIX_EPOCH};

type Result<T> = std::result::Result<T, ApiError>;
fn strv<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn cfg<'a>(s: &'a Settings, key: &str) -> &'a str {
    s.values[key].as_str().unwrap_or("")
}
fn on(s: &Settings, key: &str) -> bool {
    truthy(&s.values[key])
}
fn number(s: &Settings, key: &str) -> f64 {
    s.values[key].as_f64().unwrap_or(0.)
}
fn get(db: &Connection, key: &str) -> Result<Value> {
    Ok(kv(db, key)?.unwrap_or_default())
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn tv(v: &Value, key: &str) -> f64 {
    v[key].as_f64().unwrap_or(0.)
}

pub struct Runtime<'a> {
    pub moment: DateTime<Utc>,
    pub pid: u32,
    pub started_at: &'a str,
    pub worker_alive: bool,
    pub worker_restarts: u32,
    /// Local-model/search health and the current supervisor's heartbeat age.
    pub health: &'a Value,
}

fn read_up_to(db: &Connection, group: &str) -> Result<Value> {
    let saved = get(db, &format!("read_boundary:{group}"))?;
    let latest = reader_data::latest_on_screen(db, group)?;
    let cursor = reader_data::boundary_matches(db, group, &saved, latest)?
        .then(|| list(&saved["tail"]).iter().find(|v| v["side"] != "center"))
        .flatten();
    let stored = if cursor.is_none() || saved["preview"].is_null() {
        rows(db,"SELECT side,sender,kind,fingerprint,text,seen_at FROM screen_messages WHERE group_name=? AND side<>'center'
            AND role NOT IN ('context','record','recalled') ORDER BY id DESC LIMIT 1",[group])?.pop()
    } else {
        None
    };
    let Some(last) = cursor.or(stored.as_ref()) else {
        return Ok(Value::Null);
    };
    let excerpt = if cursor.is_some() && !saved["preview"].is_null() {
        saved["preview"].clone()
    } else if let Some(stored) = stored.as_ref()
        && ["side", "sender", "kind", "fingerprint"]
            .iter()
            .all(|k| last[*k] == stored[*k])
    {
        json!(strv(stored, "text").chars().take(40).collect::<String>())
    } else {
        json!("[未保存摘录]")
    };
    let who = if last["side"] == "right" {
        "本账号"
    } else {
        last["sender"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("?")
    };
    Ok(
        json!({"who":who,"what":if last["kind"]=="image"{json!("[图片]")}else{excerpt},"at":last["seen_at"]}),
    )
}

fn activities(db: &Connection, now: f64, alive: bool) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    for row in rows(
        db,
        "SELECT key,value FROM kv WHERE key LIKE 'activity:%'",
        [],
    )? {
        if let Ok(mut value) = serde_json::from_str::<Value>(strv(&row, "value")) {
            value["slot"] = json!(if row["key"] == "activity:window" {
                "window"
            } else {
                "model"
            });
            let since = value["since"].as_f64().filter(|s| *s != 0.).unwrap_or(now);
            value["seconds"] = json!((now - since).round_ties_even() as i64);
            items.push(value);
        }
    }
    if !alive {
        items.insert(
            0,
            json!({"slot":"window","what":"工作进程未运行（正在重启）","seconds":0}),
        );
    }
    items.sort_by_key(|v| (v["slot"] != "window", -v["seconds"].as_i64().unwrap_or(0)));
    Ok(items)
}

fn epoch(s: &str) -> Option<f64> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_micros() as f64 / 1e6);
    }
    let dt = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f"))
        .or_else(|_| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d").map(|d| d.and_hms_opt(0, 0, 0).unwrap())
        })
        .ok()?;
    Some(
        Local
            .from_local_datetime(&dt)
            .earliest()?
            .timestamp_micros() as f64
            / 1e6,
    )
}
pub(crate) const OPEN: &str = "'COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED','SENDING'";
pub fn late_questions(db: &Connection, s: &Settings, now: f64) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    for row in rows(
        db,
        &format!(
            "SELECT id,group_name,student,status,ack_state,created_at FROM questions q
             WHERE status IN ({OPEN}) AND NOT ({})",
            crate::worker::NOT_STARTED
        ),
        [],
    )? {
        let Some(since) = get(db, &format!("deadline_from:{}", row["id"]))?
            .as_f64()
            .filter(|t| *t > 0.)
            .or_else(|| epoch(strv(&row, "created_at")))
        else {
            continue;
        };
        let age = now - since;
        let kind = if age > number(s, "answer_deadline_minutes") * 60. {
            "answer"
        } else if age > number(s, "ack_deadline_minutes") * 60.
            && row["status"] != "COLLECTING"
            && matches!(strv(&row, "ack_state"), "PENDING" | "DUE")
        {
            "ack"
        } else {
            continue;
        };
        result.push(json!({"id":row["id"],"group":row["group_name"],"student":row["student"],"kind":kind,"minutes":(age/60.).floor() as i64,"status":row["status"]}));
    }
    Ok(result)
}

pub(crate) fn holder(db: &Connection, now: f64) -> Result<Value> {
    Ok(active_holder(get(db, "remote:takeover")?, now))
}

// A clock change can split the record: a new heartbeat may have replaced
// only "seen". Keep the newer part and shift the older part as a unit.
// Reads remain pure. Only the window owner or a renewal persists the result.
pub(crate) fn active_holder(mut h: Value, now: f64) -> Value {
    let mut ceiling = now;
    let mut shift = 0.;
    for key in ["seen", "input", "since"] {
        let Some(stamp) = h[key].as_f64() else {
            continue;
        };
        shift = f64::max(shift, stamp - ceiling);
        ceiling = stamp - shift;
        if shift > 0. {
            h[key] = json!(ceiling);
        }
    }
    if !truthy(&h)
        || now - tv(&h, "seen") > 45.
        || now - tv(&h, "input") > 180.
        || now - tv(&h, "since") > 1800.
    {
        Value::Null
    } else {
        h
    }
}
pub(crate) fn pause_state(db: &Connection, alive: bool) -> Result<(bool, Value)> {
    use crate::workbench_router::performance;
    // The marker and the ordinary pause flag are changed together. A page
    // refresh must see one state even when another operator just exited.
    let mut stmt = db.prepare_cached(
        "SELECT (SELECT value FROM kv WHERE key='paused'),
                (SELECT value FROM kv WHERE key=?1),
                (SELECT value FROM kv WHERE key='activity:window')",
    )?;
    let [pause, mut check, window] = stmt.query_row([performance::KEY], |row| {
        let read = |i: usize| -> rusqlite::Result<Value> {
            Ok(row
                .get::<_, Option<String>>(i)?
                .as_deref()
                .map(crate::cursor::ledger::decode)
                .transpose()?
                .unwrap_or_default())
        };
        Ok([read(0)?, read(1)?, read(2)?])
    })?;
    if check.is_object() {
        let free = alive
            && truthy(&pause)
            && window["what"] == performance::ACTIVITY
            && window["check_id"] == check["id"];
        check["window_ready"] = json!(free);
        check["ready"] = json!(free && window["models_idle"] == true);
    }
    Ok((truthy(&pause), check))
}

fn yielded(db: &Connection, window: &Value) -> Result<bool> {
    use crate::workbench_router::performance;
    let what = strv(window, "what");
    if what == performance::ACTIVITY {
        let check = get(db, performance::KEY)?;
        return Ok(check.is_object() && check["id"] == window["check_id"]);
    }
    // An active lease is checked separately, immediately before phone input.
    Ok(what.starts_with("手机") || what == "已暂停" && truthy(&get(db, "paused")?))
}
pub(crate) fn window_yielded(db: &Connection) -> Result<bool> {
    yielded(db, &get(db, "activity:window")?)
}
pub fn remote_state(db: &Connection, device: &str, now: f64) -> Result<Value> {
    let h = holder(db, now)?;
    let window = get(db, "activity:window")?;
    let v = if h.is_null() {
        Value::Null
    } else {
        json!({"name":h["name"],"mine":h["device"]==device,
        "idle_left":((180.-(now-tv(&h,"input"))).round_ties_even() as i64).max(0)})
    };
    Ok(json!({"holder":v,"yielded":yielded(db,&window)?,"window":strv(&window,"what")}))
}

pub fn overview(db: &Connection, s: &Settings, rt: &Runtime) -> Result<Value> {
    let now = rt.moment.timestamp_micros() as f64 / 1e6;
    let today = rt.moment.with_timezone(&Local).date_naive().to_string();
    let duty = in_duty(s, rt.moment);
    let configured = list(&s.values["groups"]);
    let counts = rows(
        db,
        "SELECT status,created_at FROM questions WHERE status!='IGNORED'",
        [],
    )?;
    let status = status_text();
    let today_matches = |r: &&Value| strv(r, "created_at").starts_with(&today);
    let today_rows = counts.iter().filter(today_matches).collect::<Vec<_>>();
    let stats = json!({"today":today_rows.len(),"today_sent":today_rows.iter().filter(|r|r["status"]=="SENT").count(),"total":counts.len(),
        "failed":counts.iter().filter(|r|r["status"]=="FAILED").count(),
        "open":counts.iter().filter(|r|status.get(strv(r,"status")).is_some() && !matches!(strv(r,"status"),"SENT"|"IGNORED"|"SKIPPED"|"HUMAN"|"FAILED")).count()});
    let mut groups = Vec::new();
    let mut enabled = Vec::new();
    for mut g in rows(db, "SELECT * FROM groups ORDER BY rowid", [])? {
        if !configured.contains(&g["name"]) {
            continue;
        }
        let name = strv(&g, "name").to_owned();
        let active = group_on(s, &g);
        if active {
            enabled.push(name.clone());
        }
        g["active"] = json!(active);
        g["calibrating"] = json!(truthy(&get(db, &format!("calibrate:{name}"))?));
        g["viewport_retries"] = kv(db, &format!("viewport_retries:{name}"))?.unwrap_or(json!(0));
        g["read_up_to"] = read_up_to(db, &name)?;
        g["retry_in"] = json!(((tv(&g, "retry_at") - now).round_ties_even() as i64).max(0));
        g["open"] = json!(db.query_row(
            &format!("SELECT COUNT(*) FROM questions WHERE group_name=? AND status IN ({OPEN})"),
            [name],
            |r| r.get::<_, i64>(0)
        )?);
        groups.push(g);
    }
    let ready = queue::jobs(db, &enabled, now, number(s, "answer_delay_seconds"), true)?;
    let state = get(db, queue::KEY)?;
    let order = list(&state["order"])
        .iter()
        .filter_map(Value::as_str)
        .chain(ready.keys().map(String::as_str));
    let mut seen = std::collections::HashSet::new();
    let delivery=order.filter_map(|g|{
        if !seen.insert(g){return None}let item=ready.get(g)?;
        Some(json!({"group":g,"question_id":item["row"]["id"],"kind":item["kind"],"sent_segments":item["row"]["sent_segments"]}))
    }).collect::<Vec<_>>();
    let activities = activities(db, now, rt.worker_alive)?;
    let scheduler = get(db, "scheduler")?;
    let held = rows(
        db,
        "SELECT key FROM kv WHERE key LIKE 'delivery_hold:%'",
        [],
    )?
    .iter()
    .filter_map(|r| strv(r, "key").split(':').nth(1)?.parse::<i64>().ok())
    .collect::<Vec<_>>();
    let (paused, check) = pause_state(db, rt.worker_alive)?;
    let writing = if on(s, "writing_vision") {
        get(db, "writing_vision_status")?
    } else {
        Value::Null
    };
    let has_key = !key(&s.home, "deepseek.key", "DEEPSEEK_API_KEY").is_empty();
    let architecture = architecture::view(
        db,
        s,
        rt,
        &groups,
        &activities,
        &scheduler,
        &held,
        &delivery,
        &writing,
        duty,
        paused,
        has_key,
        &today,
    )?;
    let heartbeat = match rt.health.get("heartbeat_age") {
        Some(age) => age.as_u64(),
        // Standalone/offline snapshots do not have a supervisor.
        None => fs::metadata(s.home.join("heartbeat"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|v| (now - v.as_secs_f64()).max(0.).round_ties_even() as u64),
    };
    Ok(json!({
        "service":{"pid":rt.pid,"started_at":rt.started_at,"worker_alive":rt.worker_alive,"worker_restarts":rt.worker_restarts,"heartbeat_age":heartbeat},
        "paused":paused,"performance_check":check,"remote":holder(db,now)?["name"],"duty":{"hours":s.values["duty_hours"],"weekend_start":s.values["weekend_duty_start"],"timezone":s.values["duty_timezone"],"active":duty},
        "test_mode":if on(s,"test_mode"){json!({"on":s.values["test_mode"],"group":s.values["test_group"]})}else{Value::Null},
        "writing_vision":writing,"key_configured":has_key,"archive_needs_directory":on(s,"archive_enabled")&&cfg(s,"archive_repo_dir").trim().is_empty(),
        "stats":stats,"groups":groups,"delivery_queue":delivery,"activities":activities,"scheduler":scheduler,"held":held,"late":late_questions(db,s,now)?,
        "deadlines":{"ack":s.values["ack_deadline_minutes"],"answer":s.values["answer_deadline_minutes"]},
        "architecture":architecture,"events":rows(db,"SELECT * FROM events ORDER BY id DESC LIMIT 12",[])?, "status_text":status
    }))
}
