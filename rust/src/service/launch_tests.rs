use super::service_launch::{environment, start};
use std::{io, path::Path};
use windows_sys::Win32::System::{
    JobObjects::{
        JOB_OBJECT_LIMIT_BREAKAWAY_OK as ALLOW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE as CLOSE,
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK as AUTO,
    },
    Threading::{
        CREATE_BREAKAWAY_FROM_JOB as INDEPENDENT, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
        CREATE_UNICODE_ENVIRONMENT,
    },
};

#[test]
fn fs_infra_034_desktop_launch_obeys_the_host_job_policy_and_retries_only_a_denial() {
    let normal = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
    for limits in [
        None,
        Some(0),
        Some(ALLOW),
        Some(CLOSE),
        Some(CLOSE | AUTO),
        Some(CLOSE | ALLOW | AUTO),
    ] {
        let mut calls = vec![];
        let id = start(limits, |flags| {
            calls.push(flags);
            Ok(42)
        })
        .unwrap();
        assert_eq!(id, 42);
        assert_eq!(calls, [normal]);
    }
    for failure in [None, Some(5), Some(2), Some(193)] {
        let mut calls = vec![];
        let result = start(Some(CLOSE | ALLOW), |flags| {
            calls.push(flags);
            if calls.len() == 1
                && let Some(code) = failure
            {
                return Err(io::Error::from_raw_os_error(code));
            }
            Ok(34)
        });
        assert_eq!(calls[0], normal | INDEPENDENT);
        match failure {
            Some(5) => {
                assert_eq!(calls, [normal | INDEPENDENT, normal]);
                assert_eq!(result.unwrap(), 34);
            }
            Some(code) => {
                assert_eq!(calls.len(), 1);
                assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
            }
            None => {
                assert_eq!(calls.len(), 1);
                assert_eq!(result.unwrap(), 34);
            }
        }
    }
}

#[test]
fn fs_infra_035_only_update_launch_can_set_the_maintenance_marker() {
    let home = Path::new(r"C:\offline fixture\仅合成");
    for updating in [false, true] {
        let block = environment(home, updating);
        assert!(block.ends_with(&[0, 0]));
        let vars: Vec<_> = block
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        let values = |key: &str| {
            vars.iter()
                .filter_map(|v| v.split_once('='))
                .filter(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v)
                .collect::<Vec<_>>()
        };
        assert_eq!(values("ANSWER_AUTOPILOT_HOME"), [home.to_str().unwrap()]);
        let marker = values("AA_OPS_LAUNCH");
        if updating {
            assert_eq!(marker, ["1"]);
            for proxy in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
                assert!(values(proxy).is_empty());
            }
        } else {
            assert!(marker.is_empty());
        }
    }
}
