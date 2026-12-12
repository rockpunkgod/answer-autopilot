use super::{Control, log::Log};
use std::{io, sync::Mutex, time::Duration};

/// tiny_http ends its accept thread after posting one error. Keep one owner of
/// the socket, so a failed listener can be dropped before rebinding its port.
/// The lock only covers dequeue and rebind. Request handling remains parallel.
pub(super) fn receive<S, R>(
    server: &Mutex<Option<S>>,
    control: &Control,
    log: &Log,
    recv: impl FnOnce(&S) -> io::Result<Option<R>>,
    mut bind: impl FnMut() -> Option<S>,
) -> Option<R> {
    let mut slot = server.lock().unwrap_or_else(|err| err.into_inner());
    if control.stopping() {
        return None;
    }
    if let Some(current) = slot.as_ref() {
        let error = match recv(current) {
            Ok(request) => return request,
            Err(error) => error,
        };
        *slot = None;
        log.write(
            "ERROR",
            "workbench-http",
            &format!(
                "local listener failed (kind={:?}, os={:?}), rebinding",
                error.kind(),
                error.raw_os_error()
            ),
        );
    }
    let mut delay = Duration::from_millis(250);
    while !control.wait_for_stop(delay) {
        if let Some(next) = bind() {
            if control.stopping() {
                break;
            }
            *slot = Some(next);
            log.write("INFO", "workbench-http", "local listener restored");
            break;
        }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn fs_infra_025_local_listener_rebind_keeps_worker_running() {
        let tmp = tempfile::tempdir().unwrap();
        let log = Log::new(tmp.path());
        let control = Control::default();
        let old = Arc::new(1);
        let old_ref = Arc::downgrade(&old);
        let server = Mutex::new(Some(old));
        let failure = |_: &Arc<i32>| Err::<Option<i32>, _>(io::Error::other("private detail"));
        let mut attempts = 0;
        let request = receive(&server, &control, &log, failure, || {
            assert!(old_ref.upgrade().is_none());
            assert!(!control.stopping());
            attempts += 1;
            (attempts == 2).then(|| Arc::new(2))
        });
        assert_eq!(request, None);
        assert_eq!(attempts, 2);
        assert!(!control.stopping());
        assert_eq!(
            receive(
                &server,
                &control,
                &log,
                |s| Ok(Some(**s)),
                || unreachable!()
            ),
            Some(2)
        );
        let lines = std::fs::read_to_string(tmp.path().join("autopilot.log")).unwrap();
        assert!(lines.contains("local listener failed"));
        assert!(lines.contains("local listener restored"));
        assert!(!lines.contains("private detail"));

        // A stop racing the rebind must not reopen the workbench.
        let mut retries = 0;
        let result = receive(&server, &control, &log, failure, || {
            retries += 1;
            control.stop();
            Some(Arc::new(3))
        });
        assert_eq!(result, None);
        assert_eq!(retries, 1);
        assert!(server.lock().unwrap().is_none());
    }
}
