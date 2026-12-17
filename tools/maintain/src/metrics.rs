use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use clap::Parser;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
mod accuracy;
mod cost;
mod reliability;
mod report;
#[cfg(test)]
mod tests;
mod tickets;
mod time;
use self::time::{Moment, timestamp};

fn string<'a>(v: &'a Value, k: &str, default: &'a str) -> &'a str {
    v[k].as_str().filter(|s| !s.is_empty()).unwrap_or(default)
}
fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}
fn integer(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .or_else(|| v.as_f64().map(|x| x as i64))
        .unwrap_or(0)
}
fn inc(v: &mut Value, k: &str, n: i64) {
    v[k] = json!(integer(&v[k]) + n);
}
fn round(x: f64, n: usize) -> f64 {
    format!("{x:.n$}").parse().unwrap_or(x)
}
fn ratio(n: i64, d: i64) -> Value {
    json!((d > 0).then(|| round(n as f64 / d as f64, 4)))
}
fn seconds(b: Moment, a: Moment) -> f64 {
    (b.timestamp_micros() - a.timestamp_micros()) as f64 / 1e6
}
fn read_json(p: &Path) -> Result<Value> {
    let s = fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?;
    serde_json::from_str(s.trim_start_matches('\u{feff}'))
        .with_context(|| format!("invalid JSON in {}", p.display()))
}
fn config(home: &Path, path: Option<&Path>) -> Result<Value> {
    let defaults = crate::common::root().join("rust/src/settings_defaults.json");
    let mut cfg = if defaults.is_file() {
        read_json(&defaults)?
    } else {
        json!({})
    };
    let config = path
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("config.json"));
    if let Ok(Value::Object(extra)) = read_json(&config) {
        cfg.as_object_mut()
            .context("invalid default settings")?
            .extend(extra);
    }
    Ok(cfg)
}
pub(crate) fn in_duty_now(home: &Path) -> Result<bool> {
    let cfg = config(home, None)?;
    let now = Utc::now().fixed_offset();
    let end = now + chrono::Duration::seconds(1);
    Ok(!time::Duty::new(&cfg).intervals(now, end).is_empty())
}
pub(crate) fn open_readonly(path: &Path) -> Result<Connection> {
    let connect = |p: &Path, flags| -> Result<Connection> {
        let db = Connection::open_with_flags(p, flags)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "query_only", true)?;
        db.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })?;
        Ok(db)
    };
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    if let Ok(c) = connect(path, flags) {
        return Ok(c);
    }
    let path = std::path::absolute(path)?;
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut uri = String::from("file:");
    if !raw.starts_with('/') {
        uri.push('/');
    }
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:._-~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    connect(Path::new(&uri), flags | OpenFlags::SQLITE_OPEN_URI)
        .with_context(|| format!("无法以只读模式打开数据库: {}", path.display()))
}
fn select(db: &Connection, sql: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
    let rows = stmt
        .query_map([], |r| {
            let mut item = json!({});
            for (i, k) in names.iter().enumerate() {
                item[k] = match r.get_ref(i)? {
                    ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Real(x) => json!(x),
                    ValueRef::Text(s) => json!(String::from_utf8_lossy(s)),
                };
            }
            Ok(item)
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}
#[derive(Default, Parser)]
#[command(
    args_override_self = true,
    name = "metrics",
    about = "Report quantitative metrics from a read-only Answer Autopilot database"
)]
struct Options {
    #[arg(long)]
    db: PathBuf,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    reviews: Option<PathBuf>,
    #[arg(long)]
    pricing: Option<PathBuf>,
    #[arg(long)]
    baseline: Option<PathBuf>,
    #[arg(long = "out-json")]
    json: Option<PathBuf>,
    #[arg(long = "out-md")]
    md: Option<PathBuf>,
    #[arg(long)]
    since: Option<String>,
    #[arg(long)]
    until: Option<String>,
    #[arg(long = "duty-hours")]
    hours: Option<String>,
    #[arg(long = "audited-missed", allow_negative_numbers = true)]
    missed: Option<i64>,
    #[arg(long = "source-kind", value_parser = ["live_production","historical_snapshot","synthetic_test","unspecified"])]
    source: Option<String>,
    #[arg(long = "source-label")]
    label: Option<String>,
    #[arg(long = "exclude-test-groups")]
    exclude: bool,
}
fn collect(o: &Options) -> Result<Value> {
    let dir = o
        .data_dir
        .as_deref()
        .unwrap_or_else(|| o.db.parent().unwrap_or(Path::new(".")));
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let mut cfg = config(dir, o.config.as_deref())?;
    if let Some(h) = &o.hours {
        cfg["duty_hours"] = json!(h);
    }
    let zone = time::timezone(&cfg);
    let duty = time::Duty::new(&cfg);
    let (since, until) = (
        timestamp(&json!(o.since), zone),
        timestamp(&json!(o.until), zone),
    );
    let in_scope = |r: &Value, k: &str| {
        let g = string(r, "group_name", "");
        if o.exclude
            && (["测试", "测试1群", "测试2群"].contains(&g)
                || !g.is_empty() && g == string(&cfg, "test_group", ""))
        {
            return false;
        }
        let t = timestamp(&r[k], zone);
        since.is_none_or(|s| t.is_some_and(|a| a >= s))
            && until.is_none_or(|s| t.is_some_and(|a| a <= s))
    };
    let mut db = open_readonly(&o.db)?;
    let tx = db.transaction()?;
    let questions = select(&tx, "SELECT * FROM questions ORDER BY id")?
        .into_iter()
        .filter(|q| in_scope(q, "created_at"))
        .collect::<Vec<_>>();
    let events = select(&tx, "SELECT * FROM events ORDER BY id")?
        .into_iter()
        .filter(|e| in_scope(e, "at"))
        .collect::<Vec<_>>();
    let mut kv = json!({});
    for r in select(&tx, "SELECT key,value FROM kv")? {
        if let Some(k) = r["key"].as_str() {
            kv[k] = r["value"]
                .as_str()
                .and_then(|v| serde_json::from_str(v).ok())
                .unwrap_or_else(|| r["value"].clone());
        }
    }
    tx.commit()?;
    drop(db);
    let tickets = tickets::classify(&questions, &events, &kv, &cfg, zone, &duty, o.missed);
    let reviews = accuracy::reviews(o.reviews.as_deref())?;
    let (usage, files) = cost::usage(dir, since, until)?;
    let prices = match o.pricing.as_ref().filter(|p| p.is_file()) {
        Some(p) => read_json(p)?,
        None => Value::Null,
    };
    let source = o.source.as_deref().unwrap_or("unspecified");
    let provenance=(source!="live_production").then_some("本报告非当前 Rust 正式版在线生产实例实测数据（source_kind != live_production），仅作历史基线或离线参考，严禁视作当前 Rust 生产版本实测结果。");
    Ok(
        json!({"schema_version":1,"generated_at":Utc::now().with_timezone(&zone).to_rfc3339_opts(chrono::SecondsFormat::Secs,false),"methodology_note":"工程运行与业务结果评估指标；与现有月度绩效统计保持独立。",
        "scope":{"db_source":o.db.file_name().unwrap_or_default().to_string_lossy(),"source_kind":source,"source_label":o.label,"provenance_warning":provenance,"exclude_test_groups":o.exclude,"since":o.since,"until":o.until,"total_questions_in_scope":questions.len(),"total_events_in_scope":events.len()},
        "kpis":{"true_accuracy":accuracy::accuracy(&reviews,&tickets.completed,&questions),"autonomous_completion":tickets.report,"cost_per_ticket":cost::cost(&usage,&files,tickets.completed.len(),&tickets.failed,&prices),"continuous_fault_free_runtime":reliability::reliability(&questions,&events,&tickets,zone,&duty,since,until)}}),
    )
}
pub fn run(args: &[String]) -> Result<i32> {
    let o = match Options::try_parse_from(
        std::iter::once("metrics").chain(args.iter().map(String::as_str)),
    ) {
        Ok(options) => options,
        Err(err) => {
            let code = err.exit_code();
            err.print()?;
            return Ok(code);
        }
    };
    let mut r = collect(&o)?;
    if let Some(path) = &o.baseline {
        r["comparison"] = report::compare(&r, &read_json(path)?)?;
    }
    if let Some(path) = &o.json {
        crate::common::write_json(path, &r)?;
    }
    if let Some(path) = &o.md {
        crate::common::write_file(path, report::markdown(&r))?;
    }
    if o.json.is_none() && o.md.is_none() {
        println!("{}", serde_json::to_string_pretty(&r)?);
    }
    Ok(0)
}
