use super::{Control, health};
use crate::{
    balance::{self, HttpBalance},
    config::{Settings, truthy},
    history_api::ApiError,
    workbench_router::{Host, HostOperation},
};
use rusqlite::Connection;
use serde_json::{Value, json};
#[cfg(windows)]
use std::os::windows::{ffi::OsStrExt, process::CommandExt};
use std::{
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

fn fail(e: impl ToString) -> ApiError {
    ApiError {
        status: 500,
        message: e.to_string(),
    }
}
#[cfg(windows)]
pub(super) fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

pub(super) fn open_item(item: &OsStr) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::GetLastError,
            UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
        };
        let item = wide(item);
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                std::ptr::null(),
                item.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result as isize <= 32 {
            return Err(format!(
                "Windows 无法打开文件或窗口：{}",
                std::io::Error::from_raw_os_error(unsafe { GetLastError() } as i32)
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = item;
        Err("应在 Windows 上打开工作台".into())
    }
}

#[cfg(windows)]
fn registry_edge(root: windows_sys::Win32::System::Registry::HKEY) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(OsStr::new(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\msedge.exe",
    ));
    let mut size = 0;
    let read = |buffer, size: &mut u32| unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            std::ptr::null(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer,
            size,
        )
    };
    if read(std::ptr::null_mut(), &mut size) != 0 || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    if read(buf.as_mut_ptr().cast(), &mut size) != 0 {
        return None;
    }
    let length = buf.iter().position(|v| *v == 0).unwrap_or(buf.len());
    Some(std::ffi::OsString::from_wide(&buf[..length]).into())
}
pub(super) fn open_window(home: &Path, port: u16) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}/");
    let mut candidates = Vec::new();
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        candidates.extend(
            [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
                .into_iter()
                .filter_map(registry_edge),
        );
    }
    candidates.extend(
        ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|p| PathBuf::from(p).join("Microsoft/Edge/Application/msedge.exe")),
    );
    if let Some(edge) = candidates.into_iter().find(|p| p.is_file()) {
        let mut cmd = Command::new(edge);
        cmd.arg(format!("--app={url}"))
            .arg(format!(
                "--user-data-dir={}",
                home.join("window-profile").display()
            ))
            .args([
                "--window-size=1360,900",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-features=Translate",
            ]);
        #[cfg(windows)]
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        cmd.spawn().map_err(|e| e.to_string())?;
        Ok(())
    } else {
        open_item(OsStr::new(&url))
    }
}

