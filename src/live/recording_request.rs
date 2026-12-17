mod filters;
use filters::validate_event_filters;

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::link::{EmulatorIdentity, MemoryRegion};
use super::recording::RecordingError;
use super::recording_capability::{RecordingCapability, RecordingCapabilityOrigin};
use super::recording_input::{
    acquire_recording_movie, acquire_recording_movie_from_file, AcquiredRecordingMovie,
};
use super::recording_state::AcquiredRecordingState;
use super::runtime::CurrentManifest;
use crate::bundle::recording_manifest::{
    EventArmingScope, EventClassArming, EventClassFilter, EventStartCondition, EventStopCondition,
    InitialSnapshotRequest, RecordingOrigin, RecordingRequest, RuntimeIdentity,
    TerminalSnapshotRequest, TerminalStateRequest,
};

const DEFAULT_RECORDING_HOST_MS_MIN: u64 = 30_000;
const DEFAULT_RECORDING_HOST_MS_PER_FRAME: u64 = 50;

pub(super) fn default_recording_host_ms(advertised_max: u64, frames: u64) -> u64 {
    frames
        .saturating_mul(DEFAULT_RECORDING_HOST_MS_PER_FRAME)
        .max(DEFAULT_RECORDING_HOST_MS_MIN)
        .min(advertised_max)
}

#[derive(Debug, Clone)]
pub struct RecordWindowRequest {
    pub output_root: PathBuf,
    pub frames: u64,
    pub warmup_frames: u64,
    pub event_classes: Vec<String>,
    pub event_filters: Vec<EventClassFilter>,
    pub event_arming_overrides: Vec<EventClassArming>,
    pub origin: Option<RecordingOrigin>,
    pub input_path: Option<PathBuf>,
    pub poll_replay: Option<crate::bundle::recording_manifest::ControllerPollReplay>,
    pub initial_state: Option<RecordingStateInput>,
    pub save_start: Option<crate::bundle::save_start::SaveStartInput>,
    pub stop_on: Option<EventStopCondition>,
    pub start_on: Option<EventStartCondition>,
    pub initial_snapshots: Vec<InitialSnapshotRequest>,
    pub terminal_snapshots: Vec<TerminalSnapshotRequest>,
    pub terminal_state_profile: Option<String>,
    pub require_repeatable: bool,
    pub limits: Option<RequestedRecordingLimits>,
}

