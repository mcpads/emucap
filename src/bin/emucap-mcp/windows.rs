//! Keep the host transport private to this controller.

use std::io;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Foundation::{
    SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
};

/// Redirecting emulator output to its own log still allows CreateProcess to
/// copy the original inheritable pipes. The host would then wait for the
/// emulator to exit before seeing EOF from a controller that already exited.
pub(super) fn isolate_stdio() -> io::Result<()> {
    for handle in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: these process standard handles are borrowed during startup.
        // Only the inheritance bit is changed. No handle is closed or replaced.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use emucap::live::{link::EmulatorLink, tcp};
    use std::net::TcpListener;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::GetHandleInformation;
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

    #[test]
    fn controller_releases_pipes_and_listener_while_child_is_alive() {
        // Exercise process-global stdio in an isolated copy of the test executable.
        const CHILD: &str = "EMUCAP_TEST_WINDOWS_CONTROLLER";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "windows::tests::controller_releases_pipes_and_listener_while_child_is_alive",
                ])
                .env(CHILD, "1")
                .env("EMUCAP_EMU_HOME", home.path())
                .stdin(Stdio::piped())
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(home.path().join("completed").is_file(), "{output:?}");
            return;
        }

        isolate_stdio().unwrap();
        for handle in [
            io::stdin().as_raw_handle(),
            io::stdout().as_raw_handle(),
            io::stderr().as_raw_handle(),
        ] {
            let mut flags = 0;
            // SAFETY: the test process owns these three live pipes and flags is writable.
            assert_ne!(unsafe { GetHandleInformation(handle, &mut flags) }, 0);
            assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
        }
        let mut link = tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap();
        assert!(matches!(
            link.call("status", serde_json::json!({})),
            Err(emucap::live::link::LinkError::NotConnected)
        ));
        let addr = link.local_addr();
        // A detached command interpreter waits on its own empty stdin pipe.
        // Child::wait closes the pipe so it exits even when rebinding fails.
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/q"])
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        drop(link);
        let rebound = TcpListener::bind(addr);
        let still_running = child.try_wait().unwrap().is_none();
        child.wait().unwrap();
        assert!(still_running);
        assert!(rebound.is_ok(), "{rebound:?}");
        let home = std::path::PathBuf::from(std::env::var_os("EMUCAP_EMU_HOME").unwrap());
        std::fs::write(home.join("completed"), b"ok").unwrap();
    }
}
