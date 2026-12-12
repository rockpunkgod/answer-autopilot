use super::*;
#[cfg(windows)]
#[path = "service_windows.rs"]
mod windows;
#[cfg(windows)]
use windows::{ServiceProcess, launch};
#[cfg(not(windows))]
type ServiceProcess = std::process::Child;
#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
use anyhow::{bail, ensure};
use reqwest::blocking::Client;
use std::{
    net::{Ipv4Addr, SocketAddr, TcpStream},
    thread,
    time::{Duration, Instant},
};

#[derive(Args)]
pub(super) struct Update {
    #[arg(long)]
    pub package: PathBuf,
    #[arg(long)]
    pub home: PathBuf,
    #[arg(long)]
    pub install_dir: PathBuf,
    #[arg(long)]
    pub backup_root: PathBuf,
    #[arg(long, default_value_t = 8770)]
    pub port: u16,
    #[arg(long)]
    pub allow_during_duty: bool,
    #[arg(long)]
    pub confirm_deploy: bool,
}
struct Api {
    client: Client,
    port: u16,
}
impl Api {
    fn new(port: u16) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            port,
        })
    }
    fn call(&self, path: &str, body: Option<Value>, timeout: u64) -> Result<Value> {
        let url = format!(
            "http://127.0.0.1:{}/{}",
            self.port,
            path.trim_start_matches('/')
        );
        let request = match body {
            Some(v) => self.client.post(url).json(&v),
            None => self.client.get(url),
        };
        let res = request
            .timeout(Duration::from_secs(timeout))
            .send()?
            .error_for_status()?;
        if res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("json"))
        {
            Ok(res.json()?)
        } else {
            let _ = res.bytes()?;
            Ok(Value::Null)
        }
    }
    fn overview(&self, timeout: u64) -> Result<Value> {
        let v = self.call("api/overview", None, timeout)?;
        ensure!(v.is_object(), "服务 overview 非 JSON 对象");
        Ok(v)
    }
    fn pause(&self, paused: bool) -> Result<()> {
        self.call("api/pause", Some(json!({"paused":paused})), 5)?;
        Ok(())
    }
    fn stop(&self, timeout: u64) -> Result<()> {
        self.call("api/service/stop", Some(json!({})), timeout)?;
        Ok(())
    }
    fn healthy(&self, child: &mut ServiceProcess, seconds: u64) -> Result<Value> {
        let end = Instant::now() + Duration::from_secs(seconds);
        loop {
            ensure!(child.try_wait()?.is_none(), "启动的工作台进程已退出");
            if let Ok(v) = self.overview(2) {
                ensure!(
                    v["service"]["pid"].as_u64() == Some(u64::from(child.id())),
                    "端口响应 PID 与刚启动的工作台程序不一致"
                );
                if worker_ok(&v) && child.try_wait()?.is_none() {
                    return Ok(v);
                }
            }
            ensure!(Instant::now() < end, "新工作台等待 worker 健康超时");
            thread::sleep(Duration::from_millis(500));
        }
    }
}
fn worker_ok(v: &Value) -> bool {
    let s = &v["service"];
    truth(&s["worker_alive"])
        && s["worker_restarts"]
            .as_i64()
            .or_else(|| s["worker_restarts"].as_str()?.parse().ok())
            .unwrap_or(0)
            == 0
}
pub(super) fn port_open(port: u16) -> bool {
    TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        Duration::from_millis(500),
    )
    .is_ok()
}
fn until(seconds: u64, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if ready() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(250));
    }
}
pub(super) fn unlocked(exe: &Path, seconds: u64) -> bool {
    !cfg!(windows)
        || !exe.is_file()
        || until(seconds, || {
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(exe)
                .is_ok()
        })
}
#[cfg(not(windows))]
fn launch(exe: &Path, home: &Path, install: &Path) -> Result<ServiceProcess> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(exe.canonicalize()?);
    cmd.arg("service")
        .current_dir(install)
        .env("ANSWER_AUTOPILOT_HOME", home.canonicalize()?)
        .env("AA_OPS_LAUNCH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, _) in std::env::vars_os() {
        if ["http_proxy", "https_proxy", "all_proxy", "no_proxy"]
            .contains(&key.to_string_lossy().to_ascii_lowercase().as_str())
        {
            cmd.env_remove(key);
        }
    }
    Ok(cmd.spawn()?)
}
pub(super) fn health(home: &Path, port: u16) -> Result<(i32, Value)> {
    let db = inspect_database(&home.join("autopilot.db"))?;
    let (v, err) = match Api::new(port)?.overview(5) {
        Ok(v) => (v, None),
        Err(e) => (Value::Null, Some(e.to_string())),
    };
    let ok = db["integrity"] == "ok"
        && array(&db["ledger_errors"]).is_empty()
        && truth(&v["service"]["worker_alive"]);
    Ok((
        if ok { 0 } else { 1 },
        json!({"healthy":ok,"http_error":err,"worker_alive":if v.is_object(){v["service"]["worker_alive"].clone()}else{json!(false)},"heartbeat_age":v["service"]["heartbeat_age"],"database":db}),
    ))
}
// Keep the file in place. The open handle fences service recovery for the
// whole operation, including any automatic rollback after an update failure.
pub(super) fn deployment_guard(home: &Path, confirmed: bool) -> Result<Option<fs::File>> {
    if !confirmed {
        return Ok(None);
    }
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("service-update.lock"))
        .context("无法打开服务更新锁 service-update.lock")?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(fs::TryLockError::WouldBlock) => bail!("服务更新或回滚正在进行，请稍后重试"),
        Err(e) => Err(e).context("无法获取服务更新锁 service-update.lock"),
    }
}
pub(super) fn update(a: &Update) -> Result<(i32, Value)> {
    update_with_pause_timeout(a, Duration::from_secs(30))
}
fn check_handoff(home: &Path, pre: &Value, receipt_checkpoint: Option<&Value>) -> Result<()> {
    let db = inspect_database(&home.join("autopilot.db"))?;
    ensure!(
        db["integrity"] == "ok" && array(&db["ledger_errors"]).is_empty(),
        "数据库或送达账本未通过健康检查"
    );
    ensure!(
        receipt_checkpoint.is_none_or(|expected| &db["delivery_receipts_sha256"] == expected),
        "送达账本或回执与停机前记录不符"
    );
    ensure!(
        db["groups_hash"] == pre["database"]["groups_hash"],
        "群配置与更新前不符"
    );
    ensure!(
        json!(config_hash(home)?) == pre["config_sha256"],
        "配置文件与更新前不符"
    );
    Ok(())
}
pub(super) fn update_with_pause_timeout(
    a: &Update,
    pause_window: Duration,
) -> Result<(i32, Value)> {
    let mf = package::verify(&a.package)?;
    ensure!(
        !truth(&mf["dev_only"]) && !truth(&mf["git_dirty"]),
        "dev-only 或 dirty 工作区构建包禁止用于生产更新"
    );
    let pre = database::preflight(&a.home, Some(&a.install_dir), a.allow_during_duty)?;
    if pre["ready"] != true {
        return Ok((2, pre));
    }
    if !a.confirm_deploy {
        return Ok((
            0,
            json!({"dry_run":true,"message":"未传 --confirm-deploy，仅完成校验与预检，未改动生产实例","preflight":pre}),
        ));
    }
    // Invalid packages and blocked preflights must not suppress a takeover.
    let _deployment = deployment_guard(&a.home, true)?;
    let rollback = sibling(&a.install_dir, "rollback")?;
    let failed = sibling(&a.install_dir, "failed")?;
    ensure!(
        !rollback.exists() && !failed.exists(),
        "本次更新时间戳与已有回滚目录冲突"
    );
    let exe = a
        .install_dir
        .join(mf["binary"].as_str().context("binary missing")?);
    let api = Api::new(a.port)?;
    let mut new_process = None;
    let mut old_pid = None;
    let mut receipt_checkpoint = None;
    let (mut we_paused, mut stopped, mut moved) = (false, false, false);
    let result = (|| -> Result<Value> {
        if port_open(a.port) {
            let initial = api.overview(5)?;
            old_pid = initial["service"]["pid"].as_u64();
            if !truth(&initial["paused"]) {
                we_paused = true;
                api.pause(true)?;
                let end = Instant::now() + pause_window;
                loop {
                    let paused = api.overview(3)?["paused"] == true;
                    if paused
                        && database::preflight(&a.home, Some(&a.install_dir), true)?["ready"]
                            == true
                    {
                        break;
                    }
                    if Instant::now() >= end {
                        bail!("暂停等待超时或仍存在在途工单，放弃本次更新");
                    }
                    thread::sleep(Duration::from_millis(500));
                }
            }
            stopped = true;
            api.stop(5)?;
            ensure!(
                until(20, || !port_open(a.port)),
                "旧服务停止超时，端口 {} 仍被占用",
                a.port
            );
            ensure!(unlocked(&exe, 20), "旧进程文件仍被锁定: {}", exe.display());
        }
        let quiet = database::preflight(&a.home, Some(&a.install_dir), true)?;
        ensure!(
            quiet["ready"] == true,
            "停机后静默复核未通过: {}",
            quiet["blockers"]
        );
        let backup = package::backup(&a.home, &a.install_dir, &a.backup_root)?;
        let snapshot = inspect_database(Path::new(
            backup["db_backup"].as_str().context("缺少停机数据库备份")?,
        ))?;
        ensure!(
            snapshot["groups_hash"] == pre["database"]["groups_hash"]
                && backup["config_sha256"] == pre["config_sha256"],
            "停机备份的群或配置与更新前不符"
        );
        receipt_checkpoint = Some(snapshot["delivery_receipts_sha256"].clone());
        fs::rename(&a.install_dir, &rollback)?;
        moved = true;
        package::copy_tree(&a.package, &a.install_dir)?;
        package::verify(&a.install_dir)?;
        let identity = package::version(&exe, &mf)?;
        new_process = Some(launch(&exe, &a.home, &a.install_dir)?);
        let overview = api.healthy(new_process.as_mut().unwrap(), 25)?;
        if stopped && overview["paused"] != true {
            api.pause(true)?;
            bail!("新工作台未保持更新前的暂停状态");
        }
        check_handoff(&a.home, &pre, receipt_checkpoint.as_ref())?;
        if we_paused {
            api.pause(false)?;
            ensure!(
                api.overview(3)?["paused"] != true,
                "更新后恢复取消暂停失败，触发自动回滚"
            );
        }
        Ok(
            json!({"updated":true,"version":mf["version"],"display_version":identity["display_version"],"restored_unpaused":we_paused,"backup":backup,"rollback_dir":rollback}),
        )
    })();
    let err = match result {
        Ok(v) => return Ok((0, v)),
        Err(e) => e,
    };
    let (mut healthy, mut resumed) = (false, false);
    let mut health_error = None;
    let restoration = (|| -> Result<()> {
        if stopped || moved {
            let expected = if moved {
                new_process.as_ref().map(|p| u64::from(p.id()))
            } else {
                old_pid
            };
            let ours = expected.is_some()
                && api
                    .overview(2)
                    .is_ok_and(|v| v["service"]["pid"].as_u64() == expected);
            if ours {
                let _ = api.stop(3);
                ensure!(until(15, || !port_open(a.port)), "回滚前服务未停止");
            } else if let Some(child) = &mut new_process
                && child.try_wait()?.is_none()
            {
                // A different process owns the port. Stop only the child we launched.
                child.kill()?;
                child.wait()?;
            }
            ensure!(unlocked(&exe, 15), "回滚前二进制文件仍被锁定");
        }
        if moved && a.install_dir.exists() {
            fs::rename(&a.install_dir, &failed)?;
        }
        if moved && rollback.exists() && !a.install_dir.exists() {
            fs::rename(&rollback, &a.install_dir)?;
        }
        if stopped && exe.is_file() && !port_open(a.port) {
            let mut old = launch(&exe, &a.home, &a.install_dir)?;
            let validation = api.healthy(&mut old, 20).and_then(|view| {
                if view["paused"] != true {
                    api.pause(true)?;
                    ensure!(api.overview(3)?["paused"] == true, "回滚程序未进入暂停状态");
                }
                check_handoff(&a.home, &pre, receipt_checkpoint.as_ref())
            });
            match validation {
                Ok(()) => {
                    healthy = true;
                    if we_paused {
                        resumed = api.pause(false).is_ok()
                            && api.overview(3).is_ok_and(|v| v["paused"] == false);
                    }
                }
                Err(e) => health_error = Some(e.to_string()),
            }
        } else if we_paused && !stopped && port_open(a.port) {
            if old_pid.is_some()
                && api
                    .overview(3)
                    .is_ok_and(|v| v["service"]["pid"].as_u64() == old_pid)
            {
                resumed = api.pause(false).is_ok();
                healthy = resumed;
            } else {
                health_error = Some("暂停后原工作台 PID 无法确认".to_owned());
            }
        }
        Ok(())
    })();
    let rolled_back = restoration.is_ok();
    let detail = match restoration {
        Ok(()) => err.to_string(),
        Err(r) => format!("{err}; 自动回滚失败: {r}"),
    };
    Ok((
        1,
        json!({"updated":false,"rolled_back":rolled_back,"rollback_healthy":healthy,"rollback_health_error":health_error,"restored_unpaused":resumed,"paused_for_safety":(we_paused||health_error.is_some())&&!resumed,"error":detail}),
    ))
}