#[derive(Debug, Clone)]
pub struct RecordingStateInput {
    pub snapshot_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestedRecordingLimits {
    pub max_events: Option<u64>,
    pub max_bytes: Option<u64>,
    pub max_host_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
struct RequestDigest<'a> {
    output_root: &'a str,
    origin: RecordingOrigin,
    request: &'a RecordingRequest,
}

#[derive(Debug)]
pub(super) struct EffectiveRequest {
    pub(super) request: RecordingRequest,
    pub(super) origin: RecordingOrigin,
    pub(super) movie: Option<AcquiredRecordingMovie>,
    pub(super) external_bytes: Option<Vec<u8>>,
    pub(super) state: Option<AcquiredRecordingState>,
}

impl EffectiveRequest {
    pub(super) fn validate_event_classes(
        &self,
        runtime: &RuntimeIdentity,
    ) -> Result<(), RecordingError> {
        for validate in [
            crate::bundle::psp_controller::validate_request,
            crate::bundle::psp_launch_module::validate_request,
            crate::bundle::np2kai_opna::validate_request,
            crate::bundle::pcsx2_sio2::validate_request,
            crate::bundle::xbox_xid::validate_request,
            crate::bundle::dc_maple::validate_request,
            crate::bundle::gc_si::validate_request,
            crate::bundle::neogeo_controller::validate_request,
            crate::bundle::psx_exception::validate_request,
            crate::bundle::psx_serial::validate_request,
            crate::bundle::pcfx_pad::validate_request,
            crate::bundle::saturn_sound::validate_request,
            crate::bundle::saturn_pad::validate_request,
            crate::bundle::saturn_shared_interval::validate_request,
            crate::bundle::gba_irq::validate_request,
            crate::bundle::wswan_sound_dma::validate_request,
            crate::bundle::ngp_input::validate_request,
            crate::bundle::nds_dma::validate_request,
            crate::bundle::pce_irq::validate_request,
            crate::bundle::md_irq::validate_request,
        ] {
            validate(runtime, &self.request, self.origin)
                .map_err(|error| RecordingError::Invalid(error.to_string()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn effective_request(
    capability: &RecordingCapability,
    methods: &[String],
    memory_regions: &[MemoryRegion],
    request: &RecordWindowRequest,
    acquired_state: Option<AcquiredRecordingState>,
) -> Result<EffectiveRequest, RecordingError> {
    effective_request_with_import_files(
        capability,
        methods,
        memory_regions,
        request,
        acquired_state,
        None,
        None,
    )
}

pub(super) fn effective_request_with_import_files(
    capability: &RecordingCapability,
    methods: &[String],
    memory_regions: &[MemoryRegion],
    request: &RecordWindowRequest,
    acquired_state: Option<AcquiredRecordingState>,
    input_file: Option<&File>,
    save_start_file: Option<&File>,
) -> Result<EffectiveRequest, RecordingError> {
    let total_frames = request
        .warmup_frames
        .checked_add(request.frames)
        .ok_or_else(|| RecordingError::Invalid("recording frame count overflow".into()))?;
    if request.frames == 0 || total_frames > capability.limits.max_frames {
        return Err(RecordingError::Invalid(format!(
            "warmup_frames + frames must be in 1..={}",
            capability.limits.max_frames
        )));
    }
    let origin = request.origin.unwrap_or(RecordingOrigin::NextFrameBoundary);
    if origin == RecordingOrigin::StateLoad
        && (request.warmup_frames > 0
            || request.start_on.is_some()
            || !request.initial_snapshots.is_empty())
    {
        return Err(RecordingError::Invalid(
            "state_load currently starts at its advertised frame alignment and cannot be combined with warmup_frames, start_on, or initial_snapshots".into(),
        ));
    }
    if request.warmup_frames > 0 {
        let warmup = capability.warmup.as_ref().ok_or_else(|| {
            RecordingError::Unavailable(
                "the current runtime does not advertise recording warmup".into(),
            )
        })?;
        if request.warmup_frames > warmup.max_frames {
            return Err(RecordingError::Invalid(format!(
                "warmup_frames exceeds {}",
                warmup.max_frames
            )));
        }
    }
    let capability_origin = match origin {
        RecordingOrigin::ExternalSaveAlignment => RecordingCapabilityOrigin::ExternalSaveAlignment,
        RecordingOrigin::NextVerticalInterrupt => RecordingCapabilityOrigin::NextVerticalInterrupt,
        RecordingOrigin::NextFrameBoundary => RecordingCapabilityOrigin::NextFrameBoundary,
        RecordingOrigin::LaunchFirstInstruction => {
            RecordingCapabilityOrigin::LaunchFirstInstruction
        }
        RecordingOrigin::ResetRelease => RecordingCapabilityOrigin::ResetRelease,
        RecordingOrigin::StateLoad => RecordingCapabilityOrigin::StateLoad,
    };
    if let Some(plan) = &request.poll_replay {
        let required = match plan.format {
            crate::bundle::recording_manifest::PollReplayFormat::NdsKeyV1 => {
                crate::bundle::nds_key_input::CLASSES
            }
            crate::bundle::recording_manifest::PollReplayFormat::MsxPsgV1 => {
                crate::bundle::msx_psg::CLASSES
            }
            crate::bundle::recording_manifest::PollReplayFormat::NesPort0V1 => [
                "frame_boundary",
                "frame_completed",
                "nes_rp2a03_dispatch",
                "nes_save_instruction_fence",
                "nes_controller_latch_with_cpu",
                "nes_controller_latch_fence",
            ],
            crate::bundle::recording_manifest::PollReplayFormat::SmsPortV1 => {
                let gg = request
                    .event_classes
                    .iter()
                    .any(|id| id == "gg_controller_read_with_cpu");
                [
                    "frame_boundary",
                    "frame_completed",
                    "sms_z80_dispatch",
                    "sms_save_instruction_fence",
                    if gg {
                        "gg_controller_read_with_cpu"
                    } else {
                        "sms_controller_read_with_cpu"
                    },
                    if gg {
                        "gg_controller_read_fence"
                    } else {
                        "sms_controller_read_fence"
                    },
                ]
            }
            crate::bundle::recording_manifest::PollReplayFormat::GbP1V1 => [
                "frame_boundary",
                "frame_completed",
                "gb_sm83_dispatch",
                "gb_save_instruction_fence",
                "gb_p1_read_with_cpu",
                "gb_p1_read_fence",
            ],
            crate::bundle::recording_manifest::PollReplayFormat::GbaKeyinputV1 => [
                "frame_boundary",
                "frame_completed",
                "gba_arm7tdmi_dispatch",
                "gba_save_instruction_fence",
                "gba_keyinput_read_with_cpu",
                "gba_keyinput_read_fence",
            ],
            crate::bundle::recording_manifest::PollReplayFormat::SnesPort0V1 => [
                "frame_boundary",
                "frame_completed",
                "snes_cpu_dispatch",
                "snes_instruction_counter_fence",
                "snes_controller_poll_with_cpu",
                "snes_controller_poll_fence",
            ],
            crate::bundle::recording_manifest::PollReplayFormat::Pcsx2Sio2V1 => {
                crate::bundle::pcsx2_sio2::classes(origin == RecordingOrigin::ExternalSaveAlignment)
            }
            crate::bundle::recording_manifest::PollReplayFormat::Np2kaiOpnaV1 => {
                crate::bundle::np2kai_opna::classes(
                    origin == RecordingOrigin::ExternalSaveAlignment,
                )
            }
            crate::bundle::recording_manifest::PollReplayFormat::DreamcastMapleV1 => {
                crate::bundle::dc_maple::classes(origin == RecordingOrigin::ExternalSaveAlignment)
            }
            crate::bundle::recording_manifest::PollReplayFormat::WiiAclRemote1V1 => {
                crate::bundle::wii_acl::classes(origin == RecordingOrigin::ExternalSaveAlignment)
            }
            crate::bundle::recording_manifest::PollReplayFormat::XboxXidV1 => {
                crate::bundle::xbox_xid::classes(origin == RecordingOrigin::ExternalSaveAlignment)
            }
            crate::bundle::recording_manifest::PollReplayFormat::GcSiPad0V1 => {
                crate::bundle::gc_si::classes(origin == RecordingOrigin::ExternalSaveAlignment)
            }
            crate::bundle::recording_manifest::PollReplayFormat::NeoGeoControllerV1 => {
                crate::bundle::neogeo_controller::classes(
                    origin == RecordingOrigin::ExternalSaveAlignment,
                )
            }
            crate::bundle::recording_manifest::PollReplayFormat::PspControllerV1 => {
                crate::bundle::psp_controller::classes(
                    origin == RecordingOrigin::ExternalSaveAlignment,
                )
            }
            crate::bundle::recording_manifest::PollReplayFormat::NgpControllerPortV1 => {
                crate::bundle::ngp_port::classes(origin == RecordingOrigin::ExternalSaveAlignment)
            }
            crate::bundle::recording_manifest::PollReplayFormat::PcfxPadTransferV1 => {
                crate::bundle::pcfx_pad::classes(origin == RecordingOrigin::ExternalSaveAlignment)
            }
            crate::bundle::recording_manifest::PollReplayFormat::SaturnIntbackV1 => {
                crate::bundle::saturn_pad::classes(origin == RecordingOrigin::ExternalSaveAlignment)
            }
            crate::bundle::recording_manifest::PollReplayFormat::PsxDirectPadV1 => [
                "frame_boundary",
                "frame_completed",
                "psx_cpu_instruction",
                if origin == RecordingOrigin::ExternalSaveAlignment {
                    crate::bundle::psx_save_boundary::FENCE
                } else {
                    "psx_instruction_fence"
                },
                "psx_direct_pad_byte",
                "psx_direct_pad_fence",
            ],
            crate::bundle::recording_manifest::PollReplayFormat::WsKeypadV1 => [
                "frame_boundary",
                "frame_completed",
                "wswan_cartridge_instruction",
                if origin == RecordingOrigin::ExternalSaveAlignment {
                    crate::bundle::wswan_save_boundary::FENCE
                } else {
                    "wswan_cartridge_instruction_fence"
                },
                "wswan_keypad_latch_with_cpu",
                "wswan_keypad_latch_fence",
            ],
            crate::bundle::recording_manifest::PollReplayFormat::PcePort0V1 => [
                "frame_boundary",
                "frame_completed",
                "pce_cpu_instruction",
                if origin == RecordingOrigin::ExternalSaveAlignment {
                    "pce_save_instruction_fence"
                } else {
                    "pce_instruction_fence"
                },
                "pce_controller_poll_with_cpu",
                "pce_controller_poll_fence",
            ],
            crate::bundle::recording_manifest::PollReplayFormat::MdPort0V1 => [
                "frame_boundary",
                "frame_completed",
                "md_cpu_instruction",
                if origin == RecordingOrigin::ExternalSaveAlignment {
                    "md_save_instruction_fence"
                } else {
                    "md_instruction_fence"
                },
                "md_port0_transaction",
                "md_port0_transaction_fence",
            ],
            crate::bundle::recording_manifest::PollReplayFormat::N64Port0V1 => [
                "frame_boundary",
                "frame_completed",
                "n64_r4300_instruction",
                "n64_r4300_instruction_fence",
                "n64_joybus_response",
                "n64_joybus_fence",
            ],
        };
        let supported_origin = if capability.poll_replay_origins.is_empty() {
            origin == RecordingOrigin::ResetRelease
        } else {
            capability.poll_replay_origins.contains(&capability_origin)
        };
        if capability.poll_replay != Some(plan.format)
            || !plan.valid()
            || !supported_origin
            || request.input_path.is_some()
            || request.warmup_frames != 0
            || request.start_on.is_some()
            || request.stop_on.is_some()
            || !request.event_filters.is_empty()
            || request.event_classes.iter().any(|id| {
                !required.contains(&id.as_str())
                    && !(matches!(
                        plan.format,
                        crate::bundle::recording_manifest::PollReplayFormat::SnesPort0V1
                            | crate::bundle::recording_manifest::PollReplayFormat::GbaKeyinputV1
                            | crate::bundle::recording_manifest::PollReplayFormat::SmsPortV1
                            | crate::bundle::recording_manifest::PollReplayFormat::GbP1V1
                    ) && id == "mesen_controller_poll_context")
            })
            || !required
                .iter()
                .all(|id| request.event_classes.iter().any(|s| s == id))
        {
            return Err(RecordingError::Invalid("poll_replay needs the advertised joint recording start and at most 1024 valid controller words".into()));
        }
    }
    if request.require_repeatable
        && capability
            .repeatability
            .as_ref()
            .is_none_or(|repeatability| !repeatability.origins.contains(&capability_origin))
    {
        return Err(RecordingError::Unavailable(format!(
            "the current runtime does not advertise repeatable recording for origin {origin:?}"
        )));
    }
    if request.require_repeatable
        && capability
            .repeatability
            .as_ref()
            .is_some_and(|repeatability| repeatability.requires_input_movie)
        && request.input_path.is_none()
        && request.poll_replay.is_none()
    {
        return Err(RecordingError::Invalid(
            "the selected repeatable profile requires an explicit input movie; use an all-empty movie when no buttons should be pressed".into(),
        ));
    }
    if !capability.origins.contains(&capability_origin) {
        return Err(RecordingError::Unavailable(format!(
            "the current runtime does not advertise origin {origin:?}"
        )));
    }
    let state = match (origin, request.initial_state.as_ref(), acquired_state) {
        (RecordingOrigin::StateLoad, Some(input), Some(state)) => {
            let state_load = capability.state_load.as_ref().ok_or_else(|| {
                RecordingError::Unavailable(
                    "the current runtime does not advertise state-backed recording".into(),
                )
            })?;
            if state_load.requires_input_movie && request.input_path.is_none() {
                return Err(RecordingError::Invalid(
                    "state-backed recording requires an explicit input movie; use an all-empty movie when no buttons should be pressed".into(),
                ));
            }
            if input.snapshot_id != state.receipt.snapshot_id {
                return Err(RecordingError::Invalid(
                    "resolved snapshot does not match initial_state.snapshot_id".into(),
                ));
            }
            Some(state)
        }
        (RecordingOrigin::StateLoad, None, _) => {
            return Err(RecordingError::Invalid(
                "state_load origin requires initial_state".into(),
            ));
        }
        (RecordingOrigin::StateLoad, Some(_), None) => {
            return Err(RecordingError::Unavailable(
                "producer-managed initial state was not resolved".into(),
            ));
        }
        (_, Some(_), _) => {
            return Err(RecordingError::Invalid(
                "initial_state requires the state_load origin".into(),
            ));
        }
        (_, None, Some(_)) => {
            return Err(RecordingError::Invalid(
                "unexpected resolved state without initial_state".into(),
            ));
        }
        (_, None, None) => None,
    };
    let event_classes = capability.identities(&request.event_classes)?;
    let vi = origin == RecordingOrigin::NextVerticalInterrupt;
    let has_vi_fence = event_classes.iter().any(|c| {
        matches!(
            c.id.as_str(),
            "n64_r4300_vi_fence" | "n64_rsp_r4300_vi_fence"
        )
    });
    if vi != has_vi_fence
        || (vi
            && (!super::recording_limits::vertical_interrupt_classes(
                event_classes.iter().map(|c| c.id.as_str()),
            ) || !request.event_filters.is_empty()
                || request.start_on.is_some()
                || request.stop_on.is_some()
                || request.warmup_frames != 0))
    {
        return Err(RecordingError::Invalid(
            "next_vertical_interrupt requires the complete native VI fence and one R4300 instruction stream".into(),
        ));
    }

    let event_filters = validate_event_filters(capability, &event_classes, &request.event_filters)?;
    validate_start_request(capability, &event_classes, request)?;
    validate_initial_snapshot_request(capability, memory_regions, request)?;
    let event_arming = resolve_event_arming(capability, &event_classes, request)?;
    validate_terminal_snapshot_request(capability, methods, memory_regions, request)?;
    let terminal_state = validate_terminal_state_request(capability, methods, request)?;
    if !event_classes
        .iter()
        .any(|identity| identity.id == "frame_boundary")
    {
        return Err(RecordingError::Invalid(
            "frame_boundary must be selected for a recording window".into(),
        ));
    }
    if let Some(stop_on) = &request.stop_on {
        if stop_on.occurrence == 0 {
            return Err(RecordingError::Invalid(
                "stop_on.occurrence must be positive".into(),
            ));
        }
        let event = capability
            .event_classes
            .iter()
            .find(|event| event.id == stop_on.event_class)
            .ok_or_else(|| {
                RecordingError::Unavailable(format!(
                    "stop event class {} is not advertised",
                    stop_on.event_class
                ))
            })?;
        if !event.stoppable
            || !event_classes
                .iter()
                .any(|identity| identity.id == stop_on.event_class)
        {
            return Err(RecordingError::Invalid(
                "stop event class must be selected, exact, and stoppable".into(),
            ));
        }
        if stop_on.event_class == "frame_completed" && stop_on.occurrence > request.frames {
            return Err(RecordingError::Invalid(
                "frame_completed occurrence cannot exceed the frame bound".into(),
            ));
        }
    }
    let mut limits = capability.limits.clone();
    let (event_bound, byte_bound) = super::recording_capability::recording_stream_bounds(
        event_classes.iter().map(|class| class.id.as_str()),
    );
    limits.max_events = limits.max_events.min(event_bound);
    limits.max_bytes = limits.max_bytes.min(byte_bound);
    if request
        .limits
        .as_ref()
        .and_then(|limits| limits.max_host_ms)
        .is_none()
    {
        // Host time bounds cleanup only; it never schedules guest input or progress.
        limits.max_host_ms = default_recording_host_ms(limits.max_host_ms, total_frames);
    }
    if let Some(requested) = &request.limits {
        narrow_limit("max_events", &mut limits.max_events, requested.max_events)?;
        narrow_limit("max_bytes", &mut limits.max_bytes, requested.max_bytes)?;
        narrow_limit(
            "max_host_ms",
            &mut limits.max_host_ms,
            requested.max_host_ms,
        )?;
    }
    let required_events = event_classes
        .iter()
        .filter(|identity| matches!(identity.id.as_str(), "frame_boundary" | "frame_completed"))
        .try_fold(0_u64, |total, identity| {
            let class_frames = event_arming
                .iter()
                .find(|arming| arming.id == identity.id)
                .map_or(request.frames, |arming| match arming.scope {
                    EventArmingScope::Transaction => total_frames,
                    EventArmingScope::Observation => request.frames,
                });
            total.checked_add(class_frames)
        })
        .ok_or_else(|| RecordingError::Invalid("required event count overflow".into()))?;
    if limits.max_events < required_events || limits.max_bytes < limits.max_line_bytes {
        return Err(RecordingError::Invalid(
            "requested limits cannot contain the required frame stream".into(),
        ));
    }
    if limits.max_host_ms <= limits.progress_interval_ms {
        return Err(RecordingError::Invalid(format!(
            "max_host_ms must exceed the adapter progress interval of {} ms",
            limits.progress_interval_ms
        )));
    }
    limits.max_frames = total_frames;
    let movie = match &request.input_path {
        Some(path) => {
            let capability = capability.input_movie.as_ref().ok_or_else(|| {
                RecordingError::Unavailable(
                    "the current runtime does not advertise input movies".into(),
                )
            })?;
            if total_frames > capability.max_frames {
                return Err(RecordingError::Invalid(format!(
                    "input movie frame count exceeds {}",
                    capability.max_frames
                )));
            }
            Some(match input_file {
                Some(file) => acquire_recording_movie_from_file(file, total_frames, capability)?,
                None => acquire_recording_movie(path, total_frames, capability)?,
            })
        }
        None if input_file.is_none() => None,
        None => {
            return Err(RecordingError::Invalid(
                "an opened input movie requires input_path metadata".into(),
            ))
        }
    };
    if (origin == RecordingOrigin::ExternalSaveAlignment) != request.save_start.is_some() {
        return Err(RecordingError::Invalid(
            "external_save_alignment requires a save_start declaration".into(),
        ));
    }
    let external_bytes = if let Some(start) = &request.save_start {
        let selected = |id| event_classes.iter().any(|c| c.id == id);
        use crate::bundle::save_start::InstructionBoundary;
        let complete_profile = match &start.declaration.alignment {
            InstructionBoundary::Rp2a03(_) => {
                crate::bundle::nes_save_boundary::input_profile(
                    &event_classes,
                    movie.is_some(),
                    request.poll_replay.as_ref(),
                ) && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Sms(a) => {
                crate::bundle::sms_save_boundary::input_profile(
                    &event_classes,
                    movie.is_some(),
                    request.poll_replay.as_ref(),
                    &a.saved_z80.model,
                ) && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Sm83(_) => {
                crate::bundle::gb_save_boundary::input_profile(
                    &event_classes,
                    movie.is_some(),
                    request.poll_replay.as_ref(),
                ) && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Arm7(_) => {
                crate::bundle::gba_save_boundary::input_profile(
                    &event_classes,
                    movie.is_some(),
                    request.poll_replay.as_ref(),
                ) && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Nds(_) => {
                crate::bundle::nds_save_boundary::profile(&event_classes)
                    && request.input_path.is_none()
                    && crate::bundle::nds_key_input::valid_plan(
                        request.poll_replay.as_ref(),
                        selected(crate::bundle::nds_key_input::READ),
                    )
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Z80(_) => {
                crate::bundle::msx_save_boundary::profile(
                    &event_classes,
                    request.poll_replay.as_ref(),
                ) && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Saturn(_) => {
                ((crate::bundle::saturn_save_boundary::profile(&event_classes)
                    && request.poll_replay.is_none())
                    || (crate::bundle::saturn_pad::profile(&event_classes, true)
                        && crate::bundle::saturn_pad::valid_input(request.poll_replay.as_ref())))
                    && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Pcfx(_) => {
                ((crate::bundle::pcfx_save_boundary::profile(&event_classes)
                    && request.poll_replay.is_none())
                    || (crate::bundle::pcfx_pad::profile(&event_classes, true)
                        && crate::bundle::pcfx_pad::valid_input(request.poll_replay.as_ref())))
                    && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::R3000(_) => {
                crate::bundle::psx_serial::saved_profile(&event_classes)
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Tlcs(_) => {
                ((crate::bundle::ngp_input::saved_profile(&event_classes)
                    && request.input_path.is_some()
                    && request.poll_replay.is_none())
                    || (crate::bundle::ngp_port::profile(&event_classes, true)
                        && request.input_path.is_none()
                        && crate::bundle::ngp_port::valid_plan(request.poll_replay.as_ref())))
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::V30(_) => {
                crate::bundle::wswan_save_boundary::input_profile(
                    &event_classes,
                    request.input_path.is_some(),
                    request.poll_replay.as_ref(),
                ) && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::HuC6280(_) => {
                crate::bundle::pce_save_boundary::input_profile(
                    &event_classes,
                    request.input_path.is_some(),
                    request.poll_replay.as_ref(),
                ) && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::M68k(_) => {
                crate::bundle::md_save_boundary::input_profile(
                    &event_classes,
                    request.input_path.is_some(),
                    request.poll_replay.as_ref(),
                ) && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Np2kaiIa32(_) => {
                crate::bundle::np2kai_opna::saved_profile(
                    &event_classes,
                    request.poll_replay.as_ref(),
                ) && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::FlycastSh4(_) => {
                crate::bundle::dc_maple::saved_profile(&event_classes, request.poll_replay.as_ref())
                    && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Xbox(_) => {
                crate::bundle::xbox_xid::saved_profile(&event_classes, request.poll_replay.as_ref())
                    && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Ps2Ee(_) => {
                crate::bundle::pcsx2_sio2::saved_profile(
                    &event_classes,
                    request.poll_replay.as_ref(),
                ) && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::DolphinPpc(b) => {
                let valid = crate::bundle::gc_si::saved_profile(
                    &event_classes,
                    request.poll_replay.as_ref(),
                ) || (b.wii_acl_queue.is_some()
                    && crate::bundle::wii_acl::saved_profile(
                        &event_classes,
                        request.poll_replay.as_ref(),
                    ));
                valid
                    && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::NeoM68k(_) => {
                crate::bundle::neogeo_controller::saved_profile(
                    &event_classes,
                    request.poll_replay.as_ref(),
                ) && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Allegrex(_) => {
                crate::bundle::psp_controller::saved_profile(
                    &event_classes,
                    request.poll_replay.as_ref(),
                ) && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::R4300(_) => {
                (event_classes.len() == 4
                    || (event_classes.len() == 6
                        && capability.poll_replay
                            == Some(
                                crate::bundle::recording_manifest::PollReplayFormat::N64Port0V1,
                            )
                        && selected("n64_joybus_response")
                        && selected("n64_joybus_fence")))
                    && [
                        "frame_boundary",
                        "frame_completed",
                        "n64_r4300_instruction",
                        "n64_r4300_instruction_fence",
                    ]
                    .into_iter()
                    .all(selected)
                    && request.input_path.is_none()
                    && request.event_filters.is_empty()
                    && request.event_arming_overrides.is_empty()
            }
            InstructionBoundary::Snes(_) => {
                (request.input_path.is_some() || request.poll_replay.is_some())
                    && selected("snes_cpu_dispatch")
                    && (selected("snes_instruction_fence")
                        || selected("snes_instruction_counter_fence"))
            }
        };
        if request.start_on.is_some()
            || request.stop_on.is_some()
            || request.warmup_frames != 0
            || !complete_profile
        {
            return Err(RecordingError::Invalid("external save alignment requires its complete fenced instruction profile and supported input".into()));
        }
        let acquired = match save_start_file {
            Some(file) => start.acquire_from_file(file),
            None => start.acquire(),
        };
        Some(acquired.map_err(|e| RecordingError::Invalid(e.to_string()))?)
    } else if save_start_file.is_none() {
        None
    } else {
        return Err(RecordingError::Invalid(
            "an opened external save requires save_start metadata".into(),
        ));
    };
    Ok(EffectiveRequest {
        request: RecordingRequest {
            frames: request.frames,
            warmup_frames: request.warmup_frames,
            event_classes,
            event_filters,
            event_arming,
            limits,
            poll_replay: request.poll_replay.clone(),
            input_movie: movie.as_ref().map(|movie| movie.identity.clone()),
            initial_state: state.as_ref().map(|state| state.receipt.clone()),
            save_start: request.save_start.as_ref().map(|s| s.declaration.clone()),
            stop_on: request.stop_on.clone(),
            start_on: request.start_on.clone(),
            initial_snapshots: request.initial_snapshots.clone(),
            terminal_snapshots: request.terminal_snapshots.clone(),
            terminal_state,
        },
        origin,
        movie,
        external_bytes,
        state,
    })
}

#[path = "recording_arming.rs"]
mod recording_arming;
use recording_arming::{resolve_event_arming, validate_start_request};

fn validate_initial_snapshot_request(
    capability: &RecordingCapability,
    memory_regions: &[MemoryRegion],
    request: &RecordWindowRequest,
) -> Result<(), RecordingError> {
    if request.initial_snapshots.is_empty() {
        return Ok(());
    }
    let bounds = capability.initial_snapshots.as_ref().ok_or_else(|| {
        RecordingError::Unavailable(
            "the current runtime does not advertise event-aligned initial snapshots".into(),
        )
    })?;
    validate_snapshot_ranges(
        "initial snapshot",
        &request.initial_snapshots,
        memory_regions,
        &bounds.memory_types,
        bounds.max_members,
        bounds.max_member_bytes,
        bounds.max_total_bytes,
    )
}

trait SnapshotRange {
    fn label(&self) -> &str;
    fn memory_type(&self) -> &str;
    fn address(&self) -> u64;
    fn length(&self) -> u64;
}

impl SnapshotRange for InitialSnapshotRequest {
    fn label(&self) -> &str {
        &self.label
    }
    fn memory_type(&self) -> &str {
        &self.memory_type
    }
    fn address(&self) -> u64 {
        self.address
    }
    fn length(&self) -> u64 {
        self.length
    }
}

impl SnapshotRange for TerminalSnapshotRequest {
    fn label(&self) -> &str {
        &self.label
    }
    fn memory_type(&self) -> &str {
        &self.memory_type
    }
    fn address(&self) -> u64 {
        self.address
    }
    fn length(&self) -> u64 {
        self.length
    }
}

fn validate_snapshot_ranges<T: SnapshotRange>(
    kind: &str,
    snapshots: &[T],
    memory_regions: &[MemoryRegion],
    allowed_memory_types: &[String],
    max_members: u64,
    max_member_bytes: u64,
    max_total_bytes: u64,
) -> Result<(), RecordingError> {
    if u64::try_from(snapshots.len()).unwrap_or(u64::MAX) > max_members {
        return Err(RecordingError::Invalid(format!(
            "{kind} count exceeds {max_members}"
        )));
    }
    let mut labels = BTreeSet::new();
    let mut total = 0u64;
    for snapshot in snapshots {
        if !crate::path_safety::is_hyphenated_ascii_id(snapshot.label(), 64)
            || !labels.insert(snapshot.label())
        {
            return Err(RecordingError::Invalid(format!(
                "{kind} labels must be unique safe identifiers of at most 64 bytes"
            )));
        }
        if snapshot.length() == 0 || snapshot.length() > max_member_bytes {
            return Err(RecordingError::Invalid(format!(
                "{kind} {} length must be in 1..={max_member_bytes}",
                snapshot.label()
            )));
        }
        if !allowed_memory_types.is_empty()
            && !allowed_memory_types
                .iter()
                .any(|memory_type| memory_type == snapshot.memory_type())
        {
            return Err(RecordingError::Unavailable(format!(
                "{kind} {} memory_type is not callback-safe",
                snapshot.label()
            )));
        }
        let region = memory_regions
            .iter()
            .find(|region| region.memory_type == snapshot.memory_type())
            .ok_or_else(|| {
                RecordingError::Invalid(format!(
                    "{kind} {} memory_type is absent from status.memory_regions",
                    snapshot.label()
                ))
            })?;
        if snapshot.address() > region.size
            || snapshot.length() > region.size.saturating_sub(snapshot.address())
        {
            return Err(RecordingError::Invalid(format!(
                "{kind} {} exceeds the exact live region size",
                snapshot.label()
            )));
        }
        total = total
            .checked_add(snapshot.length())
            .ok_or_else(|| RecordingError::Invalid(format!("{kind} total length overflow")))?;
    }
    if total > max_total_bytes {
        return Err(RecordingError::Invalid(format!(
            "{kind} bytes exceed {max_total_bytes}"
        )));
    }
    Ok(())
}

fn validate_terminal_state_request(
    capability: &RecordingCapability,
    methods: &[String],
    request: &RecordWindowRequest,
) -> Result<Option<TerminalStateRequest>, RecordingError> {
    let Some(requested_profile) = request.terminal_state_profile.as_deref() else {
        return Ok(None);
    };
    if !methods.iter().any(|method| method == "get_state") {
        return Err(RecordingError::Unavailable(
            "terminal state capture requires live get_state".into(),
        ));
    }
    let capability = capability.terminal_state.as_ref().ok_or_else(|| {
        RecordingError::Unavailable(
            "the current runtime does not advertise terminal state profiles".into(),
        )
    })?;
    let profile = capability
        .profiles
        .iter()
        .find(|profile| profile.id == requested_profile)
        .ok_or_else(|| {
            RecordingError::Unavailable(format!(
                "terminal state profile {requested_profile} is not advertised"
            ))
        })?;
    Ok(Some(TerminalStateRequest {
        profile: profile.id.clone(),
        contract_sha256: profile.contract_sha256.clone(),
    }))
}

fn validate_terminal_snapshot_request(
    capability: &RecordingCapability,
    methods: &[String],
    memory_regions: &[MemoryRegion],
    request: &RecordWindowRequest,
) -> Result<(), RecordingError> {
    if request.terminal_snapshots.is_empty() {
        return Ok(());
    }
    let bounds = capability.terminal_snapshots.as_ref().ok_or_else(|| {
        RecordingError::Unavailable(
            "the current runtime does not advertise terminal snapshots".into(),
        )
    })?;
    if !methods.iter().any(|method| method == "read_memory") {
        return Err(RecordingError::Unavailable(
            "terminal snapshots require live read_memory".into(),
        ));
    }
    validate_snapshot_ranges(
        "terminal snapshot",
        &request.terminal_snapshots,
        memory_regions,
        &[],
        bounds.max_members,
        bounds.max_member_bytes,
        bounds.max_total_bytes,
    )
}

fn narrow_limit(
    name: &str,
    effective: &mut u64,
    requested: Option<u64>,
) -> Result<(), RecordingError> {
    if let Some(requested) = requested {
        if requested == 0 || requested > *effective {
            return Err(RecordingError::Invalid(format!(
                "{name} may narrow but not expand the advertised limit"
            )));
        }
        *effective = requested;
    }
    Ok(())
}

pub(super) fn canonical_output_root(path: &Path) -> Result<PathBuf, RecordingError> {
    if !path.is_absolute() {
        return Err(RecordingError::Invalid(
            "output_root must be absolute".into(),
        ));
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(RecordingError::Invalid(
            "output_root must be a real existing directory".into(),
        ));
    }
    Ok(fs::canonicalize(path)?)
}

pub(super) fn request_digest(
    root: &Path,
    origin: RecordingOrigin,
    request: &RecordingRequest,
) -> Result<String, RecordingError> {
    let root = root
        .to_str()
        .ok_or_else(|| RecordingError::Invalid("output_root must be UTF-8".into()))?;
    let bytes = serde_json::to_vec(&RequestDigest {
        output_root: root,
        origin,
        request,
    })
    .map_err(|error| RecordingError::Invalid(error.to_string()))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub(super) fn runtime_identity(
    identity: &EmulatorIdentity,
    current: &CurrentManifest,
    capability: &RecordingCapability,
) -> Result<RuntimeIdentity, RecordingError> {
    super::evidence_identity::runtime_identity(identity, current, &capability.revision, u64::MAX)
        .map_err(|error| RecordingError::Unavailable(error.to_string()))
}
