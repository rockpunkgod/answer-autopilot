use chrono::{Local, SecondsFormat};
use rusqlite::{Connection, params};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

#[derive(Default)]
struct State {
    stop: bool,
    restart: bool,
    child_alive: bool,
    restarts: u32,
}

#[derive(Default)]
pub struct Control {
    pub(super) standby: Mutex<super::standby::Standby>,
    inner: Mutex<State>,
    wake: Condvar,
}
impl Control {
    /// Only the supervised worker calls this. The service owns the write end
    /// of stdin for this generation, so even abrupt service exit wakes us.
    pub fn watch_supervisor() -> Result<(), String> {
        let input = std::io::stdin();
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::{
                Foundation::INVALID_HANDLE_VALUE,
                Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
            };
            // A hidden process need not have a console. Check the redirected
            // handle explicitly instead of treating a missing stdin as a pipe.
            let raw = input.as_raw_handle();
            if raw.is_null()
                || raw == INVALID_HANDLE_VALUE
                // SAFETY: input keeps the borrowed standard handle alive.
                || unsafe { GetFileType(raw) } != FILE_TYPE_PIPE
            {
                return Err("工作进程缺少后台服务的监控管道".into());
            }
        }
        thread::Builder::new()
            .name("supervisor-pipe".into())
            .spawn(move || {
                // EOF or a permanent read error means our supervisor is gone.
                // Exit only this worker, releasing its own instance lock.
                let _ = std::io::copy(&mut input.lock(), &mut std::io::sink());
                std::process::exit(0);
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn stopping(&self) -> bool {
        self.inner.lock().unwrap().stop
    }
    pub fn stop(&self) {
        self.inner.lock().unwrap().stop = true;
        self.wake.notify_all();
    }
    pub fn request_restart(&self) {
        self.inner.lock().unwrap().restart = true;
        self.wake.notify_all();
    }
    pub fn wait_for_stop(&self, duration: Duration) -> bool {
        let state = self.inner.lock().unwrap();
        self.wake
            .wait_timeout_while(state, duration, |s| !s.stop)
            .unwrap()
            .0
            .stop
    }
    pub(super) fn supervisor_lost(&self) {
        let mut state = self.inner.lock().unwrap();
        if state.child_alive {
            state.restarts = state.restarts.saturating_add(1);
            state.child_alive = false;
        }
    }
    pub(crate) fn worker(&self) -> (bool, u32) {
        let s = self.inner.lock().unwrap();
        (s.child_alive, s.restarts)
    }
    fn wait_for_restart(&self, duration: Duration) -> bool {
        let s = self.inner.lock().unwrap();
        let (mut s, _) = self
            .wake
            .wait_timeout_while(s, duration, |s| !s.stop && !s.restart)
            .unwrap();
        std::mem::take(&mut s.restart)
    }
}

pub(crate) fn command(executable: &Path, home: &Path, verb: &str, own_group: bool) -> Command {
    let mut cmd = Command::new(executable);
    cmd.arg(verb)
        .env("ANSWER_AUTOPILOT_HOME", home)
        .env_remove("AA_OPS_LAUNCH")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        cmd.creation_flags(
            CREATE_NO_WINDOW
                | if own_group {
                    CREATE_NEW_PROCESS_GROUP
                } else {
                    0
                },
        );
    }
    cmd
}
pub(crate) fn event(db: &Connection, level: &str, text: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO events(at,level,text) VALUES(?,?,?)",
        params![
            Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            level,
            text.chars().take(2000).collect::<String>()
        ],
    )?;
    db.execute(
        "DELETE FROM events WHERE id<(SELECT MAX(id)-5000 FROM events)",
        [],
    )?;
    Ok(())
}
fn kill_owned(child: &mut Child) {
    if let Ok(None) = child.try_wait() {
        let _ = child.kill();
        let _ = child.wait();
    }
}
fn heartbeat_stamp(home: &Path) -> Option<SystemTime> {
    std::fs::metadata(home.join("heartbeat"))
        .and_then(|m| m.modified())
        .ok()
}

fn fresh_heartbeat(before: Option<SystemTime>, after: Option<SystemTime>) -> bool {
    after.is_some() && after != before
}

