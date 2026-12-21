use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[cfg(test)]
use crate::gdb_rsp::GdbResult;
use crate::gdb_rsp::{GdbBridgeEnv, GdbError, GdbTransport};
use crate::live::protocol::{ProtocolError, Request, Response, PROTOCOL_VERSION};

const MAX_READ_CHUNK: usize = 0x4000;
const MAX_BREAKPOINT_SNAPSHOTS: usize = 16;
const MAX_BREAKPOINT_SNAPSHOT_BYTES: u64 = 0x4000;
const MAX_FIND_LEN: usize = 128 * 1024;
const MAX_SYNC_TIMED_INPUT_FRAMES: u64 = 120;
const MAX_POINTER_DELTA: i64 = 127;
const TRACE_CAP: usize = 4096;
const MAX_TRACE_READ_BYTES: u64 = 16 * 1024 * 1024;
const LEGACY_STATE_FORMAT: &str = "emucap-mame-pc98-state-v1";
const STATE_FORMAT: &str = "emucap-mame-pc98-state-v2";
const SAVE_ITEMS_DIR: &str = "saveitems";
const SAVE_ITEMS_MANIFEST: &str = "saveitems/manifest.txt";
const FRAMEBUFFER_MEMBER: &str = "screen/framebuffer.rgb32";
const MAX_STATE_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_STATE_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_STATE_ARCHIVE_ENTRIES: u64 = 4104;
const MAX_STATE_CENTRAL_DIRECTORY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SAVE_ITEM_MEMBERS: usize = 4096;
const MAX_SAVE_ITEM_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_SAVE_ITEM_FILENAME_BYTES: usize = 255;
const MAX_SAVE_ITEM_INTEGER: u64 = 9_007_199_254_740_991;
const MAX_SAVE_ITEM_MEMBER_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SAVE_ITEM_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const METHODS: &[&str] = &[
    "hello",
    "status",
    "read_memory",
    "find_pattern",
    "dump_memory",
    "get_rom_info",
    "change_media",
    "read_memory_batch",
    "execution_speed",
    "write_memory",
    "get_state",
    "save_state",
    "load_state",
    "probe",
    "poll_events",
    "set_breakpoint",
    "clear_breakpoint",
    "list_breakpoints",
    "clear_all_breakpoints",
    "screenshot",
    "set_input",
    "press_buttons",
    "move_pointer",
    "reset",
    "break_on_reset",
    "step",
    "step_instructions",
    "run_frames",
    "disassemble",
    "watch_register",
    "set_trace",
    "get_trace",
    "call_stack",
    "pause",
    "resume",
];

const MEMORY_REGIONS: &[MemoryRegion] = &[
    MemoryRegion {
        name: "cpu",
        base: 0x00000,
        size: 0x100000,
    },
    MemoryRegion {
        name: "gvram_b",
        base: 0xA8000,
        size: 0x8000,
    },
    MemoryRegion {
        name: "gvram_g",
        base: 0xB8000,
        size: 0x8000,
    },
    MemoryRegion {
        name: "gvram_i",
        base: 0xE0000,
        size: 0x8000,
    },
    MemoryRegion {
        name: "gvram_r",
        base: 0xB0000,
        size: 0x8000,
    },
    MemoryRegion {
        name: "physical",
        base: 0x00000,
        size: 0x100000,
    },
    MemoryRegion {
        name: "ram",
        base: 0x00000,
        size: 0x100000,
    },
    MemoryRegion {
        name: "tvram",
        base: 0xA0000,
        size: 0x4000,
    },
];

const I386_REGS: &[&str] = &[
    "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi", "eip", "eflags", "cs", "ss", "ds",
    "es", "fs", "gs",
];
const I86_REGS: &[&str] = &[
    "ax", "cx", "dx", "bx", "sp", "bp", "si", "di", "ip", "flags", "cs", "ss", "ds", "es",
];
const DUMP_REGION_NAMES: &[&str] = &["ram", "tvram", "gvram_b", "gvram_r", "gvram_g", "gvram_i"];
const PC98_INPUT_BUTTONS: &[&str] = &[
    "enter",
    "esc",
    "space",
    "up",
    "down",
    "left",
    "right",
    "backspace",
    "tab",
    "del",
    "ins",
    "home",
    "help",
    "stop",
    "copy",
    "shift",
    "ctrl",
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "vf1",
    "vf2",
    "vf3",
    "vf4",
    "vf5",
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "kp0",
    "kp1",
    "kp2",
    "kp3",
    "kp4",
    "kp5",
    "kp6",
    "kp7",
    "kp8",
    "kp9",
    "mouse_left",
    "mouse_right",
    "mouse_middle",
];

#[derive(Debug, Clone, Copy)]
struct MemoryRegion {
    name: &'static str,
    base: u32,
    size: u32,
}

#[derive(Debug, Clone)]
struct SnapshotSpec {
    memory_type: String,
    address: usize,
    length: usize,
}

