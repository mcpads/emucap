use super::*;

#[cfg(unix)]
fn code(n: u32) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    ExitStatus::from_raw((n as i32) << 8)
}

#[cfg(windows)]
fn code(n: u32) -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    ExitStatus::from_raw(n)
}

#[test]
fn reports_only_children_from_the_matching_launch() {
    let (inner, outer) = observe(|| {
        let (_, inner) = observe(|| {
            reporter().unwrap().send((10, code(3))).unwrap();
        });
        let tx = reporter().unwrap();
        tx.send((12, code(99))).unwrap();
        tx.send((11, code(8))).unwrap();
        tx.send((10, code(5))).unwrap();
        inner
    });
    assert!(reporter().is_none());
    let mut first = json!({});
    let mut second = json!({});
    inner.annotate(&mut first, 10, None);
    outer.annotate(&mut second, 10, Some(11));
    assert_eq!(first["startup_exits"]["emulator"]["code"], 3);
    assert_eq!(second["startup_exits"]["emulator"]["code"], 5);
    assert_eq!(second["startup_exits"]["bridge"]["code"], 8);
}

#[test]
fn does_not_report_termination_after_a_readiness_failure() {
    let (send, exits) = observe(|| reporter().unwrap());
    let mut outcome = json!({"launched":true});
    exits.annotate(&mut outcome, 10, None);
    assert_eq!(outcome, json!({"launched":true}));
    assert!(send.send((10, code(1))).is_err());
}

#[test]
fn reaper_retains_the_real_child_exit_status() {
    use crate::launch::{spawn_detached, LaunchSpec};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("exit.log");
    #[cfg(unix)]
    let spec = LaunchSpec::new("/bin/sh", log).args(["-c", "exit 23"]);
    #[cfg(windows)]
    let spec = LaunchSpec::new("cmd.exe", log).args(["/d", "/c", "exit", "/b", "23"]);
    let (pid, exits) = observe(|| spawn_detached(&spec).unwrap());
    let (observed, status) = exits.0.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(observed, pid);
    assert_eq!(status.code(), Some(23));
}

#[cfg(windows)]
#[test]
fn windows_exception_codes_keep_their_full_unsigned_value() {
    let result = describe(1, code(0xc0000005));
    assert_eq!(result["code"], 0xc0000005_u32);
    assert_eq!(result["code_hex"], "0xC0000005");
}

#[cfg(unix)]
#[test]
fn terminated_child_has_a_signal_instead_of_an_invented_exit_code() {
    use std::os::unix::process::ExitStatusExt;
    let result = describe(1, ExitStatus::from_raw(libc::SIGTERM));
    assert!(result["code"].is_null());
    assert_eq!(result["signal"], libc::SIGTERM);
}