fn shortcut(exe: &Path, startup: bool, remove: bool) -> Result<String, ApiError> {
    let shell_folder = if startup { "Startup" } else { "Desktop" };
    write_shortcut(exe, startup, remove, OsStr::new(shell_folder), true)
}
fn write_shortcut(
    exe: &Path,
    startup: bool,
    remove: bool,
    folder: &OsStr,
    known_folder: bool,
) -> Result<String, ApiError> {
    let directory = if known_folder {
        "([Environment]::GetFolderPath($env:AP_FOLDER))"
    } else {
        "$env:AP_FOLDER"
    };
    let action = if remove {
        r#"if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -ErrorAction Stop }"#
    } else {
        r#"$s = (New-Object -ComObject WScript.Shell).CreateShortcut($p); $s.TargetPath = $env:AP_TARGET; $s.Arguments = $env:AP_ARGS; $s.WorkingDirectory = $env:AP_DIR; $s.Save()"#
    };
    let script = format!(
        r#"$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); $p=Join-Path {directory} 'Answer Autopilot.lnk'; {action}; Write-Output $p"#
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .env("AP_TARGET", exe)
        .env("AP_FOLDER", folder)
        .env("AP_ARGS", if startup { "--background" } else { "" })
        .env("AP_DIR", exe.parent().unwrap_or_else(|| Path::new(".")))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command_output(&mut cmd, "Windows 创建快捷方式超时")
}
pub(super) fn command_output(cmd: &mut Command, timeout: &str) -> Result<String, ApiError> {
    timed_output(cmd, Duration::from_secs(30), timeout)
}
pub(super) fn timed_output(
    cmd: &mut Command,
    limit: Duration,
    timeout: &str,
) -> Result<String, ApiError> {
    let mut child = cmd.spawn().map_err(fail)?;
    fn capture(mut input: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = input.read_to_end(&mut bytes);
            bytes
        })
    }
    let out = capture(child.stdout.take().unwrap());
    let err = capture(child.stderr.take().unwrap());
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(fail)? {
            let bytes = if status.success() {
                out.join().unwrap_or_default()
            } else {
                err.join().unwrap_or_default()
            };
            let answer = String::from_utf8_lossy(&bytes).trim().to_owned();
            return if status.success() {
                Ok(answer)
            } else {
                Err(fail(if answer.is_empty() {
                    "shortcut failed".into()
                } else {
                    answer
                }))
            };
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail(timeout));
        }
        thread::sleep(Duration::from_millis(25));
    }
}
pub(crate) struct SystemHost<'a> {
    pub executable: &'a Path,
    pub control: &'a Arc<Control>,
    pub upstream: &'a mut dyn Host,
}
impl Host for SystemHost<'_> {
    fn remote_now(&self, _: f64) -> f64 {
        chrono::Utc::now().timestamp_micros() as f64 / 1e6
    }

    #[cfg(windows)]
    fn wecom_window_present(&self) -> Option<bool> {
        // Read-only. Never activate, restore, capture or send to a window.
        Some(crate::cursor::wecom::find_main_window().is_ok())
    }

    fn execute(
        &mut self,
        op: HostOperation,
        s: &Settings,
        db: &Connection,
        body: &Value,
    ) -> Result<Value, ApiError> {
        match op {
            HostOperation::TestLocalModel => Ok(health::ollama(s)),
            HostOperation::TestSearch => Ok(health::search(&s.home)),
            HostOperation::Autostart => {
                shortcut(self.executable, true, !truthy(&body["enabled"]))?;
                Ok(json!({"ok":true}))
            }
            HostOperation::DesktopShortcut => {
                Ok(json!({"path":shortcut(self.executable,false,false)?}))
            }
            HostOperation::OpenPath => {
                let path = if body["what"] == "data" {
                    s.home.clone()
                } else {
                    s.home.join("autopilot.log")
                };
                open_item(path.as_os_str()).map_err(fail)?;
                Ok(json!({"ok":true}))
            }
            HostOperation::RestartWorker => {
                self.control.request_restart();
                Ok(json!({"ok":true}))
            }
            HostOperation::StopService => {
                self.control
                    .standby
                    .lock()
                    .unwrap()
                    .disarm()
                    .map_err(fail)?;
                super::log::Log::new(&s.home).write(
                    "INFO",
                    "standby",
                    "explicit service stop requested",
                );
                let c = Arc::clone(self.control);
                if thread::Builder::new()
                    .spawn(move || {
                        thread::sleep(Duration::from_millis(500));
                        c.stop();
                    })
                    .is_err()
                {
                    self.control.stop();
                }
                Ok(json!({"ok":true}))
            }
            _ => self.upstream.execute(op, s, db, body),
        }
    }
    fn frame(&mut self, s: &Settings, width: Option<&str>) -> Result<Vec<u8>, ApiError> {
        self.upstream.frame(s, width)
    }
    fn fetch_balance(&mut self, key: &str) -> Result<HttpBalance, String> {
        balance::fetch_deepseek(key)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn shortcut_round_trips_target_arguments_and_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let actual = std::env::current_exe().unwrap();
        let exe = tmp.path().join("Answer Autopilot.exe");
        std::fs::copy(&actual, &exe).unwrap();
        let link = tmp.path().join("Answer Autopilot.lnk");
        for startup in [false, true] {
            assert_eq!(
                PathBuf::from(
                    write_shortcut(&exe, startup, false, tmp.path().as_os_str(), false).unwrap()
                ),
                link
            );
            let query = r#"[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); $s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:AP_TEST_LINK); @{target=$s.TargetPath;args=$s.Arguments;dir=$s.WorkingDirectory} | ConvertTo-Json -Compress"#;
            let result = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", query])
                .env("AP_TEST_LINK", &link)
                .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
                .output()
                .unwrap();
            assert!(result.status.success());
            let metadata: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(
                std::fs::canonicalize(Path::new(metadata["target"].as_str().unwrap())).unwrap(),
                std::fs::canonicalize(&exe).unwrap()
            );
            assert_eq!(
                std::fs::canonicalize(Path::new(metadata["dir"].as_str().unwrap())).unwrap(),
                std::fs::canonicalize(tmp.path()).unwrap()
            );
            assert_eq!(metadata["args"], if startup { "--background" } else { "" });
        }
        write_shortcut(&exe, true, true, tmp.path().as_os_str(), false).unwrap();
        assert!(!link.exists());
    }
}
