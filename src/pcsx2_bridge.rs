//! PCSX2 PINE ↔ emucap wire-protocol bridge.
//!
//! The supported backend is the pinned PCSX2 fork under `adapters/pcsx2`. Stock PINE provides
//! process discovery and game metadata, while the fork adds terminally acknowledged operations for
//! CPU-thread memory access, pause/resume, frame advance, EE registers, disassembly, and path-based
//! savestates. The host extension also owns frame-counted controller input, synchronous GS capture,
//! debugger stops, call-stack capture, reset, and runtime memory-card transitions.
//! The bridge deliberately refuses a stock or older PINE server instead of advertising weaker
//! timing semantics under the same method names.

mod debug;
mod input;
mod media;
mod memory;
mod observation;
mod owned_frame;
mod temporal_owner;
mod video;

use std::collections::BTreeMap;
use std::io::{Read, Write};
#[cfg(windows)]
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::live::protocol::{ProtocolError, Request, Response, PROTOCOL_VERSION};
use crate::live::temporal::{MAX_SYNC_ADVANCE_COUNT, MAX_SYNC_OPERATION_MS};
use debug::Pcsx2Breakpoint;

const PINE_MAX_REPLY: usize = 450_000;
const PCSX2_EE_RAM_SIZE: u64 = 0x0200_0000;
const MAX_MEMORY_TRANSFER: usize = 0x2_0000;
const MAX_INPUT_FRAMES: u64 = 240;
pub use crate::launch::pcsx2::REQUIRED_HOST_API;

const EE_CLOCK_DOMAIN: &str = "pcsx2.ee_interpreter_cycle_q3";
const EE_CLOCK_UNIT: &str = "one_eighth_ee_scheduler_cycle";

const MSG_VERSION: u8 = 0x08;
const MSG_TITLE: u8 = 0x0b;
const MSG_ID: u8 = 0x0c;
const MSG_UUID: u8 = 0x0d;
const MSG_GAME_VERSION: u8 = 0x0e;
const MSG_STATUS: u8 = 0x0f;

const MSG_EMUCAP_VERSION: u8 = 0x80;
const MSG_EMUCAP_PAUSE: u8 = 0x81;
const MSG_EMUCAP_RESUME: u8 = 0x82;
const MSG_EMUCAP_FRAME_ADVANCE: u8 = 0x83;
const MSG_EMUCAP_EE_STATE: u8 = 0x84;
const MSG_EMUCAP_READ_BYTES: u8 = 0x85;
const MSG_EMUCAP_WRITE_BYTES: u8 = 0x86;
const MSG_EMUCAP_DISASSEMBLE: u8 = 0x87;
const MSG_EMUCAP_SAVE_STATE: u8 = 0x88;
const MSG_EMUCAP_LOAD_STATE: u8 = 0x89;
const MSG_EMUCAP_SET_INPUT: u8 = 0x8a;
const MSG_EMUCAP_INPUT_STATUS: u8 = 0x8b;
const MSG_EMUCAP_PRESS_BUTTONS: u8 = 0x8c;
const MSG_EMUCAP_SCREENSHOT: u8 = 0x8d;
const MSG_EMUCAP_SET_BREAKPOINT: u8 = 0x8e;
const MSG_EMUCAP_CLEAR_BREAKPOINT: u8 = 0x8f;
const MSG_EMUCAP_POLL_EVENTS: u8 = 0x90;
const MSG_EMUCAP_CALL_STACK: u8 = 0x91;
const MSG_EMUCAP_RESET: u8 = 0x92;
const MSG_EMUCAP_MEMORY_CARD_STATUS: u8 = 0x93;
const MSG_EMUCAP_CHANGE_MEMORY_CARD: u8 = 0x94;

const METHODS: &[&str] = &[
    "hello",
    "status",
    "get_rom_info",
    "change_media",
    "read_memory",
    "write_memory",
    "find_pattern",
    "dump_memory",
    "probe",
    "get_state",
    "pause",
    "resume",
    "step",
    "disassemble",
    "save_state",
    "load_state",
    "screenshot",
    "set_input",
    "press_buttons",
    "set_breakpoint",
    "clear_breakpoint",
    "clear_all_breakpoints",
    "list_breakpoints",
    "poll_events",
    "call_stack",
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
    "get_state",
    "disassemble",
    "save_state",
    "screenshot",
    "list_breakpoints",
    "poll_events",
    "call_stack",
    "execution_speed",
];

const ACTIVE_EXCEPTIONS: &[&str] = &[
    "pcsx2.execution.instruction-step-absent",
    "pcsx2.state-save.frozen-only",
    "pcsx2.state-load.frozen-only",
    "pcsx2.input-hold.port-zero-only",
    "pcsx2.input-pulse.constraints",
    "pcsx2.breakpoint.pausing-subset",
    "pcsx2.call-stack.frozen-best-effort",
];

const UNSUPPORTED_METHODS: &[&str] = &[
    "run_frames",
    "watch_register",
    "set_trace",
    "get_trace",
    "break_on_reset",
];

