//! PSP (PPSSPP) WebSocket ↔ emucap wire-protocol bridge.
//!
//! PPSSPP's built-in remote debugger speaks JSON over a WebSocket at
//! `ws://127.0.0.1:<port>/debugger` with subprotocol `debugger.ppsspp.org`: a request is
//! `{"event": "<name>", ...params}`, the matching response reuses the same event name, and PPSSPP
//! also emits spontaneous events (log lines, breakpoint/stepping hits) unprompted.
//!
//! `WsTransport` abstracts that call/drain surface so `PpssppBridge` can run against either the real
//! `TungsteniteWs` connection or the `FakeWs` test double. Wired up today: `status` (via PPSSPP's
//! `version` + `game.status` + `cpu.status`), `hello` (identity handshake), `read_memory`/`write_memory`
//! (via `memory.read`/`memory.write`, base64 on the wire), `get_state` (via `cpu.getAllRegs`, GPR
//! category flattened to `cpu.<name>`), `disassemble` (via `memory.disasm`), breakpoints
//! (`cpu.breakpoint.*`/`memory.breakpoint.*`), stepping (`cpu.stepInto`), pause/resume
//! (`cpu.stepping`/`cpu.resume`), `poll_events` (draining PPSSPP's spontaneous `cpu.stepping`
//! events), `screenshot` (the patched native `emucap.screenshot`, which reads existing output
//! while CPU-halted and uses a GPU boundary while running), `set_input`/
//! `press_buttons` (`input.buttons.send`/`input.buttons.press`, both stock PPSSPP WS commands —
//! no fork hook needed), `save_state`/`load_state` (the emucap fork's `savestate.save`/
//! `savestate.load`, stock PPSSPP exposes no WS savestate command), `reset` (stock `game.reset`),
//! and `get_rom_info` (stock `game.status` for id/title + a locally computed sha1 of the
//! `EMUCAP_CONTENT` image, since PPSSPP's WS API never exposes a content path or hash). `step`
//! advances to an exact emulated PSP VBlank-start boundary through the fork's
//! `emucap.frameStep`; it does not claim that a host-rendered frame was presented.
//!
//! Two PPSSPP protocol quirks shape the stepping/pause/resume/poll_events code below:
//! - `cpu.stepInto`/`cpu.stepOver`/`cpu.stepOut`/`cpu.runUntil`/`cpu.nextHLE` have **no synchronous
//!   reply** — PPSSPP acks them with a *differently named* spontaneous `cpu.stepping` event once the
//!   step completes (`SteppingSubscriber.cpp`). The fork echoes each request's `ticket` on these
//!   asynchronous stepping/resume acknowledgements, so the transport can correlate them just as it
//!   does ordinary same-name replies and errors.
//! - The emucap fork preserves the halted generation's `reason`/`relatedAddress` after
//!   `Core_Break()` clears its pending step command. `poll_events` therefore attributes a hit only
//!   when PPSSPP says it stopped for `cpu.breakpoint` or `memory.breakpoint`. Bare events from an
//!   older compatible fork retain the previous PC/hit-count inference as a compatibility fallback;
//!   an explicit non-breakpoint reason is never reinterpreted as a hit.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::live::protocol::{ProtocolError, Request, Response, PROTOCOL_VERSION};
use base64::Engine;
use serde_json::{json, Value};

/// PPSSPP subprotocol the debugger WebSocket upgrade must advertise (`Core/Debugger/WebSocket.cpp`).
const PPSSPP_SUBPROTOCOL: &str = "debugger.ppsspp.org";

/// v1 PSP memory map. `main` is PSP user RAM at `Core/MemMap.h`'s
/// `PSP_GetUserMemoryBase()`. `read_memory`/`write_memory` add this base to the
/// request's `address`/`start` offset; PPSSPP's own `memory.read`/`memory.write` take the resulting
/// absolute address.
const MEMORY_TYPES: &[&str] = &["main"];

/// Absolute PSP address of the start of user RAM (`Core/MemMap.h: PSP_GetUserMemoryBase()`).
const PSP_MAIN_RAM_BASE: u64 = 0x0880_0000;