pub(crate) fn start(
    executable: &Path,
    home: &Path,
    control: &Arc<Control>,
    log: Arc<super::log::Log>,
) -> Result<JoinHandle<()>, String> {
    let executable = executable.to_owned();
    let home = home.to_owned();
    let control = Arc::clone(control);
    let db = Connection::open(home.join("autopilot.db")).map_err(|e| e.to_string())?;
    db.busy_timeout(Duration::from_secs(30))
        .map_err(|e| e.to_string())?;
    thread::Builder::new()
        .name("supervisor".into())
        .spawn(move || {
            let report = |text: &str| {
                if let Err(e) = event(&db, "ERROR", text) {
                    eprintln!("supervisor could not record worker exit: {e}");
                }
            };
            let mut backoff: u64 = 5;
            while !control.stopping() {
                let since = Instant::now();
                log.write("INFO", "supervisor", "service: starting worker");
                // Retain Child::stdin while polling with try_wait. Closing it
                // is the lifetime signal for this run, not a service CLI flag.
                let initial = heartbeat_stamp(&home);
                let mut child = match command(&executable, &home, "run", false)
                    .arg("--supervised")
                    .stdin(Stdio::piped())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(e) => {
                        log.write(
                            "ERROR",
                            "supervisor",
                            &format!("service: cannot start worker: {e}"),
                        );
                        report(&format!("工作进程启动失败，30 秒后再试：{e}"));
                        control.wait_for_stop(Duration::from_secs(30));
                        continue;
                    }
                };
                let mut ready = false;
                let trouble = loop {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            break Some(format!(
                                "工作进程意外退出（退出码 {}），已自动重启",
                                status
                                    .code()
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "None".into())
                            ));
                        }
                        Ok(None) => {}
                        Err(e) => {
                            kill_owned(&mut child);
                            break Some(format!("工作进程状态读取失败，已自动重启：{e}"));
                        }
                    }
                    // A process handle alone can belong to a worker still opening
                    // SQLite or about to lose the worker mutex. Require its first tick.
                    if !ready && fresh_heartbeat(initial, heartbeat_stamp(&home)) {
                        ready = true;
                        control.inner.lock().unwrap().child_alive = true;
                    }
                    let interval = if ready || since.elapsed() > Duration::from_secs(30) {
                        Duration::from_secs(5)
                    } else {
                        Duration::from_millis(200)
                    };
                    let requested = control.wait_for_restart(interval);
                    if control.stopping() {
                        kill_owned(&mut child);
                        control.inner.lock().unwrap().child_alive = false;
                        return;
                    }
                    if requested {
                        log.write("INFO", "supervisor", "service: worker restart requested");
                        kill_owned(&mut child);
                        backoff = 0;
                        break None;
                    }
                    let age = heartbeat_stamp(&home)
                        .map(|t| SystemTime::now().duration_since(t).unwrap_or_default())
                        .unwrap_or_else(|| since.elapsed());
                    if since.elapsed().as_secs_f64() > 120. && age.as_secs_f64() > 600. {
                        log.write(
                            "ERROR",
                            "supervisor",
                            &format!(
                                "service: worker heartbeat stale ({}s), restarting",
                                age.as_secs()
                            ),
                        );
                        kill_owned(&mut child);
                        break Some(format!(
                            "工作进程 {} 分钟没有心跳（卡住了），已强制重启",
                            (age.as_secs_f64() / 60.).round_ties_even() as u64
                        ));
                    }
                };
                {
                    let mut s = control.inner.lock().unwrap();
                    s.child_alive = false;
                    if s.stop {
                        return;
                    }
                    s.restarts = s.restarts.saturating_add(1);
                }
                if let Some(text) = trouble {
                    report(&text)
                }
                log.write(
                    "WARNING",
                    "supervisor",
                    &format!(
                        "service: worker exited with {}",
                        child
                            .try_wait()
                            .ok()
                            .flatten()
                            .and_then(|s| s.code())
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| "None".into())
                    ),
                );
                if backoff != 0 {
                    backoff = if since.elapsed().as_secs() > 600 {
                        5
                    } else {
                        (backoff * 2).min(300)
                    };
                }
                control.wait_for_stop(Duration::from_secs(backoff));
                if backoff == 0 {
                    backoff = 5
                }
            }
        })
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs, io::Write};

    #[test]
    fn fs_infra_032_lost_supervisor_clears_health_until_next_heartbeat() {
        let control = Control::default();
        control.inner.lock().unwrap().child_alive = true;
        control.supervisor_lost();
        control.supervisor_lost();
        assert_eq!(control.worker(), (false, 1));
        assert!(!control.stopping());
    }

    #[test]
    fn fs_infra_029_health_requires_worker_heartbeat_after_spawn() {
        let old = SystemTime::now();
        assert!(!fresh_heartbeat(None, None));
        assert!(!fresh_heartbeat(Some(old), None));
        assert!(!fresh_heartbeat(Some(old), Some(old)));
        assert!(fresh_heartbeat(None, Some(old)));
        assert!(fresh_heartbeat(
            Some(old),
            Some(old + Duration::from_secs(1))
        ));
    }

    #[test]
    fn fs_infra_027_supervised_worker_exits_on_pipe_close() {
        const TEST: &str =
            "service::supervisor::tests::fs_infra_027_supervised_worker_exits_on_pipe_close";
        const PROBE: &str = "AA_TEST_SUPERVISOR_PIPE";
        if env::var(PROBE).as_deref() == Ok("child") && env::args().any(|a| a == TEST) {
            // No service, model, database or real worker is started here.
            Control::watch_supervisor().unwrap();
            let home = env::var_os("ANSWER_AUTOPILOT_HOME").unwrap();
            fs::File::create_new(Path::new(&home).join("ready")).unwrap();
            thread::sleep(Duration::from_secs(30));
            panic!("child did not exit after its supervisor disappeared");
        }
        struct Probe(Child);
        impl Drop for Probe {
            fn drop(&mut self) {
                kill_owned(&mut self.0);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        // Use the production hidden-console flags and an isolated child test.
        let mut probe = Probe(
            command(&env::current_exe().unwrap(), dir.path(), "--exact", false)
                .arg(TEST)
                .env(PROBE, "child")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let child = &mut probe.0;
        let start = Instant::now();
        while !ready.is_file() {
            assert!(child.try_wait().unwrap().is_none(), "child failed to start");
            assert!(start.elapsed() < Duration::from_secs(10), "startup timeout");
            thread::sleep(Duration::from_millis(20));
        }
        child.stdin.as_mut().unwrap().write_all(b"x").unwrap();
        thread::sleep(Duration::from_millis(200));
        assert!(child.try_wait().unwrap().is_none(), "live supervisor lost");
        drop(child.stdin.take());
        let closed = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "unexpected child status: {status}");
                break;
            }
            assert!(closed.elapsed() < Duration::from_secs(5), "orphan worker");
            thread::sleep(Duration::from_millis(20));
        }
    }
}
