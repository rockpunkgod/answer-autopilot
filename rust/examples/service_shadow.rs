//! Exercise the real service and supervisor using a child with no messaging/model integrations.
use answer_autopilot::{
    balance::HttpBalance,
    config::Settings,
    history_api::ApiError,
    service::{self, Control, Integrations},
    workbench_router::{Host, HostOperation},
};
use rusqlite::Connection;
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};
struct Offline;
impl Host for Offline {
    fn execute(
        &mut self,
        op: HostOperation,
        _: &Settings,
        _: &Connection,
        _: &Value,
    ) -> Result<Value, ApiError> {
        Err(ApiError {
            status: 503,
            message: format!("shadow has no archived {op:?} receipt"),
        })
    }
    fn frame(&mut self, _: &Settings, _: Option<&str>) -> Result<Vec<u8>, ApiError> {
        Err(ApiError {
            status: 503,
            message: "shadow has no desktop".into(),
        })
    }
    fn fetch_balance(&mut self, _: &str) -> Result<HttpBalance, String> {
        Err("no shadow balance".into())
    }
}
impl Integrations for Offline {
    fn host(&self) -> Box<dyn Host + Send> {
        Box::new(Offline)
    }
    fn start(&self, _: &Settings, _: Arc<Control>) -> Result<Vec<JoinHandle<()>>, String> {
        Ok(vec![])
    }
}
fn work(home: &Path) -> Result<i32, String> {
    let Some(_instance) = service::single_instance("run", home)? else {
        return Ok(0);
    };
    let pid = std::process::id().to_string();
    fs::write(home.join("test-worker.pid"), &pid).map_err(|e| e.to_string())?;
    loop {
        if fs::remove_file(home.join("test-worker-exit")).is_ok() {
            return Ok(7);
        }
        // Freeze a single synthetic generation for the real watchdog interval.
        // Its replacement must start beating without any operator intervention.
        if !fs::read_to_string(home.join("test-worker-hold")).is_ok_and(|v| v.trim() == pid) {
            fs::write(home.join("heartbeat"), chrono::Local::now().to_rfc3339())
                .map_err(|e| e.to_string())?;
        }
        thread::sleep(Duration::from_millis(125));
    }
}
fn run() -> Result<i32, String> {
    let home = PathBuf::from(
        env::var_os("ANSWER_AUTOPILOT_HOME").ok_or("explicit temporary home required")?,
    );
    if !home.join("service-shadow-only").is_file() {
        return Err("service shadow requires its isolated fixture marker".into());
    }
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    match env::args().nth(1).as_deref() {
        Some("open" | "--background") => service::open(&home, &exe, true),
        Some("service") if env::args().nth(2).as_deref() == Some("--standby") => {
            service::run_standby(
                &home,
                &exe,
                &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../helpdesk/autopilot"),
                Arc::new(Offline),
                std::net::Ipv4Addr::LOCALHOST,
            )
        }
        Some("service") => service::run_with_phone_bind(
            &home,
            &exe,
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../helpdesk/autopilot"),
            Arc::new(Offline),
            std::net::Ipv4Addr::LOCALHOST,
        ),
        Some("run") => {
            if env::args().nth(2).as_deref() == Some("--supervised") {
                Control::watch_supervisor()?;
            }
            work(&home)
        }
        _ => Err("expected open --background, service, or run".into()),
    }
}
fn main() -> ExitCode {
    match run() {
        Ok(s) => ExitCode::from(s as u8),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
