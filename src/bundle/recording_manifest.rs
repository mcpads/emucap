use serde::{Deserialize, Serialize};

pub const RECORDING_FORMAT_VERSION: u32 = 2;
pub const MAX_EVENT_FILTER_TERMS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingManifest {
    pub format_version: u32,
    pub capture_id: String,
    pub capture_kind: CaptureKind,
    pub created_at_unix_ms: u64,
    pub request_digest_sha256: String,
    pub runtime: RuntimeIdentity,
    pub request: RecordingRequest,
    pub scope: EffectiveScope,
    pub terminal: TerminalFacts,
    pub counters: RecordingCounters,
    pub loss: LossFacts,
    pub cleanup: CleanupFacts,
    pub members: Vec<MemberDescriptor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureKind {
    RecordWindow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeIdentity {
    pub system: String,
    pub adapter_id: String,
    pub server_build: String,
    pub adapter_build: String,
    pub emulator_id: String,
    pub emulator_build: String,
    pub emulator_upstream_revision: String,
    pub emulator_patchset_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_manifest_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_rom_regions_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_components_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_profile: Option<ExecutionProfileIdentity>,
    /// Cartridge battery file declared at launch and placed before the first load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_sha256: Option<String>,
    pub launch_id: String,
    pub capability_revision: String,
    pub content: ContentIdentity,
}

impl RuntimeIdentity {
    pub(crate) fn can_restore_into(&self, live: &Self) -> bool {
        self.system == live.system
        && self.adapter_id == live.adapter_id
        && self.adapter_build == live.adapter_build
        && self.emulator_id == live.emulator_id
        && self.emulator_build == live.emulator_build
        && self.emulator_upstream_revision == live.emulator_upstream_revision
        && self.emulator_patchset_sha256 == live.emulator_patchset_sha256
        && self.firmware_manifest_sha256 == live.firmware_manifest_sha256
        && self.loaded_rom_regions_sha256 == live.loaded_rom_regions_sha256
        && self.runtime_components_sha256 == live.runtime_components_sha256
        // Older snapshot receipts have no profile field. Their original launch must still match.
        && (self.execution_profile.is_none() || self.execution_profile == live.execution_profile)
        && self.battery_sha256 == live.battery_sha256
        && self.launch_id == live.launch_id
        && self.content == live.content
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExecutionProfileIdentity {
    pub id: String,
    pub conditions_sha256: String,
}

/// Bytes of a cartridge battery file supplied to a launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatteryIdentity {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentIdentity {
    pub sha1: Option<String>,
    pub sha256: Option<String>,
    pub bytes: u64,
    pub path_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingRequest {
    pub frames: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub warmup_frames: u64,
    pub event_classes: Vec<EventClassIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_filters: Vec<EventClassFilter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_arming: Vec<EventClassArming>,
    pub limits: RecordingLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_movie: Option<InputMovieIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_replay: Option<ControllerPollReplay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_state: Option<StateSnapshotReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_start: Option<super::save_start::SaveStart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_on: Option<EventStopCondition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_on: Option<EventStartCondition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial_snapshots: Vec<InitialSnapshotRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminal_snapshots: Vec<TerminalSnapshotRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_state: Option<TerminalStateRequest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum PollReplayFormat {
    #[serde(rename = "msx_psg_poll_replay_v1")]
    MsxPsgV1,
    #[serde(rename = "nds_key_read_replay_v1")]
    NdsKeyV1,
    #[serde(rename = "nes_port0_poll_replay_v1")]
    NesPort0V1,
    #[serde(rename = "gb_p1_poll_replay_v1")]
    GbP1V1,
    #[serde(rename = "sms_z80_port_read_replay_v1")]
    SmsPortV1,
    #[serde(rename = "gba_keyinput_poll_replay_v1")]
    GbaKeyinputV1,
    #[serde(rename = "snes_port0_poll_replay_v1")]
    SnesPort0V1,
    #[serde(rename = "n64_port0_poll_replay_v1")]
    N64Port0V1,
    #[serde(rename = "md_port0_poll_replay_v1")]
    MdPort0V1,
    #[serde(rename = "pce_port0_poll_replay_v1")]
    PcePort0V1,
    #[serde(rename = "wswan_keypad_latch_replay_v1")]
    WsKeypadV1,
    #[serde(rename = "psp_controller_replay_v1")]
    PspControllerV1,
    #[serde(rename = "xbox_xid_port0_replay_v1")]
    XboxXidV1,
    #[serde(rename = "gc_si_pad0_replay_v1")]
    GcSiPad0V1,
    #[serde(rename = "np2kai_opna_joy1_replay_v1")]
    Np2kaiOpnaV1,
    #[serde(rename = "pcsx2_sio2_pad0_replay_v1")]
    Pcsx2Sio2V1,
    #[serde(rename = "dreamcast_maple_pad0_replay_v1")]
    DreamcastMapleV1,
    #[serde(rename = "wii_acl_remote1_replay_v1")]
    WiiAclRemote1V1,
    #[serde(rename = "neogeo_controller_poll_replay_v1")]
    NeoGeoControllerV1,
    #[serde(rename = "pcfx_pad0_transfer_replay_v1")]
    PcfxPadTransferV1,
    #[serde(rename = "ngp_controller_port_replay_v1")]
    NgpControllerPortV1,
    #[serde(rename = "saturn_intback_pad0_replay_v1")]
    SaturnIntbackV1,
    #[serde(rename = "psx_direct_pad_replay_v1")]
    PsxDirectPadV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControllerPollReplay {
    pub format: PollReplayFormat,
    #[schemars(length(max = 1024))]
    pub entries: Vec<ControllerPollWord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControllerPollWord {
    /// XID report bytes 4..20: eight analog buttons followed by four signed little-endian stick axes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xid_controls: Option<[u8; 16]>,
    /// SNES reads use 0x4016. N64 Joybus controller reads use 1.
    pub selector: u16,
    /// SNES accepts 12 controller bits. N64 accepts four little-endian PIF bytes with bits 14 and 15 clear.
    pub controller_word: u32,
}

pub(crate) fn ws_keypad_word_valid(selector: u16, word: u32) -> bool {
    let mask = if selector & 3 != 0 {
        15
    } else if selector & 4 != 0 {
        14
    } else {
        0
    };
    selector <= 15 && word & !mask == u32::from(selector) << 4
}

pub type SnesPollReplay = ControllerPollReplay;
pub type SnesPollWord = ControllerPollWord;

impl ControllerPollReplay {
    pub fn valid(&self) -> bool {
        self.entries.len() <= 1024
            && (self.format == PollReplayFormat::XboxXidV1
                || self.entries.iter().all(|r| r.xid_controls.is_none()))
            && self.entries.iter().all(|row| match self.format {
                PollReplayFormat::XboxXidV1 => super::xbox_xid::report(row).is_some(),
                PollReplayFormat::NdsKeyV1 => {
                    super::nds_key_input::selector_parts(row.selector, row.controller_word)
                        .is_some()
                }
                PollReplayFormat::MsxPsgV1 => row.selector < 2 && row.controller_word <= 63,
                PollReplayFormat::NesPort0V1 => {
                    row.selector == 0x4016 && row.controller_word <= 0xff
                }
                PollReplayFormat::SmsPortV1 => {
                    row.controller_word <= 255
                        && (row.selector == 0
                            || (row.selector <= 255 && row.selector & 0xc1 == 0xc0))
                }
                PollReplayFormat::GbP1V1 => {
                    row.controller_word <= 0xff
                        && u32::from(row.selector) == (0xff00 | (row.controller_word & 0x30))
                }
                PollReplayFormat::GbaKeyinputV1 => {
                    matches!(row.selector, 0x130 | 0x131) && row.controller_word <= 0xff
                }
                PollReplayFormat::SnesPort0V1 => {
                    row.selector == 0x4016 && row.controller_word <= 0x0fff
                }
                PollReplayFormat::WsKeypadV1 => {
                    ws_keypad_word_valid(row.selector, row.controller_word)
                }
                PollReplayFormat::Pcsx2Sio2V1 => row.selector == 0 && row.controller_word <= 0xffff,
                PollReplayFormat::Np2kaiOpnaV1 => {
                    row.selector == 0 && row.controller_word & !super::np2kai_opna::DIGITAL == 0
                }
                PollReplayFormat::DreamcastMapleV1 => {
                    row.selector == 0 && row.controller_word & !super::dc_maple::DIGITAL == 0
                }
                PollReplayFormat::WiiAclRemote1V1 => {
                    u8::try_from(row.selector)
                        .ok()
                        .and_then(super::wii_acl_queue::report_data_bytes)
                        .is_some()
                        && row.controller_word & !super::wii_acl::DIGITAL == 0
                }
                PollReplayFormat::GcSiPad0V1 => {
                    row.selector <= 1 && row.controller_word & !super::gc_si::DIGITAL == 0
                }
                PollReplayFormat::NeoGeoControllerV1 => {
                    super::neogeo_controller::word_valid(row.selector, row.controller_word)
                }
                PollReplayFormat::PspControllerV1 => {
                    row.selector <= 1 && row.controller_word & !super::psp_controller::MASK == 0
                }
                PollReplayFormat::NgpControllerPortV1 => {
                    row.selector == 0xb0 && row.controller_word <= 127
                }
                PollReplayFormat::PcfxPadTransferV1 => {
                    super::pcfx_pad::word_valid(u32::from(row.selector), row.controller_word)
                }
                PollReplayFormat::SaturnIntbackV1 => {
                    super::saturn_pad::word_valid(u32::from(row.selector), row.controller_word)
                }
                PollReplayFormat::PsxDirectPadV1 => {
                    row.selector == 0x42
                        && row.controller_word <= 0xffff
                        && row.controller_word & 6 == 6
                }
                PollReplayFormat::PcePort0V1 => row.selector <= 3 && row.controller_word <= 255,
                PollReplayFormat::MdPort0V1 => {
                    matches!(row.selector, 0..=11 | 16..=17) && row.controller_word <= 0x0fff
                }
                PollReplayFormat::N64Port0V1 => {
                    row.selector == 1 && row.controller_word & 0xc000 == 0
                }
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventClassFilter {
    pub event_class: String,
    pub terms: Vec<EventFilterTerm>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventFilterTerm {
    U64Range {
        path: String,
        start: u64,
        length: u64,
    },
}

impl EventFilterTerm {
    pub fn path(&self) -> &str {
        match self {
            Self::U64Range { path, .. } => path,
        }
    }
}

impl RecordingRequest {
    pub(crate) fn state_member(&self) -> Option<StateArtifactIdentity> {
        self.initial_state
            .as_ref()
            .map(|r| r.snapshot.clone())
            .or_else(|| self.save_start.as_ref().map(|s| s.identity()))
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventClassArming {
    pub id: String,
    pub scope: EventArmingScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventArmingScope {
    Transaction,
    Observation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalSnapshotRequest {
    pub label: String,
    pub memory_type: String,
    pub address: u64,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialSnapshotRequest {
    pub label: String,
    pub memory_type: String,
    pub address: u64,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalStateRequest {
    pub profile: String,
    pub contract_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputMovieIdentity {
    pub format: String,
    pub port: u64,
    pub frames: u64,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateArtifactIdentity {
    pub format: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateSnapshotReceipt {
    pub snapshot_id: String,
    pub snapshot: StateArtifactIdentity,
    pub source: RuntimeIdentity,
    pub frozen: StateSnapshotFrozenFacts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateSnapshotFrozenFacts {
    pub state: FinalExecutionState,
    pub frame: u64,
    pub boundary: StateSnapshotBoundary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateSnapshotBoundary {
    FrameBoundary,
    InstructionBoundary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventStopCondition {
    pub event_class: String,
    pub occurrence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventStartCondition {
    pub event_class: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventClassIdentity {
    pub id: String,
    pub contract_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingLimits {
    pub max_frames: u64,
    pub max_events: u64,
    pub max_bytes: u64,
    pub max_line_bytes: u64,
    pub max_host_ms: u64,
    pub progress_interval_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveScope {
    pub origin: RecordingOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub f_origin: Option<u64>,
    pub f_start: u64,
    pub f_end: u64,
    pub clock_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_order: Option<EventOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_start: Option<ObservationStartFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationStartFacts {
    pub sequence: u64,
    pub event_class: String,
    pub contract_sha256: String,
    pub frame: u64,
    pub clock_domain: String,
    pub clock_tick: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventOrder {
    GuestEmission,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingOrigin {
    ExternalSaveAlignment,
    NextFrameBoundary,
    NextVerticalInterrupt,
    LaunchFirstInstruction,
    ResetRelease,
    StateLoad,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalFacts {
    pub operation_outcome: OperationOutcome,
    pub execution_outcome: ExecutionOutcome,
    pub integrity: Integrity,
    pub publication: PublicationOutcome,
    pub final_execution_state: FinalExecutionState,
    pub final_frame: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_event: Option<EventStopFacts>,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_classes: Vec<EventClassTerminalFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventClassTerminalFacts {
    pub id: String,
    pub armed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armed_interval: Option<FrameInterval>,
    pub observed: u64,
    pub dropped: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameInterval {
    pub f_start: u64,
    pub f_end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventStopFacts {
    pub sequence: u64,
    pub event_class: String,
    pub clock_domain: String,
    pub clock_tick: u64,
    pub frame: u64,
    pub occurrence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationOutcome {
    Completed,
    Interrupted,
    Aborted,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOutcome {
    TargetReached,
    EventStop,
    EmulatorExited,
    GenerationChanged,
    AdapterError,
    LossDetected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    Complete,
    Lossy,
    Unverifiable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationOutcome {
    Published,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalExecutionState {
    Frozen,
    Terminated,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingCounters {
    pub frames: u64,
    pub events: u64,
    pub bytes: u64,
    pub dropped: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LossFacts {
    pub dropped: u64,
    pub truncated: bool,
    pub first_sequence_gap: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupFacts {
    pub hooks: CleanupState,
    pub transient_input: CleanupState,
    pub sink: CleanupState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupState {
    Released,
    NotAcquired,
    GenerationTerminated,
    Unverifiable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberDescriptor {
    pub role: MemberRole,
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub records: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberRole {
    Events,
    InputMovie,
    InitialState,
    InitialSnapshot,
    TerminalSnapshot,
    TerminalState,
}