/// Routable extent of `main` (user RAM) above `PSP_MAIN_RAM_BASE`. PPSSPP maps user RAM
/// `PSP_GetUserMemoryBase()` (0x0880_0000) .. `PSP_GetUserMemoryEnd()` = `0x0800_0000 + g_MemorySize`;
/// the default `g_MemorySize` is `RAM_NORMAL_SIZE` = 0x0200_0000 (PSP-1000, `System.cpp`), so user RAM
/// ends at 0x0A00_0000 — 24 MiB (`Core/MemMap.{h,cpp}`). Extra-RAM models (PSP-2000 slim / remaster
/// games) map more, but 24 MiB is the conservative floor that never aliases past user RAM into another
/// region — the value this default headless build maps. `read_memory`/`write_memory` reject any access
/// whose `[offset, offset+length)` leaves `[0, PSP_MAIN_RAM_SIZE]`, so an out-of-bounds `main` write
/// cannot corrupt non-`main` memory while the bridge reports success.
const PSP_MAIN_RAM_SIZE: u64 = 0x0180_0000;

/// Cap on a single `read_memory` length (matches the NDS/Mesen adapters' read cap). PPSSPP's
/// `memory.read` itself streams the reply in 65535-byte base64 fragments and would happily serve an
/// enormous range in one response; the cap here bounds how much a single emucap request can tie up
/// the bridge and the wire, not a PPSSPP-side limit. A larger region is read in multiple requests
/// (advance the start address).
const MAX_READ_LEN: usize = 0x2_0000;

/// Cap on `press_buttons`' `frames` (hold duration). PPSSPP only acks `input.buttons.press` once
/// the button auto-releases after `duration` frames elapse (`WebSocketInputState::Broadcast`), so
/// `call()` blocks for that long — at PSP's ~60 fps a large `frames` value (e.g. a 10s hold, 600
/// frames) runs past the bridge binary's 8s WS read timeout (`emucap-ppsspp-bridge.rs`). Tickets keep
/// a late release from being mistaken for another command, but the original call would still fail
/// and need best-effort input cleanup. 240 frames (~4s at 60 fps) leaves a comfortable margin under
/// that timeout for the round trip and any frame-timing jitter; hold a button longer by issuing
/// repeated `press_buttons` calls or `set_input` instead.
const MAX_PRESS_FRAMES: u64 = 240;

/// Dedicated WS read budget for `save_state`/`load_state`, threaded per-call over the bridge's
/// default read timeout (8s, `emucap-ppsspp-bridge.rs`). The emucap fork's `SaveStateSubscriber.cpp`
/// runs the async save/load on the EmuThread and blocks up to `cv.wait_for(..., seconds(15))` before
/// it replies. The 8s default is shorter than that worst case, so a slow (>8s) save/load would time
/// out on the bridge's socket read while PPSSPP is still working, reporting a spurious failure.
/// Ticket correlation prevents that late response from contaminating the next request, while this
/// dedicated budget avoids the false timeout in the first place. It remains bounded so a genuinely
/// wedged save still surfaces an error rather than hanging forever.
const SAVESTATE_READ_TIMEOUT: Duration = Duration::from_secs(20);

// A running screenshot may wait 5s for GE halt, then 5s for native readback.
const SCREENSHOT_READ_TIMEOUT: Duration = Duration::from_secs(12);

/// Dedicated WS read budget for `reset`. The emucap fork's headless build performs a *real* reboot
/// (`PSP_Shutdown` + re-init) on its run loop and blocks the `game.reset` ack until that reboot
/// completes (`GameSubscriber.cpp`, capped fork-side at 30s). The default 8s read is shorter than a
/// full commercial-title reboot, so — like `save_state` — this call gets its own budget past the
/// fork's wait. Kept bounded so a wedged reboot still surfaces an error rather than hanging forever.
const RESET_READ_TIMEOUT: Duration = Duration::from_secs(35);

/// After `game.reset` acks, how many times to poll `cpu.status.stepping` — and the gap between polls
/// — to confirm the reboot actually left the CPU halted at the fresh boot entry before reporting
/// completion. The headless fork only acks once the reboot finished and halted the core
/// (`CORE_STEPPING_CPU`), so the first poll already reads stepping (no wait). A display:true GUI
/// session does not block `game.reset` and keeps the core running through an async reboot, so these
/// polls read "still running" and `reset` reports the async reboot instead of a false "completed".
const RESET_HALT_POLLS: u32 = 3;
const RESET_HALT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Methods this bridge actually dispatches — kept truthful to `handle_request` so callers can trust
/// `status.methods`/`hello.methods`. Add a name only with its working handler.
const METHODS: &[&str] = &[
    "hello",
    "status",
    "get_rom_info",
    "read_memory",
    "write_memory",
    "find_pattern",
    "dump_memory",
    "probe",
    "get_state",
    "disassemble",
    "call_stack",
    "set_breakpoint",
    "clear_breakpoint",
    "list_breakpoints",
    "clear_all_breakpoints",
    "step",
    "step_instructions",
    "pause",
    "resume",
    "poll_events",
    "screenshot",
    "set_input",
    "press_buttons",
    "save_state",
    "load_state",
    "reset",
    "read_memory_batch",
    "execution_speed",
];

