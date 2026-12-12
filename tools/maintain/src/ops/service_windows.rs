//! Detached Windows service launch. A PowerShell pipeline may leave additional
//! inheritable write handles besides the three standard handles.
use anyhow::{Context, Result, bail};
use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
        GetExitCodeProcess, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
        TerminateProcess, WaitForSingleObject,
    },
};

pub(super) struct ServiceProcess {
    handle: OwnedHandle,
    pid: u32,
}

impl ServiceProcess {
    pub(super) fn id(&self) -> u32 {
        self.pid
    }
    pub(super) fn try_wait(&self) -> Result<Option<u32>> {
        // SAFETY: the handle is open for the lifetime of self.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut status = 0;
                if unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut status) } == 0 {
                    return Err(io::Error::last_os_error().into());
                }
                Ok(Some(status))
            }
            _ => Err(io::Error::last_os_error().into()),
        }
    }
    pub(super) fn kill(&self) -> Result<()> {
        if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } == 0
            && self.try_wait()?.is_none()
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    }
    pub(super) fn wait(&self) -> Result<()> {
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 15_000) } {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => bail!("等待新工作台进程退出超时"),
            _ => Err(io::Error::last_os_error().into()),
        }
    }
}
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}
fn environment(home: &Path) -> Vec<u16> {
    let mut vars: Vec<_> = std::env::vars_os()
        .filter(|(k, _)| {
            let k = k.to_string_lossy();
            ![
                "answer_autopilot_home",
                "aa_ops_launch",
                "http_proxy",
                "https_proxy",
                "all_proxy",
                "no_proxy",
            ]
            .iter()
            .any(|v| k.eq_ignore_ascii_case(v))
        })
        .collect();
    vars.push(("ANSWER_AUTOPILOT_HOME".into(), home.as_os_str().into()));
    vars.push(("AA_OPS_LAUNCH".into(), "1".into()));
    vars.sort_by_cached_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut block = vec![];
    for (k, v) in vars {
        block.extend(k.encode_wide());
        block.push(b'=' as u16);
        block.extend(wide(&v));
    }
    block.push(0);
    block
}
pub(super) fn launch(exe: &Path, home: &Path, install: &Path) -> Result<ServiceProcess> {
    let exe = exe.canonicalize()?;
    let app = wide(exe.as_os_str());
    let dir = wide(install.canonicalize()?.as_os_str());
    let mut command = OsString::from("\"");
    command.push(&exe);
    command.push("\" service");
    let mut command = wide(&command);
    let env = environment(&home.canonicalize()?);
    let info = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: 0,
        ..Default::default()
    };
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: all strings are terminated and live through this call; the UTF-16 environment
    // is double-terminated. FALSE explicitly excludes every inherited pipeline/GUI handle.
    if unsafe {
        CreateProcessW(
            app.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            dir.as_ptr(),
            &info,
            &mut child,
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("无法启动更新后的工作台");
    }
    // CreateProcessW transfers both handles to the caller on success.
    let handle = unsafe { OwnedHandle::from_raw_handle(child.hProcess) };
    drop(unsafe { OwnedHandle::from_raw_handle(child.hThread) });
    Ok(ServiceProcess {
        handle,
        pid: child.dwProcessId,
    })
}
