use super::{
    Capture, Runner, Source, Status, Step, command_status, elapsed, load_json, path_or_cwd,
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn run(runner: &mut Runner) -> bool {
    let Some(database) = runner.options.db.clone().filter(|path| path.is_file()) else {
        runner.push(
            Step::new(
                "l4_production_observation",
                Status::EnvLimited,
                0.0,
                0,
                "L4 需要可读取的 SQLite 数据库，请通过 --db 指定。",
            )
            .failure("missing or unreadable --db for L4"),
        );
        return false;
    };
    let source = runner.options.source_kind;
    let prefix = match source {
        Source::HistoricalSnapshot => "historical_snapshot",
        Source::LiveProduction => "l4_live",
    };

    let t = Instant::now();
    let name = format!("{prefix}_db_and_ledger_consistency");
    let (db_step, consistent) = match crate::ops::inspect_database(&database) {
        Ok(info) => {
            let consistent = info["integrity"] == "ok"
                && info["ledger_errors"].as_array().is_some_and(Vec::is_empty);
            let source_kind = source.label();
            let integrity = field(&info["integrity"]);
            let ledger = field(&info["ledger_entries"]);
            let open = info["active_tickets"].as_array().map_or(0, Vec::len);
            let details = format!(
                "source_kind={source_kind}, integrity={integrity}, ledger_entries={ledger}, open={open}"
            );
            let count = info["max_question_id"].as_u64().unwrap_or_default();
            let reason = format!(
                "DB/ledger integrity={integrity}, ledger_errors={}",
                info["ledger_errors"]
            );
            let step = Step::new(
                &name,
                command_status(consistent),
                elapsed(t),
                count,
                details,
            )
            .extra("database", info);
            (
                if consistent {
                    step
                } else {
                    step.failure(reason)
                },
                consistent,
            )
        }
        Err(err) => (
            Step::new(&name, Status::Failed, elapsed(t), 0, "").failure(err.to_string()),
            false,
        ),
    };
    runner.push(db_step);

    let t = Instant::now();
    let name = format!("{prefix}_business_metrics_check");
    let metric_step = match collect_metrics(runner, &database) {
        Ok(report) => {
            let source_kind = source.label();
            let metrics = &report["kpis"];
            let autonomous = field(&metrics["autonomous_completion"]["rate"]);
            let accuracy = field(&metrics["true_accuracy"]["status"]);
            let reliability = &metrics["continuous_fault_free_runtime"];
            let duty_basis = field(&reliability["duty_schedule_basis"]);
            let faults = field(&reliability["business_fault_count"]);
            let sample_count = report["scope"]["total_questions_in_scope"]
                .as_u64()
                .unwrap_or_default();
            let details = format!(
                "source_kind={source_kind}, autonomous={autonomous}, accuracy={accuracy}, duty_basis={duty_basis}, faults={faults}"
            );
            Step::new(name, Status::Passed, elapsed(t), sample_count, details)
                .extra("metrics", report)
        }
        Err(err) => Step::new(name, Status::Failed, elapsed(t), 0, "").failure(err.to_string()),
    };
    let metrics_ok = metric_step.status == Status::Passed;
    runner.push(metric_step);

    if source == Source::HistoricalSnapshot {
        runner.push(Step::new(
            "l4_live_rust_production_observation",
            Status::NotExecuted,
            0.0,
            0,
            "本次输入为历史快照。当前生产服务的只读健康探针未执行。",
        ));
        return false;
    }
    let t = Instant::now();
    let port = runner.options.port;
    let observed = live_overview(port);
    let health_step = match &observed {
        Ok(body) => {
            let alive = body["service"]["worker_alive"] == true;
            let step = Step::new(
                "l4_live_service_health_probe",
                command_status(alive),
                elapsed(t),
                1,
                format!("port={port}, worker_alive={alive}"),
            );
            if alive {
                step
            } else {
                step.failure("live service worker_alive is false")
            }
        }
        Err(err) => Step::new(
            "l4_live_service_health_probe",
            Status::EnvLimited,
            elapsed(t),
            0,
            format!("无法完成本机生产服务的只读检查，端口 {port}。"),
        )
        .failure(format!("live workbench 127.0.0.1:{port}: {err}")),
    };
    let live = health_step.status == Status::Passed;
    runner.push(health_step);
    let Ok(body) = observed else {
        return false;
    };
    let intake = intake_probe(&body, chrono::Utc::now().timestamp());
    let ready = intake.status == Status::Passed;
    runner.push(intake);
    consistent && metrics_ok && live && ready
}

fn collect_metrics(runner: &Runner, database: &Path) -> Result<Value> {
    let tmp = tempfile::tempdir().context("create isolated metrics output directory")?;
    let report = tmp.path().join("metrics.json");
    let database = path_or_cwd(database)?;
    let data_dir = match &runner.options.data_dir {
        Some(path) => path_or_cwd(path)?,
        None => database
            .parent()
            .context("database has no parent directory")?
            .to_path_buf(),
    };
    let mut command = runner.own_command("metrics")?;
    command
        .arg("--db")
        .arg(database)
        .arg("--data-dir")
        .arg(data_dir)
        .args([
            "--source-kind",
            runner.options.source_kind.label(),
            "--exclude-test-groups",
            "--out-json",
        ])
        .arg(&report);
    if let Some(reviews) = &runner.options.reviews {
        command.arg("--reviews").arg(path_or_cwd(reviews)?);
    }
    let result = Capture::read(&mut command).context("start read-only metrics")?;
    result.verify_success("read-only metrics")?;
    let document = load_json(&report)?;
    anyhow::ensure!(
        document["scope"]["total_questions_in_scope"].is_u64()
            && document["kpis"]["autonomous_completion"]
                .get("rate")
                .is_some()
            && document["kpis"]["true_accuracy"]["status"].is_string()
            && document["kpis"]["continuous_fault_free_runtime"]["duty_schedule_basis"].is_string()
            && document["kpis"]["continuous_fault_free_runtime"]["business_fault_count"].is_u64(),
        "read-only metrics output is missing required scope or KPI fields",
    );
    Ok(document)
}

fn live_overview(port: u16) -> Result<Value> {
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?;
    let response = http
        .get(format!(
            "http://127.0.0.1:{port}/api/overview?check_intake=1"
        ))
        .send()?
        .error_for_status()?;
    let body: Value =
        serde_json::from_reader(response).context("invalid workbench overview JSON")?;
    Ok(body)
}

fn field(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

// A running worker may still be unable to read a single group. Use the
// same local overview sample for both probes. Never copy raw group errors,
// titles or chat contents to a report.
fn intake_probe(body: &Value, now: i64) -> Step {
    const NAME: &str = "l4_live_intake_probe";
    let start = Instant::now();
    let parse = |value: &Value| chrono::DateTime::parse_from_rfc3339(value.as_str()?).ok();
    let started = parse(&body["service"]["started_at"]);
    // A read older than the maximum error backoff no longer describes
    // current intake. Honour installations using a longer polling period.
    let probe = &body["intake_probe"];
    let horizon = probe["poll_seconds"]
        .as_f64()
        .unwrap_or_default()
        .max(300.)
        .ceil() as i64;
    let window = probe["window_present"].as_bool();
    let mut active = 0;
    let mut ready = 0;
    let mut errors = 0;
    let mut offline = 0;
    for group in body["groups"].as_array().into_iter().flatten() {
        if group["active"] != true {
            continue;
        }
        active += 1;
        if let Some(error) = group["last_error"].as_str().filter(|s| !s.is_empty()) {
            errors += 1;
            offline += u64::from(error == "WECOM_NOT_RUNNING");
        } else if let (Some(last), Some(since)) = (parse(&group["last_ok_at"]), started)
            && last >= since
            && (now.saturating_sub(horizon)..=now).contains(&last.timestamp())
        {
            ready += 1;
        }
    }
    let details = format!(
        "active={active}, recent_since_start={ready}, errors={errors}, client_offline={offline}, window_present={window:?}, horizon_seconds={horizon}"
    );
    let limited = |reason: &str| {
        Step::new(NAME, Status::EnvLimited, elapsed(start), active, &details).failure(reason)
    };
    if body["paused"] == true || body["remote"].as_str().is_some_and(|v| !v.is_empty()) {
        return limited("automatic intake is paused or under manual control");
    }
    if body["test_mode"].is_object() {
        return limited("test mode cannot verify production intake");
    }
    if active == 0 {
        return limited("no active groups available for live intake observation");
    }
    if window == Some(false) {
        return Step::new(NAME, Status::Failed, elapsed(start), active, details)
            .failure("no matching WeCom main window in the worker session");
    }
    if errors > 0 {
        return Step::new(NAME, Status::Failed, elapsed(start), active, details).failure(
            if offline == active {
                "WECOM_NOT_RUNNING on all active groups"
            } else {
                "active group read errors remain"
            },
        );
    }
    if window.is_none() {
        return limited("service did not provide a local WeCom window observation");
    }
    if ready != active {
        return limited(
            "awaiting a recent successful read of each active group since service startup",
        );
    }
    Step::new(NAME, Status::Passed, elapsed(start), active, details)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn inspect(body: &Value) -> Step {
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:10Z")
            .unwrap()
            .timestamp();
        intake_probe(body, now)
    }

    #[test]
    fn fs_infra_038_worker_heartbeat_does_not_prove_intake() {
        let mut body = json!({
            "service":{"worker_alive":true,"started_at":"2026-01-01T09:00:00+09:00"},
            "test_mode":null, "paused":false, "intake_probe":{"window_present":true, "poll_seconds":15},
            "groups":[
                {"active":true,"name":"synthetic","last_ok_at":"2025-12-31T23:59:59Z","last_error":"WECOM_NOT_RUNNING"},
                {"active":false,"last_error":"WECOM_NOT_RUNNING"}
            ]
        });
        let absent = inspect(&body);
        assert_eq!(absent.status, Status::Failed);
        assert_eq!(absent.sample_count, 1);
        assert!(absent.details.contains("client_offline=1"));
        body["groups"][0]["last_error"] = Value::Null;
        assert_eq!(inspect(&body).status, Status::EnvLimited);
        body["groups"][0]["last_ok_at"] = json!("2026-01-01T00:00:02Z");
        assert_eq!(inspect(&body).status, Status::Passed);
        let mut issue = body.clone();
        issue["intake_probe"]["window_present"] = Value::Null;
        assert_eq!(inspect(&issue).status, Status::EnvLimited);
        issue["intake_probe"]["window_present"] = json!(false);
        assert_eq!(inspect(&issue).status, Status::Failed);
        issue["groups"][0]["last_error"] = json!("GROUP_CHANGED_WHILE_READING:WECOM_NOT_RUNNING");
        issue["intake_probe"]["window_present"] = json!(true);
        let error = inspect(&issue);
        assert_eq!(error.status, Status::Failed);
        assert!(error.details.contains("client_offline=0"));
        let mut stale = body.clone();
        stale["groups"][0]["last_ok_at"] = json!("2026-01-01T00:00:11Z");
        assert_eq!(inspect(&stale).status, Status::EnvLimited);
        stale["service"]["started_at"] = json!("2025-12-31T23:00:00Z");
        stale["groups"][0]["last_ok_at"] = json!("2025-12-31T23:55:09Z");
        assert_eq!(inspect(&stale).status, Status::EnvLimited);
        stale["intake_probe"]["poll_seconds"] = json!(600);
        assert_eq!(inspect(&stale).status, Status::Passed);
        body["groups"][1]["active"] = json!(true);
        body["groups"][1]["last_error"] = json!("GROUP_CHANGED_WHILE_READING:synthetic");
        assert_eq!(inspect(&body).status, Status::Failed);
        assert!(
            !serde_json::to_string(&inspect(&body))
                .unwrap()
                .contains("synthetic")
        );
        body["groups"][1]["active"] = json!(false);
        for (key, value) in [
            ("test_mode", json!({"on":true})),
            ("paused", json!(true)),
            ("remote", json!("synthetic")),
        ] {
            let mut held = body.clone();
            held[key] = value;
            assert_eq!(inspect(&held).status, Status::EnvLimited);
        }
        body["groups"][0]["active"] = json!(false);
        assert_eq!(inspect(&body).status, Status::EnvLimited);
        assert_eq!(inspect(&Value::Null).status, Status::EnvLimited);
    }
}