/// Requests that neither change guest memory nor move the stop.
const OBSERVATION_METHODS: &[&str] = &[
    "hello",
    "status",
    "get_rom_info",
    "read_memory",
    "read_memory_batch",
    "find_pattern",
    "dump_memory",
    "read_input_polls",
    "get_state",
    "disassemble",
    "call_stack",
    "list_breakpoints",
    "poll_events",
    "screenshot",
    "save_state",
    "execution_speed",
];

/// Known internal wire names that have no meaningful PPSSPP implementation.
/// Dispatching one of these returns a clear `unsupported` error instead of `unknown_method`,
/// reserving `unknown_method` for genuine typos/garbage method names. These internal wire names are
/// not capability metadata; public callers discover only working methods through status.
const UNSUPPORTED_METHODS: &[&str] = &[
    "run_frames",
    "watch_register",
    "set_trace",
    "get_trace",
    "break_on_reset",
];

/// Native PSP display resolution — `emucap.screenshot`'s output framebuffer capture is always
/// this size in practice (it downloads the GE's *display* output, not an upscaled render target).
const PSP_SCREEN_WIDTH: u64 = 480;
const PSP_SCREEN_HEIGHT: u64 = 272;

/// emucap common PSP button name → PPSSPP's own button name (`Core/Debugger/WebSocket/InputSubscriber.cpp`
/// `buttonLookup`). Face buttons use PlayStation naming on the PPSSPP side (cross/circle/square/
/// triangle); shoulder buttons are ltrigger/rtrigger (no L2/R2 in the common surface). D-pad and
/// start/select share the emucap name verbatim. This is the full set PPSSPP maps input for today
/// (home/screen/note/hold/wlan/... are real PPSSPP button names but not part of the emucap common
/// surface, so they are not accepted here).
const PSP_INPUT_BUTTONS: &[&str] = &[
    "a", "b", "x", "y", "l", "r", "start", "select", "up", "down", "left", "right",
];

fn psp_button_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "a" => "cross",
        "b" => "circle",
        "x" => "square",
        "y" => "triangle",
        "l" => "ltrigger",
        "r" => "rtrigger",
        "start" => "start",
        "select" => "select",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        _ => return None,
    })
}

fn psp_input_buttons_json() -> Value {
    json!({
        "system": "psp",
        "buttons": PSP_INPUT_BUTTONS,
        "implemented": true,
        "notes": "Button names map to PSP: a→cross(✕), b→circle(○), x→square(□), y→triangle(△), l→ltrigger, r→rtrigger, plus start, select, and the d-pad (up/down/left/right). Confirm/cancel is game-defined — Japanese titles typically confirm with circle (b) and cancel with cross (a). Stock PPSSPP WebSocket commands (input.buttons.send/press), no fork hook needed. set_input holds until changed (a full replace — an empty list releases every button); press_buttons is a terminal-ack timed pulse for exactly one button and rejects multi-button lists because stock PPSSPP cannot apply them in one frame window.",
    })
}

/// Parse and validate a `buttons` param (list of emucap button names) against `PSP_INPUT_BUTTONS`.
/// An unknown button is rejected rather than silently dropped; an absent/empty list is valid
/// (means "no buttons" — `set_input` uses that to release everything).
fn button_list(raw: Option<&Value>) -> BridgeResult<Vec<String>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let Some(items) = raw.as_array() else {
        return Err(BridgeError::BadParams("buttons must be a list".into()));
    };
    let mut names = Vec::new();
    for value in items {
        let key = value
            .as_str()
            .map(|s| s.trim().to_ascii_lowercase())
            .ok_or_else(|| BridgeError::BadParams("buttons must be a list of strings".into()))?;
        if psp_button_name(&key).is_none() {
            return Err(BridgeError::BadParams(format!(
                "unsupported psp button: {key}; valid: {}",
                PSP_INPUT_BUTTONS.join(", ")
            )));
        }
        names.push(key);
    }
    Ok(names)
}

