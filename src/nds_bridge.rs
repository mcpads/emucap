//! Nintendo DS (DeSmuME) GDB-RSP ↔ emucap wire-protocol bridge.
//!
//! DeSmuME's headless CLI exposes one standard GDB-RSP stub per ARM core (ARM9, ARM7),
//! each on its own TCP port. This bridge speaks emucap's line-JSON protocol on one side and
//! standard RSP (`c`/`s`/`m`/`M`/`g`/`Z0`/`z0`/`?`) to those stubs on the other, routing
//! memory/registers/stepping/breakpoints to the ARM9 or ARM7 connection per request.
//!
//! Transport (`GdbRspClient`, `GdbTransport`, `GdbBridgeEnv`) comes from the adapter-neutral
//! `gdb_rsp` module.
//! Tier-1 (memory/registers/step/breakpoints) rides standard RSP. Screenshot, input, save/load
//! state, and disassemble, which standard RSP cannot serve, ride repo-owned custom RSP commands
//! the DeSmuME fork adds: `qEmucap,ss` returns a base64 PNG of both screens,
//! `QEmucap,input:<hexmask>[,<frames>]` forces the pad, `QEmucap,{save,load}state:<hexpath>`
//! drive native DeSmuME savestates, and `qEmucap,disasm:<addr>,<count>[,<mode>]` returns
//! base64 disassembly rows. `call_stack` needs no fork hook — it walks the ARM APCS r11 frame
//! chain over standard `g`/`m`. Remaining emulator-side verbs (trace, run_frames, …) still need a
//! fork hook and are reported as `unsupported` rather than advertised.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use crate::gdb_rsp::{GdbBridgeEnv, GdbError, GdbTransport};
use crate::live::protocol::{ProtocolError, Request, Response, PROTOCOL_VERSION};

/// The DeSmuME fork raises the GDB stub's `BUFMAX` to 32 KiB in patch 0006.
const GDBSTUB_BUFMAX: usize = 0x8000;
/// An `m` reply adds `$`, `#`, two checksum characters and a terminating NUL.
const GDBSTUB_REPLY_FRAMING: usize = 5;
/// Upper bound for the `M addr,len:` header, packet framing and checksum.
const GDBSTUB_WRITE_FRAMING: usize = 32;

/// Each guest byte occupies two hex characters. Check both directions at
/// compile time so larger chunks cannot overflow the stub's fixed buffers.
const fn checked_gdbstub_chunk(bytes: usize, framing: usize) -> usize {
    assert!(bytes * 2 + framing <= GDBSTUB_BUFMAX);
    bytes
}

/// A read reply must fit `hidden_buffer` to avoid crashing DeSmuME.
const MAX_READ_CHUNK: usize = checked_gdbstub_chunk(0x2000, GDBSTUB_REPLY_FRAMING);
/// The stub drops oversized incoming writes. Keep all chunks of a larger
/// write under one freeze so a running core cannot observe a partial update.
const MAX_WRITE_CHUNK: usize = checked_gdbstub_chunk(0x2000, GDBSTUB_WRITE_FRAMING);
/// Cap on a single `read_memory` length (matches the Mesen adapter's READ_CAP). A larger region is
/// read in chunks — an unbounded length would preallocate `length*2` and tie up the bridge on one
/// request. The region-size check in `route` also bounds it, but this caps the 4 GB `arm9`/`arm7` bus.
const MAX_READ_LEN: usize = 0x2_0000;
/// Cap on a single `write_memory` length (mirrors MAX_READ_LEN). A larger write is rejected rather
/// than streamed; within the cap it is split into MAX_WRITE_CHUNK packets.
const MAX_WRITE_LEN: usize = 0x2_0000;
/// Cap on a single `find_pattern` scan window (128 KB, matching the pc98 adapter). The 4 GB
/// `arm9`/`arm7` bus views would otherwise stream the whole address space over the GDB `m` path;
/// a longer request is scanned up to this cap and reported as `truncated_scan`.
const MAX_FIND_LEN: usize = 128 * 1024;
/// The bridge must return a terminal NDJSON response before the outer link's five-second read
/// deadline. DeSmuME's GDB stub cannot stream keepalives while the bridge polls a timed override,
/// so accept only a bounded real-time pulse here; longer holds remain available through
/// `set_input` plus an explicit release.
const MAX_SYNC_TIMED_INPUT_FRAMES: u64 = 120;
const TIMED_INPUT_POLL_INTERVAL: Duration = Duration::from_millis(8);
const TIMED_INPUT_DEADLINE: Duration = Duration::from_millis(4_000);
const FRAME_STEP_POLL_INTERVAL: Duration = Duration::from_millis(1);

const METHODS: &[&str] = &[
    "hello",
    "status",
    "get_rom_info",
    "read_memory",
    "write_memory",
    "get_state",
    "find_pattern",
    "dump_memory",
    "step",
    "step_instructions",
    "set_breakpoint",
    "clear_breakpoint",
    "list_breakpoints",
    "clear_all_breakpoints",
    "pause",
    "resume",
    "poll_events",
    "screenshot",
    "set_input",
    "press_buttons",
    "touch",
    "save_state",
    "load_state",
    "disassemble",
    "call_stack",
    "reset",
    "read_memory_batch",
    "execution_speed",
];

