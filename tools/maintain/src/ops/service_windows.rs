//! Operations-only control of the service started by an update or automatic rollback.
#[path = "../../../../rust/shared/service_launch.rs"]
mod service_launch;
use anyhow::{Context, Result, bail};
pub(super) use service_launch::ServiceProcess;
use std::{io, os::windows::io::AsRawHandle, path::Path};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{TerminateProcess, WaitForSingleObject},
};

pub(super) fn launch(exe: &Path, home: &Path, install: &Path) -> Result<ServiceProcess> {
    service_launch::launch(exe, home, Some(install)).context("无法启动更新后的工作台")
}

impl ServiceProcess {
    pub(super) fn kill(&self) -> Result<()> {
        // SAFETY: the update owns the process handle until the rollback completes.
        if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } == 0 {
            let err = io::Error::last_os_error();
            if self.try_wait()?.is_none() {
                return Err(err.into());
            }
        }
        Ok(())
    }
    pub(super) fn wait(&self) -> Result<()> {
        // SAFETY: this is the same owned handle returned by the update launch.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 15_000) } {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => bail!("等待新工作台进程退出超时"),
            _ => Err(io::Error::last_os_error().into()),
        }
    }
}