#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("{0}")]
    BadParams(String),
    #[error("{0}")]
    BadState(String),
    #[error("another parent operation owns native control")]
    Busy,
    #[error("operation cancelled")]
    Cancelled,
    #[error("unknown method: {0}")]
    UnknownMethod(String),
    #[error("unsupported on psp: {0}")]
    Unsupported(String),
    #[error("{0}")]
    Emulator(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Ws(#[from] tungstenite::Error),
}

type BridgeResult<T> = Result<T, BridgeError>;

/// The PPSSPP debugger WebSocket call/drain surface `PpssppBridge` runs against — implemented for
/// real by `TungsteniteWs` and for tests by `FakeWs`.
mod transport;
pub use transport::{TungsteniteWs, WsTransport};

/// One emucap-assigned breakpoint's PPSSPP-side identity, so `clear_breakpoint`/`list_breakpoints`
/// can find the right `cpu.breakpoint.remove`/`memory.breakpoint.remove` call and `poll_events` can
/// classify a stop as a hit on this breakpoint.
#[derive(Debug, Clone)]
struct PpssppBreakpoint {
    /// "exec" (routes through `cpu.breakpoint.*`) or "read"/"write" (routes through
    /// `memory.breakpoint.*`).
    kind: String,
    address: u64,
    /// Watched byte length — 1 (unused) for "exec", the `memory.breakpoint.add` `size` for a
    /// memory breakpoint.
    length: u64,
    /// Last-seen `memory.breakpoint.list` `hits` count for this breakpoint (memory kind only) — a
    /// hit-count delta is how `poll_events` attributes a stop to a specific memory breakpoint,
    /// since the stop event's `pc` is the accessing instruction, not the watched address.
    last_hits: u64,
}

pub struct PpssppBridge<T> {
    ws: T,
    bps: BTreeMap<u64, PpssppBreakpoint>,
    next_bp: u64,
    /// Stop events already drained from the transport but held back by a `poll_events`
    /// `breakpoint_id` filter that did not match them — returned on a later unfiltered/matching
    /// poll (mirrors the NDS bridge's `events` field).
    events: Vec<Value>,
    /// Content image path for `get_rom_info` — PPSSPP's own WS API never exposes a path or hash
    /// (`game.status`'s `game` object is just `{id, version, title}`), so this bridge computes it
    /// locally, same as the NDS/PC-98 bridges' `EMUCAP_CONTENT`.
    content: Option<PathBuf>,
    /// Display name and launch identity supplied by the managed launcher. Transport
    /// authentication validates the launch before `hello` is exchanged.
    name: Option<String>,
    launch_id: Option<String>,
    /// Monotonic counter minting a unique `ticket` for each timed `input.buttons.press`, so the
    /// bridge can correlate a delayed release ack to the exact press that issued it (see
    /// `press_buttons` / `WsTransport::call_ticketed`).
    next_ticket: u64,
    /// Last persistent replacement applied through this bridge. `None` means ownership is not
    /// observable yet (for example, the bridge attached to an already-running PPSSPP instance).
    /// Once this process performs set/release, reconnecting MCP sessions can recover that state.
    held_buttons: Option<Vec<String>>,
    /// Bumped by every request outside the observation set, since those can change memory or the
    /// stop without changing the VBlank clock.
    boundary_seq: u64,
    control_unverified: bool,
    owned_control: bool,
    request_cancellation: Option<crate::live::link::RequestCancellation>,
    recording: Option<recording::Recording>,
    controller_recording: Option<controller_recording::ControllerRecording>,
    recording_progress: crate::live::reconnect::owned::RecordingProgress,
    recording_deadline: Option<std::time::Instant>,
    last_recording: Option<Value>,
    launch_recording_pc: Option<u32>,
    recording_module_map: Option<module_map::ModuleMap>,
    recording_save_sha256: Option<String>,
    producer_ownership: Option<crate::live::temporal::owner::ProducerOwnership>,
}

impl<T: WsTransport> PpssppBridge<T> {
    pub fn new(ws: T) -> Self {
        let mut bridge = Self::with_identity(
            ws,
            std::env::var_os("EMUCAP_CONTENT").map(PathBuf::from),
            std::env::var("EMUCAP_NAME").ok(),
            None,
        );
        bridge.launch_id = std::env::var("EMUCAP_LAUNCH_ID").ok();
        bridge
    }

    /// Explicit-content constructor — `new()` reads `EMUCAP_CONTENT` from the process environment
    /// (set by the launcher alongside the PPSSPP debugger port); this lets tests supply the
    /// content path directly instead of mutating process-global env. `name` is left unset.
    pub fn with_content(ws: T, content: Option<PathBuf>) -> Self {
        Self::with_identity(ws, content, None, None)
    }

    /// Full constructor retaining the former token argument for source compatibility. Transport
    /// authentication consumes the token before requests reach this bridge.
    pub fn with_identity(
        ws: T,
        content: Option<PathBuf>,
        name: Option<String>,
        _front_key: Option<String>,
    ) -> Self {
        Self {
            ws,
            bps: BTreeMap::new(),
            next_bp: 1,
            events: Vec::new(),
            content,
            name,
            launch_id: None,
            next_ticket: 1,
            held_buttons: None,
            boundary_seq: 0,
            control_unverified: false,
            owned_control: false,
            request_cancellation: None,
            recording: None,
            controller_recording: None,
            recording_progress: Default::default(),
            recording_deadline: None,
            last_recording: None,
            launch_recording_pc: None,
            recording_module_map: None,
            recording_save_sha256: None,
            producer_ownership: None,
        }
    }

    pub fn backend_terminal(&self) -> bool {
        self.control_unverified || self.ws.is_terminal()
    }

    pub fn handle_request_cancellable(
        &mut self,
        req: Request,
        cancellation: crate::live::link::RequestCancellation,
    ) -> Response {
        self.request_cancellation = Some(cancellation);
        let response = self.handle_request(req);
        self.request_cancellation = None;
        response
    }

    pub fn handle_request(&mut self, req: Request) -> Response {
        let id = req.id;
        if !OBSERVATION_METHODS.contains(&req.method.as_str()) {
            self.boundary_seq += 1;
        }
        let result = match req.method.as_str() {
            "record_window" if self.recording.is_some() => self.record_window(&req.params),
            "hello" => self.hello(),
            "status" => self.status(),
            "get_rom_info" => self.get_rom_info(),
            "read_memory" => self.read_memory(&req.params),
            "write_memory" => self.write_memory(&req.params),
            "find_pattern" => self.find_pattern(&req.params),
            "dump_memory" => self.dump_memory(&req.params),
            "probe" => self.probe(&req.params),
            "queue_input_poll_replay" if self.recording.is_some() => {
                self.queue_input_poll_replay(&req.params)
            }
            "read_input_polls" if self.recording.is_some() => self.read_input_polls(&req.params),
            "get_state" => self.get_state(&req.params),
            "disassemble" => self.disassemble(&req.params),
            "call_stack" => self.call_stack(&req.params),
            "set_breakpoint" => self.set_breakpoint(&req.params),
            "clear_breakpoint" => self.clear_breakpoint(&req.params),
            "list_breakpoints" => self.list_breakpoints(),
            "clear_all_breakpoints" => self.clear_all_breakpoints(),
            "step" => self.step(&req.params),
            "step_instructions" => self.step_instructions(&req.params),
            "pause" => self.pause(&req.params),
            "resume" => self.resume(&req.params),
            "poll_events" => self.poll_events(&req.params),
            "screenshot" => self.screenshot(),
            "set_input" => self.set_input(&req.params),
            "press_buttons" => self.press_buttons(&req.params),
            "save_state" => self.save_state(&req.params),
            "load_state_verified" => self.load_verified(&req.params),
            "load_state" if req.params.get("expected_sha256").is_some() => {
                self.load_verified(&req.params)
            }
            "load_state" => self.load_state(&req.params),
            "reset" => self.reset(&req.params),
            "read_memory_batch" => self.read_memory_batch(&req.params),
            "execution_speed" => self.execution_speed(&req.params),
            other if UNSUPPORTED_METHODS.contains(&other) => {
                Err(BridgeError::Unsupported(other.into()))
            }
            other => Err(BridgeError::UnknownMethod(other.into())),
        };
        match result {
            Ok(value) => Response {
                id,
                ok: true,
                result: Some(value),
                error: None,
            },
            Err(err) => Response {
                id,
                ok: false,
                result: None,
                error: Some(ProtocolError {
                    kind: error_kind(&err).into(),
                    message: err.to_string(),
                }),
            },
        }
    }
}

mod controller_recording;
mod debug;
mod input_state;
mod module_map;
mod observation;
/// True when `err` is a socket read that timed out (the transport's per-read budget elapsed) — as
/// opposed to a PPSSPP-reported error or a protocol/parse failure. A tungstenite read timeout
/// surfaces as `Ws(Io(WouldBlock|TimedOut))`; `FakeWs` models it as `Io(WouldBlock)`.
mod recording;
mod service;
mod support;
mod temporal_owner;
use support::*;

#[cfg(test)]
#[path = "ppsspp_bridge_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ppsspp_bridge_temporal_tests.rs"]
mod temporal_tests;

#[cfg(test)]
#[path = "ppsspp_bridge_transport_tests.rs"]
mod transport_tests;