#[derive(Debug, Clone)]
struct Breakpoint {
    kind: String,
    addr: Option<u64>,
    size: Option<u64>,
    backend: String,
    backend_id: u64,
    condition: Option<String>,
    snapshots: Vec<SnapshotSpec>,
    pause_on_hit: bool,
    register: Option<String>,
    state_key: Option<String>,
    min: Option<u64>,
    max: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("producer operation is busy")]
    Busy,
    #[error("operation cancelled")]
    Cancelled,
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    BadParams(String),
    #[error("{0}")]
    BadState(String),
    #[error("unknown method: {0}")]
    UnknownMethod(String),
    #[error("{0}")]
    Emulator(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
    #[error(transparent)]
    Gdb(#[from] crate::gdb_rsp::GdbError),
}

type BridgeResult<T> = Result<T, BridgeError>;

pub struct Bridge<G> {
    gdb: G,
    env: GdbBridgeEnv,
    frozen: bool,
    tracing: bool,
    trace_path: Option<PathBuf>,
    events: events::PendingEvents,
    bps: BTreeMap<u64, Breakpoint>,
    next_bp: u64,
    input_fields: Option<Vec<String>>,
    pointer_relative: Option<bool>,
    mame_features: Option<std::collections::BTreeSet<String>>,
    /// Set when a pacing transaction could not be verified or restored; the control channel is
    /// then no longer presented as healthy.
    control_fatal: Option<String>,
    request_cancellation: Option<crate::live::link::RequestCancellation>,
    recording: Option<recording::Recorder>,
    recording_progress: crate::live::reconnect::owned::RecordingProgress,
    recording_deadline: Option<std::time::Instant>,
    last_recording: Option<Value>,
    recording_arm_pending: bool,
    owned_control: bool,
    producer_ownership: Option<crate::live::temporal::owner::ProducerOwnership>,
}

impl<G: GdbTransport> Bridge<G> {
    pub fn new(mut gdb: G, env: GdbBridgeEnv) -> Self {
        // `?` reports the most recent stop reason; it does not stop a running target.  Treating a
        // successful reply as a live freeze lets guest time drift between launch and the first
        // operation.  Synchronize the backend with an actual interrupt before advertising frozen.
        let frozen = gdb.send("?").is_ok() && gdb.interrupt().is_ok();
        Self {
            gdb,
            env,
            frozen,
            tracing: false,
            trace_path: None,
            events: events::PendingEvents::default(),
            bps: BTreeMap::new(),
            next_bp: 1,
            input_fields: None,
            pointer_relative: None,
            mame_features: None,
            control_fatal: None,
            request_cancellation: None,
            recording: None,
            recording_progress: Default::default(),
            recording_deadline: None,
            last_recording: None,
            recording_arm_pending: false,
            owned_control: false,
            producer_ownership: None,
        }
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
        let result = match req.method.as_str() {
            "hello" => self.hello(),
            "status" => self.status(),
            "read_memory" => self.read_memory(&req.params),
            "read_memory_batch" => self.read_memory_batch(&req.params),
            "execution_speed" => self.execution_speed(&req.params),
            "find_pattern" => self.find_pattern(&req.params),
            "dump_memory" => self.dump_memory(&req.params),
            "record_window" if self.recording.is_some() => self.record_window(&req.params),
            "abort_recording" if self.recording.is_some() => Ok(json!({"status":"not_active"})),
            "get_rom_info" => self.get_rom_info(),
            "change_media" => self.change_media(&req.params),
            "write_memory" => self.write_memory(&req.params),
            "get_state" => self.get_state(),
            "save_state" => self.save_state(&req.params),
            "load_state" => self.load_state(&req.params),
            "probe" => self.probe(&req.params),
            "poll_events" => self.poll_events(&req.params),
            "set_breakpoint" => self.set_breakpoint(&req.params),
            "clear_breakpoint" => self.clear_breakpoint(&req.params),
            "list_breakpoints" => self.list_breakpoints(),
            "clear_all_breakpoints" => self.clear_all_breakpoints(),
            "screenshot" => self.screenshot(),
            "set_input" => self.set_input(&req.params),
            "press_buttons" => self.press_buttons(&req.params),
            "move_pointer" => self.move_pointer(&req.params),
            "reset" => self.reset(),
            "break_on_reset" => self.break_on_reset(&req.params),
            "step" => self.step(&req.params),
            "step_instructions" => self.step_instructions(&req.params),
            "run_frames" => self.run_frames(&req.params),
            "disassemble" => self.disassemble(&req.params),
            "watch_register" => self.watch_register(&req.params),
            "set_trace" => self.set_trace(&req.params),
            "get_trace" => self.get_trace(&req.params),
            "call_stack" => self.call_stack(),
            "pause" => self.pause(),
            "resume" => self.resume(),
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

    pub fn backend_terminal(&self) -> bool {
        self.gdb.is_terminal() || self.control_fatal.is_some()
    }
}

mod breakpoints;
mod debug_runtime;
mod events;
mod execution;
mod machine;
mod media;
mod observation;
mod owned_frame;
mod recording;
mod service;
mod support;
mod temporal_owner;
use support::*;

#[cfg(test)]
#[path = "pc98_bridge_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pc98_bridge_temporal_tests.rs"]
mod temporal_tests;
