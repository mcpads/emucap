use super::*;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LaunchPlanArgs {
    /// ROM, disc, or disk path to launch. Omit when unknown and use the returned
    /// system identifiers and required_user_input fields.
    #[serde(default)]
    pub(crate) content_path: Option<String>,
    /// Explicit system identifier. Provide it for ambiguous media such as CUE,
    /// CHD, or BIN. Use bootstrap(include=["systems"]) for the full catalog.
    #[serde(default)]
    pub(crate) system: Option<String>,
    /// PC-98 execution backend. Omit for the MAME debugger backend; select
    /// np2kai explicitly for HDI compatibility when launch_plan recommends it.
    #[serde(default)]
    pub(crate) pc98_backend: Option<Pc98BackendArgs>,
    /// Exact server-produced review value for files named indirectly by a
    /// descriptor. Echo the value returned by launch_plan; do not construct it.
    #[serde(default)]
    pub(crate) indirect_media_approval: Option<emucap::content_identity::IndirectMediaApproval>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LaunchArgs {
    /// Required ROM, disc, or disk path. launch performs execution, not planning.
    pub(crate) content_path: String,
    /// Optional second disc or disk for titles that must boot with two media
    /// mounted concurrently. Currently used by PC-98 two-drive titles; other
    /// adapters ignore it.
    #[serde(default)]
    pub(crate) content_path2: Option<String>,
    /// Standalone QCOW2 image containing a sealed Xbox VBlank snapshot. Requires instruction_recording.
    #[serde(default)]
    pub(crate) xbox_snapshot_hdd: Option<String>,
    /// Explicit system identifier. Provide it when media type is ambiguous.
    #[serde(default)]
    pub(crate) system: Option<String>,
    /// PC-98 execution backend. Omit for MAME. NP2kai is an explicit
    /// compatibility choice and is never selected automatically.
    #[serde(default)]
    pub(crate) pc98_backend: Option<Pc98BackendArgs>,
    /// Exact server-produced review value for files named indirectly by a
    /// descriptor. Obtain it from launch_plan before launching composite media.
    #[serde(default)]
    pub(crate) indirect_media_approval: Option<emucap::content_identity::IndirectMediaApproval>,
    /// Optional connection name exposed as `status.emulator_identity.name`.
    #[serde(default)]
    pub(crate) name: Option<String>,
    /// Show an isolated window when supported. Mesen defaults to visible.
    /// Set false for headless Mesen. Other adapters default to false or ignore this field.
    #[serde(default)]
    pub(crate) display: Option<bool>,
    /// Enable audio output independently of display. Default: false.
    /// launch_plan.sound_contract reports support for the selected adapter.
    #[serde(default)]
    pub(crate) sound: Option<bool>,
    /// Optional emulated sound board for PC-98. This is independent of host
    /// audio output: set `sound:true` as well to hear the selected board.
    /// Omit this field to keep the C-bus sound slot empty.
    #[serde(default)]
    pub(crate) pc98_sound_board: Option<Pc98SoundBoardArgs>,
    /// Return only after the adapter is connected at a guest-time-closed frozen
    /// entry boundary. Default: false. Unsupported adapters reject true before
    /// spawning a process.
    #[serde(default)]
    pub(crate) start_frozen: bool,
    /// Optional execution conditions selected before launch. `repeatable`
    /// implies start_frozen on supported NES, SNES, GB/GBC, Game Gear/Master System, Mega Drive, headless PSP and NP2kai PC-98 generations.
    /// `pcsx2_bios_reset` parks before EE ordinal zero at the BIOS reset vector (hidden, start_frozen=true).
    /// `pcsx2_elf_entry` parks the EE interpreter before the first direct ELF dispatch (hidden, start_frozen=true).
    /// `instruction_recording` selects the fixed-boot-RTC Dreamcast profile, headless GC/Wii interpreter capture or hidden macOS Xbox TCG capture (start_frozen=true).
    #[serde(default)]
    pub(crate) execution_profile: Option<LaunchExecutionProfileArgs>,
    /// Absolute cartridge battery file below `EMUCAP_MEMORY_IMPORT_ROOT` to place before the first
    /// load. Its size and SHA-256 are recorded as a launch condition. launch_plan.battery_contract
    /// reports support; unsupported selections reject it before spawning a process.
    #[serde(default)]
    pub(crate) battery_path: Option<String>,
    /// Explicitly replace a live process recorded by the current capsule. The
    /// launcher terminates only a generation whose PID and process-start identity
    /// both match; unverifiable ownership is rejected.
    #[serde(default)]
    pub(crate) replace: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pc98SoundBoardArgs {
    Pc9801_26,
    Pc9801_86,
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pc98BackendArgs {
    Mame,
    Np2kai,
}

impl Pc98SoundBoardArgs {
    pub(crate) fn mame_slot(self) -> &'static str {
        match self {
            Self::Pc9801_26 => "pc9801_26",
            Self::Pc9801_86 => "pc9801_86",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "LaunchExecutionProfileV2")]
pub(crate) enum LaunchExecutionProfileArgs {
    Repeatable,
    InstructionRecording,
    FlycastAicaInterpreter,
    /// Fresh fixed-RTC Dreamcast ARM7 interpreter, single neutral pad and no VMU.
    FlycastAicaRepeatable,
    Pcsx2ElfEntry,
    Pcsx2BiosReset,
    /// Both interpreters active. IOP dispatch at ordinary VSync boundaries.
    Pcsx2IopInterpreter,
    /// Interpret VU0 microprograms and capture paired instructions at VSync.
    Pcsx2Vu0Micro,
    Pcsx2Vu1Micro,
    /// Direct NDS entry with a fixed RTC origin driven by the restored scheduler.
    /// Requires a hidden launch with start_frozen=true.
    NdsFixedRtc,
    RspLle,
    RspLleRepeatable,
    /// Record R4300 dispatch at vertical interrupts, including intervals with no rendered output.
    RspLleViRepeatable,
    RspLleViJointRepeatable,
}
