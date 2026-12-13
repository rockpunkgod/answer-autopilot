//! Local workbench service and the Windows desktop entry point.
pub mod archive;
pub(crate) mod health;
mod host;
mod integrations;
pub mod keeper;
mod listener;
pub mod log;
pub mod mail;
mod phone;
pub mod probes;
pub mod question_review;
#[cfg(windows)]
pub mod screen;
pub use integrations::{Production, bundle_dir};
#[cfg(all(windows, test, feature = "native-ocr"))]
mod launch_tests;
#[cfg(windows)]
#[path = "../shared/service_launch.rs"]
mod service_launch;
mod standby;
mod supervisor;

use crate::{
    config::Settings,
    history_api::ApiError,
    overview::Runtime,
    workbench_router::{
        Host, Reply, Workbench,
        http::{LocalRequest, dispatch},
    },
};
use chrono::{Local, SecondsFormat, Utc};
use sha1::{Digest, Sha1};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
pub use supervisor::Control;
use tiny_http::{Header, Request, Response, Server, StatusCode};

pub fn ocr_files(executable:&Path)->(std::path::PathBuf,std::path::PathBuf){
    let root=executable.parent().unwrap_or_else(||Path::new("."));
    let internal=resource_root(root).join("_internal");
    (internal.join("onnxruntime/capi/onnxruntime.dll"),internal.join("rapidocr/models"))
}

fn resource_root(root: &Path) -> &Path {
    if root.file_name().is_some_and(|name| name.eq_ignore_ascii_case("rust"))
        && let Some(parent) = root.parent()
        && parent.join("_internal/helpdesk/autopilot/verified_papers.json").is_file() {
        return parent;
    }
    root
}

/// A service owns one workbench, one supervisor, and the background integrations sharing its stop signal.
pub trait Integrations: Send + Sync {
    fn host(&self) -> Box<dyn Host + Send>;
    fn start(
        &self,
        settings: &Settings,
        control: Arc<Control>,
    ) -> Result<Vec<JoinHandle<()>>, String>;
}

#[cfg(windows)]
pub struct InstanceGuard(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}
#[cfg(not(windows))]
pub struct InstanceGuard(std::fs::File);

