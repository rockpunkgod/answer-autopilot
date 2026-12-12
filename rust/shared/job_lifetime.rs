//! Windows lifetime policy shared by the desktop launcher and the updater.
use std::{io, mem::size_of, ptr};
use windows_sys::Win32::{
    Foundation::ERROR_ACCESS_DENIED,
    System::{
        JobObjects::{
            JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, QueryInformationJobObject,
        },
        Threading::CREATE_BREAKAWAY_FROM_JOB,
    },
};

// A short-lived launcher may explicitly allow a background application to
// outlive its job. Never change the job or assume permission on a failed query.
pub(super) fn launcher_limits() -> Option<u32> {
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
    flags: u32,
    mut create: impl FnMut(u32) -> io::Result<T>,
) -> io::Result<T> {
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