/// Requests that neither change guest memory nor move the stop.
const OBSERVATION_METHODS: &[&str] = &[
    "read_irq_transitions",
    ram_writer::METHOD,
    "read_input_polls",
    "hello",
    "status",
    "get_rom_info",
    "read_memory",
    "read_memory_batch",
    "get_state",
    "find_pattern",
    "dump_memory",
    "list_breakpoints",
    "poll_events",
    "screenshot",
    "save_state",
    "disassemble",
    "call_stack",
    "execution_speed",
];

/// Methods present in the shared emucap surface but not reachable through the DeSmuME RSP
/// stub. They resolve to a clear `unsupported` error and are omitted from advertised methods.
const UNSUPPORTED_METHODS: &[&str] = &[
    "run_frames",
    "probe",
    "watch_register",
    "set_trace",
    "get_trace",
    "break_on_reset",
];

const NDS_INPUT_BUTTONS: &[&str] = &[
    "a", "b", "x", "y", "l", "r", "start", "select", "up", "down", "left", "right",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpuId {
    Arm9,
    Arm7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimedOverrideTerminal {
    Completed,
    Interrupted { frames_elapsed: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameStepTerminal {
    Idle,
    Running,
    Completed,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameStepStatus {
    terminal: FrameStepTerminal,
    start: u64,
    end: u64,
    requested: u64,
    completed: u64,
}

impl CpuId {
    fn as_str(self) -> &'static str {
        match self {
            CpuId::Arm9 => "arm9",
            CpuId::Arm7 => "arm7",
        }
    }

    fn from_name(name: &str) -> Option<CpuId> {
        match name {
            "arm9" => Some(CpuId::Arm9),
            "arm7" => Some(CpuId::Arm7),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct NdsRegion {
    name: &'static str,
    base: u64,
    size: u64,
    cpu: CpuId,
    /// True for a bounded RAM window that `dump_memory` snapshots whole. The `arm9`/`arm7`
    /// full-bus views (4 GB, mostly ROM/MMIO/mirrors) are not dumpable — only the finite `main`
    /// RAM is meaningful for a cross-ROM diff.
    dumpable: bool,
}

/// v1 minimal NDS memory map. `main` is the shared 4 MB Main RAM (read via the ARM9 bus by
/// default); `arm9`/`arm7` expose each core's full bus with absolute addressing (base 0).
const MEMORY_REGIONS: &[NdsRegion] = &[
    NdsRegion {
        name: "main",
        base: 0x0200_0000,
        size: 0x0040_0000,
        cpu: CpuId::Arm9,
        dumpable: true,
    },
    NdsRegion {
        name: "arm9",
        base: 0,
        size: 0x1_0000_0000,
        cpu: CpuId::Arm9,
        dumpable: false,
    },
    NdsRegion {
        name: "arm7",
        base: 0,
        size: 0x1_0000_0000,
        cpu: CpuId::Arm7,
        dumpable: false,
    },
];

#[derive(Debug, Clone)]
struct NdsBreakpoint {
    cpu: CpuId,
    kind: String,
    addr: u64,
    ztype: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub enum NdsBridgeError {
    #[error("{0}")]
    BadParams(String),
    #[error("active native operation")]
    Busy,
    #[error("request cancelled")]
    Cancelled,
    #[error("{0}")]
    BadState(String),
    #[error("unknown method: {0}")]
    UnknownMethod(String),
    #[error("unsupported on nds (planned): {0}")]
    Unsupported(String),
    #[error("{0}")]
    Emulator(String),
    #[error("{0}")]
    NotFrozen(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Gdb(#[from] GdbError),
}

type NdsResult<T> = Result<T, NdsBridgeError>;

/// One CPU's GDB-RSP connection plus the async-stop bookkeeping for that core.
struct CpuConn<G> {
    id: CpuId,
    gdb: G,
    frozen: bool,
    events: Vec<Value>,
    control_unverified: bool,
}

pub struct NdsBridge<G> {
    arm9: CpuConn<G>,
    arm7: Option<CpuConn<G>>,
    env: GdbBridgeEnv,
    processor_clock: bool,
    instruction_stops: bool,
    irq_history: bool,
    ram_writer: bool,
    ram_open: Option<ram_writer::Opening>,
    dma_irq_archive: bool,
    dma_archive: bool,
    irq_frame_archive: bool,
    bps: BTreeMap<u64, NdsBreakpoint>,
    next_bp: u64,
    events: Vec<Value>,
    /// Bumped by every request outside the observation set, since those can change memory or the
    /// stop without changing the VBlank clock.
    boundary_seq: u64,
    control_unverified: bool,
    owned_control: bool,
    recording: Option<recording::Recorder>,
    keys: key_reads::State,
    recording_progress: crate::live::reconnect::owned::RecordingProgress,
    recording_deadline: Option<Instant>,
    last_recording: Option<Value>,
    request_cancellation: Option<crate::live::link::RequestCancellation>,
    producer_ownership: Option<crate::live::temporal::owner::ProducerOwnership>,
}

impl<G: GdbTransport> NdsBridge<G> {
    pub fn new(arm9: G, arm7: Option<G>, env: GdbBridgeEnv) -> Self {
        Self {
            arm9: CpuConn::new(CpuId::Arm9, arm9),
            arm7: arm7.map(|g| CpuConn::new(CpuId::Arm7, g)),
            env,
            processor_clock: false,
            instruction_stops: false,
            irq_history: false,
            ram_writer: false,
            ram_open: None,
            dma_irq_archive: false,
            dma_archive: false,
            irq_frame_archive: false,
            bps: BTreeMap::new(),
            next_bp: 1,
            events: Vec::new(),
            boundary_seq: 0,
            control_unverified: false,
            owned_control: false,
            recording: None,
            keys: Default::default(),
            recording_progress: Default::default(),
            recording_deadline: None,
            last_recording: None,
            request_cancellation: None,
            producer_ownership: None,
        }
    }

    pub fn handle_request_cancellable(
        &mut self,
        req: Request,
        token: crate::live::link::RequestCancellation,
    ) -> Response {
        self.request_cancellation = Some(token);
        let result = self.handle_request(req);
        self.request_cancellation = None;
        result
    }

    pub fn handle_request(&mut self, req: Request) -> Response {
        let id = req.id;
        if !OBSERVATION_METHODS.contains(&req.method.as_str()) {
            self.boundary_seq += 1;
        }
        let result = match req.method.as_str() {
            "hello" => self.hello(),
            "status" => self.status(),
            "read_irq_transitions" if self.irq_history => self.read_irq_transitions(&req.params),
            ram_writer::METHOD if self.ram_writer => self.main_ram_writer(&req.params),
            "read_input_polls" if self.keys.available => self.read_keys(&req.params),
            "queue_input_poll_replay" if self.keys.available => self.queue_keys(&req.params),
            "record_window" if self.recording.is_some() => self.record_window(&req.params),
            "abort_recording" if self.recording.is_some() => Ok(json!({"status":"not_active"})),
            "get_rom_info" => self.get_rom_info(),
            "read_memory" => self.read_memory(&req.params),
            "write_memory" => self.write_memory(&req.params),
            "find_pattern" => self.find_pattern(&req.params),
            "dump_memory" => self.dump_memory(&req.params),
            "get_state" => self.get_state(&req.params),
            "step" => self.step(&req.params),
            "step_instructions" => self.step_instructions(&req.params),
            "set_breakpoint" => self.set_breakpoint(&req.params),
            "clear_breakpoint" => self.clear_breakpoint(&req.params),
            "list_breakpoints" => self.list_breakpoints(),
            "clear_all_breakpoints" => self.clear_all_breakpoints(),
            "pause" if self.owned_control && self.request_cancellation.is_some() => self
                .pause_target(&req.params)
                .and_then(|_| self.verify_owned_halt())
                .map(|_| json!({"state":"frozen","cpus":{"arm9":"frozen","arm7":"frozen"}})),
            "pause" => self.pause(&req.params),
            "resume" => self.resume(&req.params),
            "poll_events" => self.poll_events(&req.params),
            "screenshot" => self.screenshot(),
            "set_input" => self.set_input(&req.params),
            "press_buttons" => self.press_buttons(&req.params),
            "touch" => self.touch(&req.params),
            "save_state" => self.save_state(&req.params),
            "load_state_verified" => self.load_state_verified(&req.params),
            "load_state" => self.load_state(&req.params),
            "disassemble" => self.disassemble(&req.params),
            "call_stack" => self.call_stack(&req.params),
            "reset" => self.reset(&req.params),
            "read_memory_batch" => self.read_memory_batch(&req.params),
            "execution_speed" => self.execution_speed(&req.params),
            other if UNSUPPORTED_METHODS.contains(&other) => {
                Err(NdsBridgeError::Unsupported(other.into()))
            }
            other => Err(NdsBridgeError::UnknownMethod(other.into())),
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

    pub fn backend_terminal(&self) -> bool {
        self.control_unverified
            || self.arm9.control_unverified
            || self.arm9.gdb.is_terminal()
            || self.arm7.as_ref().is_some_and(|connection| {
                connection.control_unverified || connection.gdb.is_terminal()
            })
    }
}

mod breakpoints;
mod cpu;
mod debug;
mod direct_entry;
mod dispatch;
mod dma_archive;
mod input_state;
pub mod irq;
mod irq_archive;
mod key_reads;
mod observation;
mod owned_frame;
mod ram_writer;
mod recording;
mod saved_state;
mod service;
mod support;
mod temporal_owner;
use support::*;

#[cfg(test)]
#[path = "nds_bridge_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "nds_bridge_temporal_tests.rs"]
mod temporal_tests;