pub fn single_instance(role: &str, home: &Path) -> Result<Option<InstanceGuard>, String> {
    // ops passes a canonical Windows path, while shortcuts and explicit homes
    // can reach the same database through a regular path or a junction. All
    // entry points create home before claiming the service or worker lock.
    let home = home.canonicalize().map_err(|e| e.to_string())?;
    let path = home.components().collect::<std::path::PathBuf>();
    let hash = format!(
        "{:x}",
        Sha1::digest(path.to_string_lossy().to_lowercase().as_bytes())
    );
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
            System::Threading::CreateMutexW,
        };
        let identity = host::wide(std::ffi::OsStr::new(&format!(
            "Local\\AnswerAutopilot-{role}-{}",
            &hash[..12]
        )));
        let raw = unsafe { CreateMutexW(std::ptr::null(), 0, identity.as_ptr()) };
        let last = unsafe { GetLastError() };
        if raw.is_null() {
            return Err(std::io::Error::from_raw_os_error(last as i32).to_string());
        }
        let guard = InstanceGuard(raw);
        Ok((last != ERROR_ALREADY_EXISTS).then_some(guard))
    }
    #[cfg(not(windows))]
    {
        let path = home.join(format!("answer-autopilot-{role}-{}.lock", &hash[..12]));
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| e.to_string())?;
        match f.try_lock() {
            Ok(()) => Ok(Some(InstanceGuard(f))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
}
fn port(settings: &Settings) -> Result<u16, String> {
    settings
        .values
        .get("web_port")
        .and_then(|n| n.as_u64())
        .and_then(|n| u16::try_from(n).ok())
        .ok_or_else(|| "工作台端口无效".into())
}
fn service_alive(client: &reqwest::blocking::Client, port: u16) -> bool {
    client
        .get(format!("http://127.0.0.1:{port}/api/overview"))
        .send()
        .is_ok_and(|r| r.status().as_u16() == 200 && r.bytes().is_ok_and(|b| is_overview(&b)))
}
fn is_overview(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body).is_ok_and(|v| {
        v["service"]["pid"].as_u64().is_some_and(|pid| pid > 0)
            && v["service"]["worker_alive"].is_boolean()
    })
}
pub fn open(home: &Path, executable: &Path, background: bool) -> Result<i32, String> {
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let port = port(&Settings::load(home))?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(1))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    if !service_alive(&client, port) {
        #[cfg(windows)]
        let launched = service_launch::launch(executable, home, None).map_err(|e| e.to_string())?;
        #[cfg(not(windows))]
        let mut launched = supervisor::command(executable, home, "service", true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !service_alive(&client, port) {
            if let Some(status) = launched.try_wait().map_err(|e| e.to_string())?
                && !status.success()
            {
                return Err(format!("后台服务未能启动（PID {}，{status}）", launched.id()));
            }
            if std::time::Instant::now() >= deadline {
                return Err("等待后台服务启动超时".into());
            }
            thread::sleep(Duration::from_millis(500));
        }
    }
    if !background {
        host::open_window(home, port)?
    }
    Ok(0)
}
#[derive(Default)]
struct Shared {
    generation: AtomicU64,
    settings_writer: Mutex<()>,
    health: Arc<Mutex<health::Cache>>,
    balances: Arc<Mutex<crate::balance::Cache>>,
}
struct LocalSession {
    app: Workbench,
    generation: u64,
    port: u16,
    started: String,
}
impl LocalSession {
    fn respond(
        &mut self,
        mut req: Request,
        shared: &Shared,
        control: &Arc<Control>,
        exe: &Path,
        extension: &mut dyn Host,
        phone: bool,
    ) {
        let target = req.url().to_owned();
        let method = req.method().as_str().to_owned();
        let headers: Vec<_> = req
            .headers()
            .iter()
            .map(|h| (h.field.as_str().to_string(), h.value.to_string()))
            .collect();
        let request = LocalRequest {
            port: self.port,
            method: &method,
            target: &target,
            headers: headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect(),
        };
        let route = target.split('?').next().unwrap_or("");
        let config_write = method == "POST"
            && matches!(
                route,
                "/api/settings" | "/api/group/add" | "/api/group/remove"
            );
        let gate = config_write.then(|| shared.settings_writer.lock().unwrap());
        let result = (|| {
            let latest = shared.generation.load(Ordering::Acquire);
            if latest != self.generation {
                self.app.reload()?;
                self.generation = latest;
            }
            let (heartbeat_age, restarts) = control.worker();
            let health = if route == "/api/overview"
                || (method == "POST" && (matches!(route, "/api/pause" | "/api/performance-check") || route.starts_with("/api/group/")))
            {
                let mut snapshot = health::Cache::snapshot(&shared.health, &self.app.settings);
                snapshot["heartbeat_age"] = serde_json::json!(heartbeat_age.map(|age| age.as_secs()));
                snapshot
            } else {
                serde_json::Value::Null
            };
            let rt = Runtime {
                moment: Utc::now(),
                pid: std::process::id(),
                started_at: &self.started,
                worker_alive: heartbeat_age.is_some(),
                worker_restarts: restarts,
                health: &health,
            };
            let mut host = host::SystemHost {
                executable: exe,
                control,
                upstream: extension,
            };
            let response = if phone {
                crate::workbench_router::lan::dispatch(
                    &mut self.app,
                    &request,
                    req.as_reader(),
                    &rt,
                    &mut host,
                )?
            } else {
                dispatch(&mut self.app, &request, req.as_reader(), &rt, &mut host)?.into()
            };
            if config_write && response.reply.status == 200 {
                self.generation = shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
            }
            Ok::<_, ApiError>(response)
        })();
        drop(gate);
        let result = result.unwrap_or_else(|e| Reply::error(e).into());
        let reply = result.reply;
        let mut response = Response::from_data(reply.bytes)
            .with_status_code(StatusCode(reply.status))
            .with_chunked_threshold(usize::MAX);
        if reply.status != 302 {
            for (k, v) in request.response_headers(reply.mime) {
                if !phone || !k.starts_with("Access-Control-") {
                    response.add_header(Header::from_bytes(k, v).expect("static response header"));
                }
            }
        }
        for (k, v) in result.headers {
            response.add_header(
                Header::from_bytes(k, v.as_bytes()).expect("generated ASCII response header"),
            );
        }
        let _ = req.respond(response);
    }
}
pub fn run(
    home: &Path,
    executable: &Path,
    bundle: &Path,
    integrations: Arc<dyn Integrations>,
) -> Result<i32, String> {
    run_with_phone_bind(
        home,
        executable,
        bundle,
        integrations,
        std::net::Ipv4Addr::UNSPECIFIED,
    )
}
pub fn run_with_phone_bind(
    home: &Path,
    executable: &Path,
    bundle: &Path,
    integrations: Arc<dyn Integrations>,
    phone_bind: std::net::Ipv4Addr,
) -> Result<i32, String> {
    serve(home, executable, bundle, integrations, phone_bind, None)
}

/// The standby is another copy of this application with a private pipe.
/// It cannot take over before the original service releases its instance.
pub fn run_standby(
    home: &Path,
    executable: &Path,
    bundle: &Path,
    integrations: Arc<dyn Integrations>,
    phone_bind: std::net::Ipv4Addr,
) -> Result<i32, String> {
    let Some(recovery) = standby::wait(home).map_err(|e| e.to_string())? else {
        return Ok(0);
    };
    serve(home, executable, bundle, integrations, phone_bind, Some(recovery))
}

