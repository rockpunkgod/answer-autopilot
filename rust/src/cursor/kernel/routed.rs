//! One window operation selected by the existing six-group scheduler. It remains the sole
//! dispatcher, so reading and sending in either backend share the same window turn.
use super::*;
use crate::group_routing;
use rusqlite::OpenFlags;
use std::io::{self, BufRead, Write};

#[derive(Default)]
struct WindowJobs {
    reader: Reader,
    window: Option<WindowService>,
    stop: Arc<AtomicBool>,
}

impl WindowJobs {
    fn perform(
        &mut self,
        st: &Settings,
        request: &Value,
        open: impl FnOnce(&Settings, &Arc<AtomicBool>) -> Result<WindowService>,
    ) -> Result<Value> {
        let group = request["group"]
            .as_str()
            .ok_or_else(|| error("缺少调度群名"))?;
        group_routing::require_group(st, group).map_err(error)?;
        let action = request["action"].as_str().unwrap_or("");
        if !matches!(action, "read" | "context" | "send") {
            return Err(error("不支持的窗口任务"));
        }
        let mut db = Connection::open_with_flags(
            st.home.join("autopilot.db"),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        db.busy_timeout(Duration::from_secs(30))?;
        if action != "read" {
            let id = request["id"]
                .as_i64()
                .ok_or_else(|| error("缺少工单编号"))?;
            group_routing::require_ticket(&db, st, group, id).map_err(error)?;
        }
        let (_, names) = enabled(&db, st)?;
        if !names.iter().any(|n| n == group) || paused_with_clock(&mut db, epoch)?.is_some() {
            return Ok(json!({"executed":false}));
        }
        let row = if action == "context" {
            let Some(row) = rows(
                &db,
                "SELECT * FROM questions WHERE id=? AND group_name=? AND status='NEEDS_CONTEXT'
                    AND next_try_at<=? AND NOT EXISTS(SELECT 1 FROM kv WHERE key='review:'||questions.id)",
                params![request["id"].as_i64(), group, epoch()],
            )?
            .pop() else {
                return Ok(json!({"executed":false}));
            };
            row
        } else {
            Value::Null
        };
        if self.window.is_none() {
            self.window = Some(open(st, &self.stop)?);
        }
        let ui = self.window.as_mut().unwrap();
        let (mode, cache, hours, known) = read_config(st);
        ui.desktop.groups = known;
        ui.navigation.read_cursor_mode = mode;
        ui.navigation.cache_root = cache;
        ui.navigation.lookback_hours = hours;
        ui.navigation.ack_text = st.values["ack_text"].as_str().unwrap_or("收到").into();
        if action == "send" {
            let kind = request["kind"]
                .as_str()
                .filter(|v| matches!(*v, "ack" | "answer"))
                .ok_or_else(|| error("缺少发送类别"))?;
            let cfg = delivery::Settings {
                limit: st.values["max_message_chars"].as_i64().unwrap_or(500),
                reply_prefix: st.values["reply_prefix"].as_str().unwrap_or_default(),
                ack_text: st.values["ack_text"].as_str().unwrap_or_default(),
                answer_delay: number(st, "answer_delay_seconds", 300.),
                segment_interval: number(st, "segment_interval_seconds", 2.),
            };
            let expected = json!({"kind":kind,"row":{"id":request["id"]}});
            let id = request["id"]
                .as_i64()
                .ok_or_else(|| error("缺少工单编号"))?;
            let progress = |db: &Connection| {
                db.query_row("SELECT COALESCE(ack_state,''),COALESCE(sent_segments,0),status FROM questions WHERE id=? AND group_name=?",params![id,group],
                |r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?)))
            };
            let before = progress(&db)?;
            delivery::send_due(&mut db, ui, group, &cfg, Some(&expected))?;
            let after = progress(&db)?;
            let confirmed = if kind == "ack" {
                before.0 != after.0 && after.0 == "SENT"
            } else {
                after.1 > before.1 || (before.2 != after.2 && after.2 == "SENT")
            };
            if !confirmed {
                return Ok(json!({"executed":false}));
            }
            self.reader.mark_sent(group);
        } else {
            let job = ReadJob::dispatched(group, row);
            if !self.reader.run_job(
                &mut db,
                &mut ui.desktop,
                &mut ui.navigation,
                st,
                &job,
                &self.stop,
            )? {
                return Ok(json!({"executed":false}));
            }
        }
        Ok(json!({"executed":true}))
    }
}

pub fn serve(home: &Path) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut jobs = WindowJobs::default();
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let result = serde_json::from_str::<Value>(&line)
            .map_err(error)
            .and_then(|request| jobs.perform(&Settings::load(home), &request, open_window));
        let reply = result.unwrap_or_else(|e| json!({"error":e.to_string()}));
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_read_reaches_the_window_outside_the_answer_window() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
        let db = store.connection();
        let mut st = Settings::load(dir.path());
        let moment = Utc::now();
        let start = moment + chrono::Duration::hours(3);
        let end = start + chrono::Duration::hours(1);
        st.values["duty_hours"] = json!(format!("{}-{}", start.format("%H:%M"), end.format("%H:%M")));
        st.values["weekend_duty_start"] = json!(start.format("%H:%M").to_string());
        st.values["duty_timezone"] = json!("UTC");
        st.values["test_mode"] = json!(false);
        st.values["groups"] = json!(["fixture-reading", "fixture-closed"]);
        assert!(!in_duty(&st, moment));
        db.execute(
            "INSERT INTO groups(name, enabled) VALUES ('fixture-reading',1),('fixture-closed',0)",
            [],
        )
        .unwrap();
        let mut jobs = WindowJobs::default();
        // Stop at the window factory. This exercises the request path without opening WeCom.
        let mut request = |group: &str| {
            jobs.perform(&st, &json!({"action":"read", "group":group}), |_, _| {
                Err(error("synthetic window requested"))
            })
        };
        assert!(request("fixture-reading").unwrap_err().to_string().contains("synthetic window requested"));
        assert_eq!(request("fixture-closed").unwrap()["executed"], false);
        put(db, "paused", &json!(true)).unwrap();
        assert_eq!(request("fixture-reading").unwrap()["executed"], false);
    }
}