#[derive(Debug, thiserror::Error)]
pub enum Pcsx2BridgeError {
    #[error("producer is busy")]
    Busy,
    #[error("operation cancelled")]
    Cancelled,
    #[error("{0}")]
    BadParams(String),
    #[error("{0}")]
    BadState(String),
    #[error("unknown method: {0}")]
    UnknownMethod(String),
    #[error("unsupported on ps2: {0}")]
    Unsupported(String),
    #[error("{0}")]
    Emulator(String),
    #[error("{0}")]
    Protocol(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

type BridgeResult<T> = Result<T, Pcsx2BridgeError>;

mod elf_entry;
mod marked;
pub(crate) mod recording;
mod sif1;
mod sif_archive;
mod sio2;
mod transport;
pub use transport::{PineSocket, PineTransport};

pub struct Pcsx2Bridge<T> {
    pine: T,
    content: Option<PathBuf>,
    content_sha1: ContentSha1,
    name: Option<String>,
    launch_id: Option<String>,
    memory_card_dir: Option<PathBuf>,
    host_api: u32,
    ee_clock: bool,
    record_identity: Option<recording::Identity>,
    bios_reset: bool,
    secondary: Option<crate::launch::pcsx2::Secondary>,
    recording_secondary: Option<crate::launch::pcsx2::Secondary>,
    elf_entry: Option<elf_entry::Entry>,
    recording_entry: bool,
    first_entry_block: bool,
    recording_boot_path: Option<PathBuf>,
    recording_blocks: Option<u64>,
    sio2: Option<sio2::Recording>,
    issued_mark: bool,
    saved_sha: Option<String>,
    expected_first: Option<(u64, String)>,
    recording_progress: crate::live::reconnect::owned::RecordingProgress,
    last_recording: Option<Value>,
    next_breakpoint_id: u64,
    breakpoints: BTreeMap<u64, Pcsx2Breakpoint>,
    /// Bumped by every request outside the observation set, since those can change memory or the
    /// stop without changing the frame counter.
    boundary_seq: u64,
    control_unverified: bool,
    owned_control: bool,
    request_cancellation: Option<crate::live::link::RequestCancellation>,
    producer_ownership: Option<crate::live::temporal::owner::ProducerOwnership>,
    native_stop_deadline: Option<Instant>,
    io_deadline: Option<Instant>,
    last_native_id: u64,
    last_native_generation: u64,
}

enum ContentSha1 {
    Unavailable,
    Pending(std::thread::JoinHandle<Result<String, String>>),
    Ready(Result<String, String>),
}

impl<T: PineTransport> Pcsx2Bridge<T> {
    pub fn new(pine: T) -> BridgeResult<Self> {
        let content = std::env::var_os("EMUCAP_CONTENT").map(PathBuf::from);
        let data_root = std::env::var_os("EMUCAP_PCSX2_DATAROOT")
            .map(PathBuf::from)
            .ok_or_else(|| {
                Pcsx2BridgeError::BadParams(
                    "EMUCAP_PCSX2_DATAROOT is required by the managed PCSX2 bridge".into(),
                )
            })?;
        if !data_root.is_absolute() {
            return Err(Pcsx2BridgeError::BadParams(
                "EMUCAP_PCSX2_DATAROOT must be absolute".into(),
            ));
        }
        let mut bridge = Self::with_identity_and_memory_cards(
            pine,
            content.clone(),
            std::env::var("EMUCAP_NAME").ok(),
            Some(data_root.join("memcards")),
        )?;
        if let Some(path) = content {
            bridge.content_sha1 = ContentSha1::Pending(std::thread::spawn(move || {
                crate::rom::sha1_of_file(&path).map_err(|error| error.to_string())
            }));
        }
        bridge.record_identity = std::env::var("EMUCAP_PCSX2_RECORDING_IDENTITY")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| {
                Pcsx2BridgeError::BadParams(format!("invalid PCSX2 recording identity: {e}"))
            })?;
        bridge.recording_boot_path = std::env::var_os("EMUCAP_PCSX2_BOOT_PATH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        bridge.launch_id = std::env::var("EMUCAP_LAUNCH_ID").ok();
        if bridge.record_identity.is_some() {
            // PINE starts accepting connections before the VM installs the requested EE engine.
            // The first broker hello fixes the live capability revision for this attachment.
            let end = Instant::now() + Duration::from_secs(10);
            while !bridge.ee_clock {
                if Instant::now() >= end {
                    return Err(Pcsx2BridgeError::BadState(
                        "requested EE interpreter did not become ready".into(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
                bridge.refresh_host_identity()?;
            }
        }
        use crate::launch::pcsx2::Secondary;
        bridge.secondary = match std::env::var("EMUCAP_PCSX2_SECONDARY_RECORDING").as_deref() {
            Ok("iop") => Some(Secondary::Iop),
            Ok("vu0") => Some(Secondary::Vu0),
            Ok("vu1") => Some(Secondary::Vu1),
            Ok("") | Err(_) => None,
            Ok(_) => {
                return Err(Pcsx2BridgeError::BadParams(
                    "unknown secondary processor".into(),
                ))
            }
        };
        if let Some(cpu) = bridge.secondary {
            if bridge.record_identity.is_none()
                || !bridge.ee_clock
                || bridge.launch_id.is_none()
                || bridge.host_api < cpu.api()
                || bridge.record_call(cpu.pine_base(), &[])?.is_none()
            {
                return Err(Pcsx2BridgeError::BadState(
                    "requested secondary interpreter is unavailable".into(),
                ));
            }
        }
        if std::env::var_os("EMUCAP_PCSX2_ELF_ENTRY").is_some_and(|v| !v.is_empty()) {
            bridge.bind_elf_entry()?;
        } else if let Some(path) =
            std::env::var_os("EMUCAP_PCSX2_BIOS_RESET").filter(|v| !v.is_empty())
        {
            bridge.bind_bios_reset(std::path::Path::new(&path))?;
        }
        Ok(bridge)
    }

    pub fn with_identity(
        pine: T,
        content: Option<PathBuf>,
        name: Option<String>,
        _front_key: Option<String>,
    ) -> BridgeResult<Self> {
        Self::with_identity_and_memory_cards(pine, content, name, None)
    }

    fn with_identity_and_memory_cards(
        pine: T,
        content: Option<PathBuf>,
        name: Option<String>,
        memory_card_dir: Option<PathBuf>,
    ) -> BridgeResult<Self> {
        let mut bridge = Self {
            pine,
            content,
            content_sha1: ContentSha1::Unavailable,
            name,
            launch_id: None,
            memory_card_dir,
            host_api: 0,
            ee_clock: false,
            record_identity: None,
            bios_reset: false,
            secondary: None,
            recording_secondary: None,
            elf_entry: None,
            recording_entry: false,
            first_entry_block: false,
            recording_boot_path: None,
            recording_blocks: None,
            sio2: None,
            issued_mark: false,
            saved_sha: None,
            expected_first: None,
            recording_progress: Default::default(),
            last_recording: None,
            next_breakpoint_id: 1,
            breakpoints: BTreeMap::new(),
            boundary_seq: 0,
            control_unverified: false,
            owned_control: false,
            request_cancellation: None,
            producer_ownership: None,
            native_stop_deadline: None,
            io_deadline: None,
            last_native_id: 0,
            last_native_generation: 0,
        };
        bridge.refresh_host_identity()?;
        Ok(bridge)
    }

    fn refresh_host_identity(&mut self) -> BridgeResult<()> {
        let identity = self.command(MSG_EMUCAP_VERSION, &[])?;
        let mut cursor = SliceCursor::new(&identity);
        self.host_api = cursor.u32()?;
        if !crate::launch::pcsx2::supported_api(self.host_api) {
            return Err(Pcsx2BridgeError::Protocol(format!(
                "pcsx2-patch-required: host API {} is incompatible; expected {}",
                self.host_api, REQUIRED_HOST_API
            )));
        }
        self.ee_clock = match cursor.u32()? {
            0 => false,
            1 => true,
            _ => {
                return Err(Pcsx2BridgeError::Protocol(
                    "invalid EE clock capability".into(),
                ))
            }
        };
        if !cursor.is_empty() {
            return Err(Pcsx2BridgeError::Protocol(
                "trailing host identification data".into(),
            ));
        }
        Ok(())
    }

    pub fn backend_terminal(&self) -> bool {
        self.control_unverified || self.pine.is_terminal()
    }

    pub fn handle_request_cancellable(
        &mut self,
        request: Request,
        token: crate::live::link::RequestCancellation,
    ) -> Response {
        self.request_cancellation = Some(token);
        let response = self.handle_request(request);
        self.remember_cancel_deadline();
        self.request_cancellation = None;
        response
    }

    pub fn handle_request(&mut self, request: Request) -> Response {
        let id = request.id;
        if !OBSERVATION_METHODS.contains(&request.method.as_str()) {
            self.boundary_seq += 1;
        }
        let result = if self.backend_terminal() {
            Err(Pcsx2BridgeError::BadState(
                "native control is retired".into(),
            ))
        } else if self
            .request_cancellation
            .as_ref()
            .is_some_and(|t| t.is_cancelled())
        {
            Err(Pcsx2BridgeError::Cancelled)
        } else {
            match request.method.as_str() {
                "hello" => self.hello(),
                "status" => self.status(),
                "save_state_marked" => self.marked_save(&request.params),
                "calibrate_saved_dispatch" => self.marked_calibrate(&request.params),
                "record_window" => self.record_window(&request.params),
                "get_rom_info" => self.get_rom_info(),
                "change_media" => self.change_media(&request.params),
                "read_memory" => self.read_memory(&request.params),
                "write_memory" => self.write_memory(&request.params),
                "find_pattern" => self.find_pattern(&request.params),
                "dump_memory" => self.dump_memory(&request.params),
                "probe" => self.probe(&request.params),
                "get_state" => self.get_state(),
                "pause" => self.pause(),
                "resume" => self.resume(),
                "step" => self.step(&request.params),
                "disassemble" => self.disassemble(&request.params),
                "save_state" => self.save_state(&request.params),
                "load_state" => self.load_state(&request.params),
                "screenshot" => self.screenshot(),
                "set_input" => self.set_input(&request.params),
                "press_buttons" => self.press_buttons(&request.params),
                "set_breakpoint" => self.set_breakpoint(&request.params),
                "clear_breakpoint" => self.clear_breakpoint(&request.params),
                "clear_all_breakpoints" => self.clear_all_breakpoints(),
                "list_breakpoints" => self.list_breakpoints(),
                "poll_events" => self.poll_events(),
                "call_stack" => self.call_stack(),
                "reset" => self.reset(),
                "read_memory_batch" => self.read_memory_batch(&request.params),
                "execution_speed" => self.execution_speed(&request.params),
                other if UNSUPPORTED_METHODS.contains(&other) => {
                    Err(Pcsx2BridgeError::Unsupported(other.into()))
                }
                other => Err(Pcsx2BridgeError::UnknownMethod(other.into())),
            }
        };
        match result {
            Ok(value) => Response {
                id,
                ok: true,
                result: Some(value),
                error: None,
            },
            Err(error) => Response {
                id,
                ok: false,
                result: None,
                error: Some(ProtocolError {
                    kind: error_kind(&error).into(),
                    message: error.to_string(),
                }),
            },
        }
    }

    fn command(&mut self, opcode: u8, params: &[u8]) -> BridgeResult<Vec<u8>> {
        if self.owned_control {
            self.remember_cancel_deadline();
            let scoped = self.io_deadline.is_some()
                || self.native_stop_deadline.is_some()
                || self
                    .producer_ownership
                    .as_ref()
                    .is_some_and(|owner| owner.active_parent_key().is_some());
            if scoped {
                let cap = owned_frame::PINE_EXCHANGE;
                let end = self
                    .native_stop_deadline
                    .unwrap_or_else(|| Instant::now() + cap);
                return self.bounded_command(opcode, params, end, cap);
            }
        }
        let mut request = Vec::with_capacity(params.len() + 1);
        request.push(opcode);
        request.extend_from_slice(params);
        self.pine.transact(&request)
    }

    fn read_u32_command(&mut self, opcode: u8, params: &[u8]) -> BridgeResult<u32> {
        let payload = self.command(opcode, params)?;
        read_u32_exact(&payload)
    }

    fn read_string_command(&mut self, opcode: u8) -> BridgeResult<String> {
        let payload = self.command(opcode, &[])?;
        if payload.len() < 4 {
            return Err(Pcsx2BridgeError::Protocol(
                "PINE string reply is shorter than its length field".into(),
            ));
        }
        let length = u32::from_le_bytes(payload[..4].try_into().expect("four bytes")) as usize;
        if length == 0 || payload.len() != length + 4 {
            return Err(Pcsx2BridgeError::Protocol(format!(
                "PINE string reply length mismatch: field={length}, payload={}",
                payload.len() - 4
            )));
        }
        let bytes = &payload[4..];
        if bytes.last() != Some(&0) {
            return Err(Pcsx2BridgeError::Protocol(
                "PINE string reply is not NUL-terminated".into(),
            ));
        }
        std::str::from_utf8(&bytes[..bytes.len() - 1])
            .map(str::to_owned)
            .map_err(|error| {
                Pcsx2BridgeError::Protocol(format!("PINE string is not UTF-8: {error}"))
            })
    }

    fn add_clock_capability(&self, value: &mut Value) {
        if self.host_api >= 20 && self.secondary == Some(crate::launch::pcsx2::Secondary::Iop) {
            if self.host_api >= 21 {
                value["sif_observation_capability"] = json!({"method":"get_state","field":"sif_dma","format":"pcsx2-sif-duplex-recent-1","capacity":128,"boundary":"parked_cpu_thread"});
            }
            value["sif1_observation_capability"] = json!({"method":"get_state","field":"sif1_dma",
                "format":"pcsx2-sif1-recent-1","capacity":128,"boundary":"parked_cpu_thread"});
        }
        if self.ee_clock {
            value["processor_clock_capability"] = json!({
                "domain": EE_CLOCK_DOMAIN,"unit": EE_CLOCK_UNIT,
                "engine":"ee_interpreter","cycle_rate":0,"boundary":"before_instruction","bulk":"none"
            });
        }
    }

    fn hello(&mut self) -> BridgeResult<Value> {
        self.refresh_host_identity()?;
        let mut value = json!({
            "protocol_version": PROTOCOL_VERSION,
            "system": "ps2",
            "adapter": "pcsx2-rust-pine",
            "backend": "pcsx2-pine-fork",
            "build": crate::build_identity::BUILD_HASH,
            "debugger": true,
            "methods": METHODS,
            "memory_types": ["ee"],
            "state_groups": ["cpu"],
            "cpu_targets": [{
                "id": "main", "aliases": ["ee", "r5900"], "default": true,
                "disassembly_modes": ["auto", "mips"]
            }],
            "media_devices": media::memory_card_devices_json(),
            "breakpoint_kinds": [
                {"kind":"exec", "range_unit":"address", "range_mode":"exact", "memory_type_used":true, "snapshot":false},
                {"kind":"read", "range_unit":"address", "range_mode":"inclusive", "memory_type_used":true, "snapshot":false},
                {"kind":"write", "range_unit":"address", "range_mode":"inclusive", "memory_type_used":true, "snapshot":false},
            ],
            "input_buttons": pcsx2_input_buttons_json(),
            "pcsx2_host_api": self.host_api,
            "contracts": crate::contracts::advertisement_value(ACTIVE_EXCEPTIONS),
            "execution_limits": {
                "max_sync_advance_count": MAX_SYNC_ADVANCE_COUNT,
                "max_sync_operation_ms": MAX_SYNC_OPERATION_MS,
                "input_pulse_max_frames": MAX_INPUT_FRAMES,
            },
            "capability_notes": capability_notes(),
            "memory_batch_capability": Self::memory_batch_capability(),
            "execution_speed_capability": Self::execution_speed_capability(),
        });
        self.add_clock_capability(&mut value);
        self.advertise_recording(&mut value, true)?;
        let object = value.as_object_mut().expect("hello object");
        if let Some(name) = &self.name {
            object.insert("name".into(), json!(name));
        }
        if let Some(launch_id) = &self.launch_id {
            object.insert("launch_id".into(), json!(launch_id));
        }
        if let Some(content) = &self.content {
            object.insert("content".into(), json!(content.display().to_string()));
        }
        Ok(value)
    }

    fn status(&mut self) -> BridgeResult<Value> {
        self.refresh_host_identity()?;
        let state = self.emulator_state()?;
        let version = self.read_string_command(MSG_VERSION)?;
        let input_override = self.input_override_info()?;
        let media = self.memory_card_status()?;
        let pacing = self.native_pacing()?;
        let mut value = json!({
            "connected": true,
            "system": "ps2",
            "adapter": "pcsx2-rust-pine",
            "backend": "pcsx2-pine-fork",
            "debugger": true,
            "state": state,
            "methods": METHODS,
            "memory_types": ["ee"],
            "state_groups": ["cpu"],
            "cpu_targets": [{
                "id": "main", "aliases": ["ee", "r5900"], "default": true,
                "disassembly_modes": ["auto", "mips"]
            }],
            "media_devices": media::memory_card_devices_json(),
            "mounted_media": media.mounted_media_json(self.memory_card_dir.as_deref())?,
            "media_activity": media.activity_json(),
            "input_buttons": pcsx2_input_buttons_json(),
            "input_override": input_override,
            "frame": pacing.frame,
            "execution_speed": pacing.public(),
            "pcsx2_host_api": self.host_api,
            "pcsx2_version": version,
            "contracts": crate::contracts::advertisement_value(ACTIVE_EXCEPTIONS),
            "execution_limits": {
                "max_sync_advance_count": MAX_SYNC_ADVANCE_COUNT,
                "max_sync_operation_ms": MAX_SYNC_OPERATION_MS,
                "input_pulse_max_frames": MAX_INPUT_FRAMES,
            },
            "capability_notes": capability_notes(),
        });
        self.add_clock_capability(&mut value);
        self.advertise_recording(&mut value, false)?;
        Ok(value)
    }

    fn emulator_state(&mut self) -> BridgeResult<&'static str> {
        match self.read_u32_command(MSG_STATUS, &[])? {
            0 => Ok("running"),
            1 => Ok("frozen"),
            2 => Ok("shutdown"),
            value => Err(Pcsx2BridgeError::Protocol(format!(
                "unknown PCSX2 state value: {value}"
            ))),
        }
    }

    fn get_rom_info(&mut self) -> BridgeResult<Value> {
        let title = self.read_string_command(MSG_TITLE)?;
        let serial = self.read_string_command(MSG_ID)?;
        let crc = self.read_string_command(MSG_UUID)?;
        let game_version = self.read_string_command(MSG_GAME_VERSION)?;
        let (content_sha1, hash_status, hash_error) = self.poll_content_sha1();
        Ok(json!({
            "system": "ps2",
            "title": title,
            "serial": serial,
            "disc_crc": crc,
            "game_version": game_version,
            "path": self.content.as_deref().map(|path| path.display().to_string()),
            "sha1": content_sha1,
            "rom_sha1": content_sha1,
            "hash_status": hash_status,
            "hash_error": hash_error,
        }))
    }

    fn poll_content_sha1(&mut self) -> (Option<String>, &'static str, Option<String>) {
        let finished = matches!(
            &self.content_sha1,
            ContentSha1::Pending(handle) if handle.is_finished()
        );
        if finished {
            let pending = std::mem::replace(&mut self.content_sha1, ContentSha1::Unavailable);
            if let ContentSha1::Pending(handle) = pending {
                self.content_sha1 = ContentSha1::Ready(
                    handle
                        .join()
                        .unwrap_or_else(|_| Err("content hash worker panicked".into())),
                );
            }
        }
        match &self.content_sha1 {
            ContentSha1::Unavailable => (None, "unavailable", None),
            ContentSha1::Pending(_) => (None, "pending", None),
            ContentSha1::Ready(Ok(hash)) => (Some(hash.clone()), "ready", None),
            ContentSha1::Ready(Err(error)) => (None, "error", Some(error.clone())),
        }
    }

    fn read_memory(&mut self, params: &Value) -> BridgeResult<Value> {
        let address = routed_ee_address(params, required_num(params, "length")?)?;
        let length = required_num(params, "length")? as usize;
        if length > MAX_MEMORY_TRANSFER {
            return Err(Pcsx2BridgeError::BadParams(format!(
                "read length {length:#x} exceeds {MAX_MEMORY_TRANSFER:#x}; split the request"
            )));
        }
        let mut body = Vec::with_capacity(8);
        body.extend_from_slice(&address.to_le_bytes());
        body.extend_from_slice(&(length as u32).to_le_bytes());
        let payload = self.command(MSG_EMUCAP_READ_BYTES, &body)?;
        if payload.len() != length {
            return Err(Pcsx2BridgeError::Protocol(format!(
                "PCSX2 returned {} bytes for a {length}-byte read",
                payload.len()
            )));
        }
        Ok(json!({ "hex": hex::encode(payload) }))
    }

    fn write_memory(&mut self, params: &Value) -> BridgeResult<Value> {
        let raw = required_str(params, "hex")?;
        if raw.len() % 2 != 0 {
            return Err(Pcsx2BridgeError::BadParams(
                "hex must have even length".into(),
            ));
        }
        let bytes = hex::decode(raw)
            .map_err(|_| Pcsx2BridgeError::BadParams("hex decode failed".into()))?;
        if bytes.len() > MAX_MEMORY_TRANSFER {
            return Err(Pcsx2BridgeError::BadParams(format!(
                "write length {:#x} exceeds {MAX_MEMORY_TRANSFER:#x}; split the request",
                bytes.len()
            )));
        }
        let address = routed_ee_address(params, bytes.len() as u64)?;
        let mut body = Vec::with_capacity(8 + bytes.len());
        body.extend_from_slice(&address.to_le_bytes());
        body.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(&bytes);
        let written = self.read_u32_command(MSG_EMUCAP_WRITE_BYTES, &body)? as usize;
        if written != bytes.len() {
            return Err(Pcsx2BridgeError::Protocol(format!(
                "PCSX2 acknowledged {written} bytes for a {}-byte write",
                bytes.len()
            )));
        }
        Ok(json!({ "written": written }))
    }

    fn pause(&mut self) -> BridgeResult<Value> {
        if self.owned_control {
            let deadline = self
                .native_stop_deadline
                .unwrap_or_else(|| Instant::now() + owned_frame::STOP_BUDGET);
            self.verify_owned_pause(deadline)?;
            return Ok(json!({"state":"frozen","status":"completed"}));
        }
        self.command(MSG_EMUCAP_PAUSE, &[])?;
        Ok(json!({ "state": "frozen", "status": "completed" }))
    }

    fn resume(&mut self) -> BridgeResult<Value> {
        self.command(MSG_EMUCAP_RESUME, &[])?;
        Ok(json!({ "state": "running", "status": "completed" }))
    }

    fn step(&mut self, params: &Value) -> BridgeResult<Value> {
        match params.get("unit").and_then(Value::as_str) {
            None | Some("frames") => {}
            Some(unit) => {
                return Err(Pcsx2BridgeError::Unsupported(format!(
                    "PCSX2 currently supports only step unit `frames`, got `{unit}`"
                )))
            }
        }
        let count = optional_num(params, "count")?
            .or(optional_num(params, "n")?)
            .or(optional_num(params, "frames")?)
            .unwrap_or(1);
        if !(1..=MAX_SYNC_ADVANCE_COUNT).contains(&count) {
            return Err(Pcsx2BridgeError::BadParams(format!(
                "frame step count must be in 1..={MAX_SYNC_ADVANCE_COUNT}, got {count}"
            )));
        }
        if self.owned_control {
            return self.owned_frame_step(count);
        }
        self.require_frozen("step")?;
        let mut request = vec![MSG_EMUCAP_FRAME_ADVANCE];
        request.extend_from_slice(&(count as u32).to_le_bytes());
        // The reconnect server emits working responses while the native operation owns execution.
        // Leave cleanup margin above the host's 250s budget, below the outer 300s deadline.
        let payload = self.pine.transact_with_timeout(
            &request,
            Duration::from_millis(MAX_SYNC_OPERATION_MS + 10_000),
        )?;
        if payload.len() != 8 {
            return Err(Pcsx2BridgeError::Protocol(
                "invalid frame advance reply length".into(),
            ));
        }
        let advanced = u32::from_le_bytes(payload[..4].try_into().unwrap()) as u64;
        let reason = u32::from_le_bytes(payload[4..].try_into().unwrap());
        if advanced > count || reason > 2 || (reason == 0) != (advanced == count) {
            return Err(Pcsx2BridgeError::Protocol(
                "inconsistent frame advance outcome".into(),
            ));
        }
        Ok(json!({
            "advanced": advanced,
            "requested": count,
            "unit": "frames",
            "state": "frozen",
            "status": if reason == 0 { "completed" } else { "interrupted" },
            "reason": match reason { 0 => "requested_count", 1 => "external_pause_or_debugger_stop", _ => "host_deadline" },
        }))
    }

    fn add_ee_clock(
        &self,
        value: &mut Value,
        pc: u64,
        cursor: &mut SliceCursor<'_>,
    ) -> BridgeResult<()> {
        let epoch = cursor.u64()?;
        let tick = cursor.u64()?;
        if epoch != 0 {
            value["processor_observation"] = json!({
                "cpu":"main","pc":pc,"boundary":"before_instruction",
                "runtime_generation":self.launch_id,"clock_epoch":epoch,
                "clock":{"domain": EE_CLOCK_DOMAIN,
                    "unit": EE_CLOCK_UNIT,"valid":true,"value":tick}
            });
        } else if tick != 0 {
            return Err(Pcsx2BridgeError::Protocol(
                "EE tick without a valid stop epoch".into(),
            ));
        }
        Ok(())
    }

    fn get_state(&mut self) -> BridgeResult<Value> {
        let payload = self.command(MSG_EMUCAP_EE_STATE, &[])?;
        const EXPECTED: usize = 4 + (32 * 8) + 8 + 8 + 16;
        if payload.len() != EXPECTED {
            return Err(Pcsx2BridgeError::Protocol(format!(
                "EE state reply is {} bytes, expected {EXPECTED}",
                payload.len()
            )));
        }
        let mut cursor = SliceCursor::new(&payload);
        let pc = cursor.u32()? as u64;
        let names = [
            "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5",
            "t6", "t7", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1",
            "gp", "sp", "fp", "ra",
        ];
        let mut state = serde_json::Map::new();
        state.insert("cpu.pc".into(), json!(pc));
        for name in names {
            state.insert(format!("cpu.{name}"), json!(cursor.u64()?));
        }
        state.insert("cpu.hi".into(), json!(cursor.u64()?));
        state.insert("cpu.lo".into(), json!(cursor.u64()?));
        let mut result = json!({ "cpu": "ee", "state": Value::Object(state) });
        self.add_ee_clock(&mut result, pc, &mut cursor)?;
        if self.host_api >= 20 && self.secondary == Some(crate::launch::pcsx2::Secondary::Iop) {
            if self.host_api >= 21 {
                let bus = self.command(0xc4, &[])?;
                if bus != [0; 4] {
                    result["sif_dma"] = sif1::duplex(&bus)?;
                }
            }
            let raw = self.command(0xc3, &[])?;
            if raw != [0; 4] {
                result["sif1_dma"] = sif1::decode(&raw)?;
            }
        }
        Ok(result)
    }

    fn disassemble(&mut self, params: &Value) -> BridgeResult<Value> {
        let address = required_num_alias(params, &["address", "start"])?;
        let address = u32::try_from(address).map_err(|_| {
            Pcsx2BridgeError::BadParams("disassemble address exceeds the EE address width".into())
        })?;
        if address % 4 != 0 {
            return Err(Pcsx2BridgeError::BadParams(
                "disassemble address must be four-byte aligned".into(),
            ));
        }
        let count = optional_num(params, "count")?.unwrap_or(8);
        if !(1..=256).contains(&count) {
            return Err(Pcsx2BridgeError::BadParams(format!(
                "disassemble count must be in 1..=256, got {count}"
            )));
        }
        let mut body = Vec::with_capacity(8);
        body.extend_from_slice(&address.to_le_bytes());
        body.extend_from_slice(&(count as u32).to_le_bytes());
        let payload = self.command(MSG_EMUCAP_DISASSEMBLE, &body)?;
        let mut cursor = SliceCursor::new(&payload);
        let returned = cursor.u32()? as usize;
        if returned > count as usize {
            return Err(Pcsx2BridgeError::Protocol(format!(
                "PCSX2 returned {returned} instructions for requested count {count}"
            )));
        }
        let mut instructions = Vec::with_capacity(returned);
        for _ in 0..returned {
            let addr = cursor.u32()?;
            let encoding = cursor.u32()?;
            let text_len = cursor.u32()? as usize;
            let text = std::str::from_utf8(cursor.bytes(text_len)?)
                .map_err(|error| {
                    Pcsx2BridgeError::Protocol(format!("disassembly text is not UTF-8: {error}"))
                })?
                .to_owned();
            instructions.push(json!({
                "addr": addr,
                "bytes": hex::encode(encoding.to_le_bytes()),
                "text": text,
            }));
        }
        if !cursor.is_empty() {
            return Err(Pcsx2BridgeError::Protocol(
                "disassembly reply has trailing bytes".into(),
            ));
        }
        Ok(json!({ "cpu": "ee", "instructions": instructions }))
    }

    fn save_state(&mut self, params: &Value) -> BridgeResult<Value> {
        self.path_state_command(MSG_EMUCAP_SAVE_STATE, params)?;
        Ok(
            json!({ "saved": required_str(params, "path")?, "state": "frozen", "status": "completed" }),
        )
    }

    fn load_state(&mut self, params: &Value) -> BridgeResult<Value> {
        self.path_state_command(MSG_EMUCAP_LOAD_STATE, params)?;
        Ok(
            json!({ "loaded": required_str(params, "path")?, "state": "frozen", "status": "completed" }),
        )
    }

    /// Restore one frozen base state, advance an exact bounded frame count, and read memory before
    /// any other client action can interleave. This is a transaction-level composition of the
    /// already native load/step/read operations; no new emulator hook is needed.
    fn probe(&mut self, params: &Value) -> BridgeResult<Value> {
        let state = required_str(params, "state")?;
        let frames = optional_num(params, "frame")?
            .or(optional_num(params, "frames")?)
            .unwrap_or(0);
        if frames > MAX_SYNC_ADVANCE_COUNT {
            return Err(Pcsx2BridgeError::BadParams(format!(
                "probe frame count must be in 0..={MAX_SYNC_ADVANCE_COUNT}, got {frames}"
            )));
        }
        let length = required_num(params, "length")?;
        if length == 0 || length > MAX_MEMORY_TRANSFER as u64 {
            return Err(Pcsx2BridgeError::BadParams(format!(
                "probe read length must be in 1..={MAX_MEMORY_TRANSFER:#x}, got {length:#x}"
            )));
        }
        routed_ee_address(params, length)?;
        validate_state_path(state)?;

        // Probe owns its entry transition: callers may invoke it while the guest is running, while
        // the load/step/read portion still executes at one frozen boundary in this bridge request.
        self.pause()?;
        self.load_state(&json!({"path":state}))?;
        let advance = if frames == 0 {
            json!({"advanced":0, "unit":"frames", "state":"frozen", "status":"completed"})
        } else {
            self.step(&json!({"count":frames, "unit":"frames"}))?
        };
        if advance["status"] != "completed" {
            return Ok(
                json!({"frame": frames, "completed_frames": advance["advanced"],
                "state": "frozen", "status": "interrupted", "advance": advance}),
            );
        }
        let memory = self.read_memory(params)?;
        Ok(json!({
            "status": advance["status"].as_str().unwrap_or("completed"),
            "requested_frames": frames,
            "completed_frames": advance["advanced"].as_u64().unwrap_or(0),
            "state": "frozen",
            "hex": memory["hex"],
        }))
    }

    fn path_state_command(&mut self, opcode: u8, params: &Value) -> BridgeResult<()> {
        let raw = required_str(params, "path")?;
        validate_state_path(raw)?;
        let path = Path::new(raw);
        let raw = path.to_str().expect("validated UTF-8 state path");
        let mut body = Vec::with_capacity(4 + raw.len());
        body.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        body.extend_from_slice(raw.as_bytes());
        self.require_frozen(if opcode == MSG_EMUCAP_SAVE_STATE {
            "save_state"
        } else {
            "load_state"
        })?;
        self.command(opcode, &body)?;
        Ok(())
    }

    fn require_frozen(&mut self, method: &str) -> BridgeResult<()> {
        let state = self.emulator_state()?;
        if state != "frozen" {
            return Err(Pcsx2BridgeError::BadState(format!(
                "{method} requires frozen state, got {state}"
            )));
        }
        Ok(())
    }
}

fn validate_state_path(raw: &str) -> BridgeResult<()> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(Pcsx2BridgeError::BadParams(
            "savestate path must be absolute".into(),
        ));
    }
    let raw = path
        .to_str()
        .ok_or_else(|| Pcsx2BridgeError::BadParams("savestate path must be valid UTF-8".into()))?;
    if raw.is_empty() || raw.len() > 4096 {
        return Err(Pcsx2BridgeError::BadParams(
            "savestate path length must be in 1..=4096 bytes".into(),
        ));
    }
    Ok(())
}

fn capability_notes() -> Value {
    json!({
        "backend": "pcsx2-pine-fork",
        "rust_bridge": true,
        "implemented_methods": METHODS,
        "cpu": ["ee"],
        "step_units": ["frames"],
        "frame_step": true,
        "state_restore": true,
        "disassemble": true,
        "breakpoints": true,
        "input": true,
        "screenshot": true,
        "call_stack": true,
        "media_change": true,
    })
}

fn pcsx2_input_buttons_json() -> Value {
    json!({
        "system": "ps2",
        "buttons": input::PCSX2_INPUT_BUTTONS,
        "implemented": true,
        "notes": "Controller port 0. set_input replaces the digital-button override and an empty list restores native input. press_buttons applies all requested buttons in one emulator-frame window and releases them before its terminal response.",
    })
}

fn error_kind(error: &Pcsx2BridgeError) -> &'static str {
    match error {
        Pcsx2BridgeError::Busy => "busy",
        Pcsx2BridgeError::Cancelled => "cancelled",
        Pcsx2BridgeError::BadParams(_) => "bad_params",
        Pcsx2BridgeError::BadState(_) => "bad_state",
        Pcsx2BridgeError::UnknownMethod(_) => "unknown_method",
        Pcsx2BridgeError::Unsupported(_) => "unsupported",
        Pcsx2BridgeError::Emulator(_) => "emulator_error",
        Pcsx2BridgeError::Protocol(_) | Pcsx2BridgeError::Io(_) | Pcsx2BridgeError::Json(_) => {
            "bridge_error"
        }
    }
}

#[path = "pcsx2_params.rs"]
mod pcsx2_params;
use pcsx2_params::{
    optional_num, read_u32_exact, required_num, required_num_alias, required_str, routed_ee_address,
};

struct SliceCursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> SliceCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn bytes(&mut self, length: usize) -> BridgeResult<&'a [u8]> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or_else(|| Pcsx2BridgeError::Protocol("reply cursor overflow".into()))?;
        let value = self.bytes.get(self.offset..end).ok_or_else(|| {
            Pcsx2BridgeError::Protocol("reply ended before the announced field length".into())
        })?;
        self.offset = end;
        Ok(value)
    }

    fn u32(&mut self) -> BridgeResult<u32> {
        Ok(u32::from_le_bytes(
            self.bytes(4)?.try_into().expect("four bytes"),
        ))
    }

    fn i32(&mut self) -> BridgeResult<i32> {
        Ok(i32::from_le_bytes(
            self.bytes(4)?.try_into().expect("four bytes"),
        ))
    }

    fn u64(&mut self) -> BridgeResult<u64> {
        Ok(u64::from_le_bytes(
            self.bytes(8)?.try_into().expect("eight bytes"),
        ))
    }

    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

#[cfg(test)]
#[path = "pcsx2_bridge_tests.rs"]
mod tests;