fn serve(
    home: &Path,
    executable: &Path,
    bundle: &Path,
    integrations: Arc<dyn Integrations>,
    phone_bind: std::net::Ipv4Addr,
    recovery: Option<standby::Recovery>,
) -> Result<i32, String> {
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    // A normal desktop launch cannot race an update. The ops launcher
    // already owns this lock for its replacement (or rollback) process.
    let startup = if recovery.is_none() && std::env::var_os("AA_OPS_LAUNCH").is_none() {
        Some(standby::recovery_lock(home).map_err(|e| e.to_string())?
            .ok_or("服务正在更新或恢复")?)
    } else {
        None
    };
    // Acquire locks in the same order as takeover. A competing manual
    // launch must not claim the service mutex and then lose the update lock.
    let Some(_guard) = single_instance("service", home)? else {
        return Ok(0);
    };
    let control = Arc::new(Control::default());
    let log = Arc::new(log::Log::new(home));
    let delay = if let Some(r) = &recovery {
        thread::sleep(Duration::from_secs(u64::from(r.delay)));
        (r.delay * 2).min(60)
    } else {
        2
    };
    let settings = Settings::load(home);
    let port = port(&settings)?;
    let ensure_standby = || {
        control.standby.lock().unwrap().ensure(executable, home, delay, &log);
    };
    // A cold start must first prove it can serve. During a takeover,
    // preserve retries even if the port or database is briefly unavailable.
    if recovery.is_some() {
        ensure_standby();
    }
    let mut listener = None;
    for i in 0..30 {
        match Server::http(("127.0.0.1", port)) {
            Ok(s) => {
                listener = Some(s);
                break;
            }
            Err(_) if i == 29 => return Ok(1),
            Err(_) => thread::sleep(Duration::from_secs(2)),
        }
    }
    let server = Arc::new(Mutex::new(Some(listener.ok_or("工作台监听失败")?)));
    let shared = Arc::new(Shared::default());
    let started = Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    // Each request worker owns its SQLite connections; a slow provider or desktop call leaves the UI available.
    let mut sessions = Vec::new();
    for _ in 0..6 {
        let mut app = Workbench::open(home, bundle).map_err(|e| e.message)?;
        app.use_shared_balances(Arc::clone(&shared.balances));
        sessions.push(LocalSession {
            app,
            port,
            started: started.clone(),
            generation: 0,
        });
    }
    let db = rusqlite::Connection::open(home.join("autopilot.db")).map_err(|e| e.to_string())?;
    db.busy_timeout(Duration::from_secs(30))
        .map_err(|e| e.to_string())?;
    let mut supervisor = supervisor::start(executable, home, &control, Arc::clone(&log))?;
    let mut threads = Vec::new();
    let served = (|| {
        threads.extend(integrations.start(&settings, Arc::clone(&control))?);
        threads.push(phone::start(
            home,
            bundle,
            executable,
            &started,
            phone_bind,
            &control,
            &shared,
            &integrations,
        )?);
        log.write(
            "INFO",
            "MainThread",
            &format!("service: UI on http://127.0.0.1:{port}/"),
        );
        if let Some(r) = &recovery {
            let message = format!("{}，备用进程已接管", r.reason);
            log.write("WARNING", "standby", &message);
            let _ = supervisor::event(&db, "WARNING", &message);
        }
        supervisor::event(&db, "INFO", "后台服务已启动").map_err(|e| e.to_string())?;
        ensure_standby();
        for mut session in sessions {
            let signal = Arc::clone(&control);
            let server = Arc::clone(&server);
            let log = Arc::clone(&log);
            let shared = Arc::clone(&shared);
            let mut host = integrations.host();
            let exe = executable.to_owned();
            let t = thread::Builder::new()
                .name("workbench-http".into())
                .spawn(move || {
                    while !signal.stopping() {
                        if let Some(request) = listener::receive(
                            &server,
                            &signal,
                            &log,
                            |s| s.recv_timeout(Duration::from_millis(200)),
                            || Server::http(("127.0.0.1", port)).ok(),
                        ) {
                            session.respond(
                                request,
                                &shared,
                                &signal,
                                &exe,
                                host.as_mut(),
                                false,
                            );
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            threads.push(t);
        }
        drop(startup);
        drop(recovery);
        while !control.wait_for_stop(Duration::from_secs(5)) {
            ensure_standby();
            if supervisor.is_finished() {
                control.supervisor_lost();
                log.write("ERROR", "supervisor", "supervisor exited, restarting");
                if let Ok(next) = supervisor::start(executable, home, &control, Arc::clone(&log)) {
                    let _ = std::mem::replace(&mut supervisor, next).join();
                    let _ = supervisor::event(&db, "ERROR", "工作进程看护线程已恢复");
                }
            }
        }
        Ok::<_, String>(())
    })();
    control.stop();
    let _ = supervisor.join();
    for t in threads {
        let _ = t.join();
    }
    supervisor::event(&db, "INFO", "后台服务已停止").map_err(|e| e.to_string())?;
    served.map(|_| 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_infra_031_launch_requires_a_workbench_response() {
        assert!(!is_overview(b"<html>OK</html>"));
        assert!(!is_overview(br#"{"service":{}}"#));
        assert!(!is_overview(br#"{"service":{"pid":0,"worker_alive":true}}"#));
        assert!(is_overview(br#"{"service":{"pid":123,"worker_alive":false}}"#));
    }
}
