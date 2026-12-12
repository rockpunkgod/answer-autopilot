//! One idle copy in the same login session. Only its parent's private pipe
//! can arm it. There is no persistent restart request or polling of SQLite.
use super::{log::Log, supervisor::command};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
    process::{Child, Stdio},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Standby {
    child: Option<Child>,
    disarmed: bool,
}

impl Standby {
    pub(super) fn ensure(&mut self, exe: &Path, home: &Path, delay: u8, log: &Log) {
        if self.disarmed {
            return;
        }
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return,
                Err(_) => {
                    log.write("ERROR", "standby", "cannot query standby status");
                    return;
                }
                Ok(Some(status)) => log.write(
                    "WARNING",
                    "standby",
                    &format!("standby exited ({status}), replacing"),
                ),
            }
        }
        self.child = None;
        let launch = || -> io::Result<Child> {
            let mut child = command(exe, home, "service", true)
                .arg("--standby")
                .stdin(Stdio::piped())
                .spawn()?;
            let pipe = child
                .stdin
                .as_mut()
                .ok_or_else(|| io::Error::other("no pipe"))?;
            pipe.write_all(&std::process::id().to_le_bytes())?;
            pipe.write_all(&[delay])?;
            Ok(child)
        };
        match launch() {
            Ok(child) => {
                log.write(
                    "INFO",
                    "standby",
                    &format!("service standby ready pid={}", child.id()),
                );
                self.child = Some(child);
            }
            Err(e) => log.write(
                "ERROR",
                "standby",
                &format!("standby launch failed ({:?})", e.kind()),
            ),
        }
    }

    // Acknowledge the explicit stop before the HTTP response, even if the
    // owner dies in the 500ms between acknowledging and stopping its worker.
    pub(super) fn disarm(&mut self) -> io::Result<()> {
        if let Some(pipe) = self.child.as_mut().and_then(|c| c.stdin.as_mut())
            && let Err(e) = pipe.write_all(b"S")
            && e.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(e);
        }
        self.disarmed = true;
        Ok(())
    }
}

#[cfg(windows)]
struct Owner(std::os::windows::io::OwnedHandle);
#[cfg(windows)]
impl Owner {
    fn open(pid: u32) -> Option<Self> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };
        // SAFETY: on success we take sole ownership, with query/wait rights only.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        (!raw.is_null())
            .then(|| Self(unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) }))
    }
    fn exit_code(&self) -> Option<u32> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0,
            System::Threading::{GetExitCodeProcess, WaitForSingleObject},
        };
        let mut code = 0;
        let raw = self.0.as_raw_handle();
        // A pipe may close a moment before the process object is signalled.
        // SAFETY: self owns raw for the duration of both calls.
        unsafe {
            (WaitForSingleObject(raw, 5000) == WAIT_OBJECT_0
                && GetExitCodeProcess(raw, &mut code) != 0)
                .then_some(code)
        }
    }
}

fn interrupted(input: &mut impl Read) -> io::Result<bool> {
    let mut b = [0];
    match input.read_exact(&mut b) {
        Ok(()) => Ok(false),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
            ) =>
        {
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

pub(super) struct Recovery {
    pub delay: u8,
    pub reason: String,
    // Block deployment during takeover, release once HTTP is serving.
    _lock: File,
}

pub(super) fn recovery_lock(home: &Path) -> io::Result<Option<File>> {
    // Shared contract with tools/maintain/src/ops/service.rs.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("service-update.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn wait(home: &Path) -> io::Result<Option<Recovery>> {
    let mut pipe = io::stdin().lock();
    let mut header = [0; 5];
    pipe.read_exact(&mut header)?;
    let pid = u32::from_le_bytes(header[..4].try_into().unwrap());
    let delay = header[4].clamp(2, 60);
    let since = Instant::now();
    #[cfg(windows)]
    let owner = Owner::open(pid);
    if !interrupted(&mut pipe)? {
        return Ok(None);
    }
    #[cfg(windows)]
    let code = owner.and_then(|o| o.exit_code());
    #[cfg(not(windows))]
    let code: Option<u32> = None;
    let code = code.map_or_else(|| "unknown".into(), |v| format!("0x{v:08X}"));
    let delay = if since.elapsed() >= Duration::from_secs(300) {
        2
    } else {
        delay
    };
    let reason = format!(
        "主服务异常退出 pid={pid} exit={code}，监测时长 {} 秒",
        since.elapsed().as_secs()
    );
    let log = Log::new(home);
    log.write("ERROR", "standby", &reason);
    let Some(lock) = recovery_lock(home)? else {
        log.write(
            "INFO",
            "standby",
            "maintenance or recovery in progress, leaving",
        );
        return Ok(None);
    };
    Ok(Some(Recovery {
        delay,
        reason,
        _lock: lock,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_infra_028_standby_distinguishes_explicit_stop_and_maintenance_from_owner_loss() {
        assert!(interrupted(&mut io::empty()).unwrap());
        assert!(!interrupted(&mut &b"S"[..]).unwrap());
        let tmp = tempfile::tempdir().unwrap();
        let lease = recovery_lock(tmp.path()).unwrap().unwrap();
        assert!(recovery_lock(tmp.path()).unwrap().is_none());
        drop(lease);
        assert!(recovery_lock(tmp.path()).unwrap().is_some());
    }
}
