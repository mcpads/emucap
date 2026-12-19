//! Collect exits during a synchronous launch, before cleanup can change the result.
//! The reaper owns the child handle. Never look up a process again by a recycled PID.

use serde_json::{json, Value};
use std::cell::RefCell;
use std::process::ExitStatus;
use std::sync::mpsc;
use std::time::{Duration, Instant};

type Reporter = mpsc::Sender<(u32, ExitStatus)>;

thread_local! {
    static ACTIVE: RefCell<Option<Reporter>> = const { RefCell::new(None) };
}

pub(super) fn reporter() -> Option<Reporter> {
    ACTIVE.with_borrow(Clone::clone)
}

struct Scope(Option<Reporter>);

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.replace(self.0.take());
    }
}

/// Only children spawned on this thread inside `launch` report to this receiver.
/// Once readiness is confirmed the receiver can be dropped without waiting.
pub fn observe<T>(launch: impl FnOnce() -> T) -> (T, StartupExits) {
    let (send, recv) = mpsc::channel();
    let _scope = Scope(ACTIVE.replace(Some(send)));
    (launch(), StartupExits(recv))
}

pub struct StartupExits(mpsc::Receiver<(u32, ExitStatus)>);

impl StartupExits {
    /// Call on a failed launch *before* terminating owned processes. Leave live or
    /// unobserved children out. Both reapers share one small scheduling allowance.
    pub fn annotate(self, outcome: &mut Value, emulator: u32, bridge: Option<u32>) {
        let deadline = Instant::now() + Duration::from_millis(50);
        let mut exits = serde_json::Map::new();
        while exits.len() < 1 + usize::from(bridge.is_some()) {
            let budget = deadline.saturating_duration_since(Instant::now());
            let Ok((pid, status)) = self.0.recv_timeout(budget) else {
                break;
            };
            let role = if pid == emulator {
                "emulator"
            } else if Some(pid) == bridge {
                "bridge"
            } else {
                continue;
            };
            exits.insert(role.into(), describe(pid, status));
        }
        if !exits.is_empty() {
            outcome["startup_exits"] = Value::Object(exits);
        }
    }
}

fn describe(pid: u32, status: ExitStatus) -> Value {
    #[cfg(windows)]
    {
        let code = status.code().map(|code| code as u32);
        json!({"pid":pid, "code":code, "code_hex":code.map(|n| format!("0x{n:08X}"))})
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        json!({"pid":pid, "code":status.code(), "signal":status.signal()})
    }
    #[cfg(not(any(unix, windows)))]
    json!({"pid":pid, "code":status.code()})
}

#[cfg(test)]
#[path = "startup_tests.rs"]
mod tests;
