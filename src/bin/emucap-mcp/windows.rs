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
#[path = "windows_tests.rs"]
mod tests;
