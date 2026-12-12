//! Start the desktop service in the current Windows login session. Shared by
//! open and the installer, never used for supervised children or direct service.
use std::{
    ffi::{OsStr, OsString},
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::Path,
    process::ExitStatus,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        JobObjects::{
            JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, QueryInformationJobObject,
        },
        Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
            CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION,
            STARTF_USESHOWWINDOW, STARTUPINFOW, WaitForSingleObject,
        },
    },
};

pub(crate) struct ServiceProcess {
    pub(super) handle: OwnedHandle,
    pid: u32,
}

impl ServiceProcess {
    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        // SAFETY: the handle is open for the lifetime of self.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut status = 0;
                if unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut status) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(ExitStatus::from_raw(status)))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

pub(super) fn environment(home: &Path, updating: bool) -> Vec<u16> {
    let mut vars: Vec<_> = std::env::vars_os()
        .filter(|(k, _)| {
            let k = k.to_string_lossy();
            !k.eq_ignore_ascii_case("answer_autopilot_home")
                && !k.eq_ignore_ascii_case("aa_ops_launch")
                && !(updating
                    && ["http_proxy", "https_proxy", "all_proxy", "no_proxy"]
                        .iter()
                        .any(|v| k.eq_ignore_ascii_case(v)))
        })
        .collect();
    vars.push(("ANSWER_AUTOPILOT_HOME".into(), home.as_os_str().into()));
    if updating {
        vars.push(("AA_OPS_LAUNCH".into(), "1".into()));
    }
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

// A short-lived launcher may explicitly allow a background application to
// outlive its job. Never change the job or assume permission on a failed query.
fn launcher_limits() -> Option<u32> {
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: null selects only our own job. The output buffer has the required
    // type and size and is only read on success.
    let ok = unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            ptr::from_mut(&mut info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ptr::null_mut(),
        )
    };
    (ok != 0).then_some(info.BasicLimitInformation.LimitFlags)
}

pub(super) fn start<T>(
    limits: Option<u32>,
    mut create: impl FnMut(u32) -> io::Result<T>,
) -> io::Result<T> {
    let flags = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
    let required = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
    if limits
        .is_some_and(|l| l & required == required && l & JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK == 0)
    {
        match create(flags | CREATE_BREAKAWAY_FROM_JOB) {
            // A parent job can impose a tighter policy. Only a failed creation
            // can reach this fallback. Keep the regular managed lifetime.
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {}
            result => return result,
        }
    }
    create(flags)
}

/// Only an installer holding the update lock supplies an install directory.
pub(crate) fn launch(
    exe: &Path,
    home: &Path,
    install: Option<&Path>,
) -> io::Result<ServiceProcess> {
    let exe = exe.canonicalize()?;
    let app = wide(exe.as_os_str());
    let dir = install
        .map(Path::canonicalize)
        .transpose()?
        .map(|p| wide(p.as_os_str()));
    let mut command = OsString::from("\"");
    command.push(&exe);
    command.push("\" service");
    let env = environment(&home.canonicalize()?, install.is_some());
    let info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: 0,
        ..Default::default()
    };
    start(launcher_limits(), |flags| {
        // CreateProcessW may modify its command line even on failure.
        let mut line = wide(&command);
        let mut child = PROCESS_INFORMATION::default();
        // SAFETY: buffers remain live, paths and command are NUL-terminated,
        // environment is double-terminated. Do not inherit any launcher pipes.
        if unsafe {
            CreateProcessW(
                app.as_ptr(),
                line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                flags,
                env.as_ptr().cast(),
                dir.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
                &info,
                &mut child,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful CreateProcessW returns two independently owned handles.
        let handle = unsafe { OwnedHandle::from_raw_handle(child.hProcess) };
        drop(unsafe { OwnedHandle::from_raw_handle(child.hThread) });
        Ok(ServiceProcess {
            handle,
            pid: child.dwProcessId,
        })
    })
}
