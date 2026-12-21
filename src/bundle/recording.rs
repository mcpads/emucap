use std::path::Path;

use serde::{Deserialize, Serialize};

use super::event::{
    validate_event_stream_at_start, EventStreamReport, EventValidationError, EventValidationSpec,
    StreamCompleteness,
};
use super::recording_manifest::{
    CleanupFacts, CleanupState, EventArmingScope, EventClassTerminalFacts, EventStopFacts,
    ExecutionOutcome, FinalExecutionState, FrameInterval, Integrity, LossFacts,
    ObservationStartFacts, OperationOutcome, RecordingCounters, RecordingOrigin, RecordingRequest,
};
use crate::event_contracts::{EventContractError, EventContractRegistry};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerTerminalReport {
    pub operation_outcome: OperationOutcome,
    pub execution_outcome: ExecutionOutcome,
    pub claimed_integrity: Integrity,
    pub final_execution_state: FinalExecutionState,
    pub final_frame: u64,
    #[serde(default)]
    pub f_origin: Option<u64>,
    pub counters: RecordingCounters,
    pub loss: LossFacts,
    pub cleanup: CleanupFacts,
    #[serde(default)]
    pub stop_event: Option<EventStopFacts>,
    pub reason: Option<String>,
    #[serde(default)]
    pub event_classes: Vec<EventClassTerminalFacts>,
}

#[derive(Debug, Clone)]
pub struct RecordingValidationInput {
    pub request: RecordingRequest,
    pub origin: RecordingOrigin,
    pub f_start: u64,
    pub f_end: u64,
    pub observation_start: Option<ObservationStartFacts>,
    pub terminal: ProducerTerminalReport,
}

#[derive(Debug, Clone)]
pub struct ValidatedRecording {
    pub(super) np2kai_opna: Option<super::cpu_controller_interval::Evidence>,
    pub(super) pcsx2_sio2: Option<super::cpu_controller_interval::Evidence>,
    pub(super) xbox_xid: Option<super::xbox_xid_interval::Evidence>,
    pub(super) dc_maple: Option<super::dc_maple_interval::Evidence>,
    pub(super) wii_acl: Option<super::wii_acl_interval::Evidence>,
    pub(super) gc_si: Option<super::gc_si_interval::Evidence>,
    stream: EventStreamReport,
    integrity: Integrity,
    terminal: ProducerTerminalReport,
}

#[derive(Debug, thiserror::Error)]
pub enum RecordingValidationError {
    #[error("external save origin or first instruction differs from the declaration")]
    SaveStart,
    #[error("recording limits are invalid: {0}")]
    InvalidLimits(String),
    #[error("recording event stream is invalid: {0}")]
    Event(#[from] EventValidationError),
    #[error("recording event contract is invalid: {0}")]
    Contract(#[from] EventContractError),
    #[error("recording frame count must be in 1..={0}")]
    FrameLimit(u64),
    #[error("recording frame interval overflow")]
    FrameOverflow,
    #[error("recording scope mismatch: expected end {expected}, got {actual}")]
    Scope { expected: u64, actual: u64 },
    #[error("recording complete terminal is inconsistent: {0}")]
    InconsistentComplete(String),
    #[error("recording stop-event facts do not match the validated stream")]
    StopEventMismatch,
    #[error("recording event-class terminal facts are inconsistent")]
    EventClassFacts,
    #[error("recording observation-start facts are inconsistent")]
    ObservationStartFacts,
}

fn cleanup_complete(cleanup: &CleanupFacts) -> bool {
    matches!(
        cleanup.hooks,
        CleanupState::Released | CleanupState::NotAcquired | CleanupState::GenerationTerminated
    ) && matches!(
        cleanup.transient_input,
        CleanupState::Released | CleanupState::NotAcquired | CleanupState::GenerationTerminated
    ) && matches!(
        cleanup.sink,
        CleanupState::Released | CleanupState::GenerationTerminated
    )
}

pub fn validate_recording(
    events_path: &Path,
    registry: &EventContractRegistry,
    input: RecordingValidationInput,
) -> Result<ValidatedRecording, RecordingValidationError> {
    let file = crate::path_safety::open_regular_file_no_follow(events_path)
        .map_err(EventValidationError::from)?;
    validate_recording_stream(file, registry, input)
}

pub(crate) fn validate_recording_stream(
    events: impl std::io::Read,
    registry: &EventContractRegistry,
    input: RecordingValidationInput,
) -> Result<ValidatedRecording, RecordingValidationError> {
    crate::live::recording_capability::validate_recording_class_limits(
        &input.request.limits,
        input
            .request
            .event_classes
            .iter()
            .map(|class| class.id.as_str()),
    )
    .map_err(|error| RecordingValidationError::InvalidLimits(error.to_string()))?;
    if super::pcsx2_sio2::selected(&input.request)
        && !super::pcsx2_sio2::valid_scope(&input.request, input.origin)
        || super::xbox_xid::selected(&input.request)
            && !super::xbox_xid::valid_scope(&input.request, input.origin)
        || super::np2kai_opna::selected(&input.request)
            && !super::np2kai_opna::valid_scope(&input.request, input.origin)
        || super::dc_maple::selected(&input.request)
            && !super::dc_maple::valid_scope(&input.request, input.origin)
        || super::gc_si::selected(&input.request)
            && !super::gc_si::valid_scope(&input.request, input.origin)
        || super::wii_acl::selected(&input.request)
            && !super::wii_acl::valid_scope(&input.request, input.origin)
        || super::neogeo_controller::request_selected(&input.request)
            && !super::neogeo_controller::valid_scope(&input.request, input.origin)
        || super::psp_controller::request_selected(&input.request)
            && !super::psp_controller::valid_scope(&input.request, input.origin)
    {
        return Err(RecordingValidationError::EventClassFacts);
    }
    let total_frames = input
        .request
        .warmup_frames
        .checked_add(input.request.frames)
        .ok_or(RecordingValidationError::FrameOverflow)?;
    if (input.origin == super::recording_manifest::RecordingOrigin::ExternalSaveAlignment)
        != input.request.save_start.is_some()
    {
        return Err(RecordingValidationError::SaveStart);
    }
    if input.request.frames == 0 || total_frames > input.request.limits.max_frames {
        return Err(RecordingValidationError::FrameLimit(
            input.request.limits.max_frames,
        ));
    }
    let f_origin = input.terminal.f_origin.unwrap_or(input.f_start);
    let expected_f_start = f_origin
        .checked_add(input.request.warmup_frames)
        .ok_or(RecordingValidationError::FrameOverflow)?;
    let maximum_end = input
        .f_start
        .checked_add(input.request.frames)
        .ok_or(RecordingValidationError::FrameOverflow)?;
    let requested_ids: std::collections::BTreeSet<_> = input
        .request
        .event_classes
        .iter()
        .map(|identity| identity.id.as_str())
        .collect();
    let arming_by_id: std::collections::BTreeMap<_, _> = input
        .request
        .event_arming
        .iter()
        .map(|arming| (arming.id.as_str(), arming.scope))
        .collect();
    if requested_ids.len() != input.request.event_classes.len()
        || expected_f_start != input.f_start
        || input.f_end < f_origin
        || (input.request.warmup_frames == 0
            && input.request.start_on.is_none()
            && (!input.request.event_arming.is_empty()
                || input
                    .terminal
                    .f_origin
                    .is_some_and(|origin| origin != input.f_start)))
        || ((input.request.warmup_frames > 0 || input.request.start_on.is_some())
            && (input.terminal.f_origin.is_none()
                || input.terminal.event_classes.is_empty()
                || input.request.event_arming.len() != requested_ids.len()
                || arming_by_id.len() != requested_ids.len()
                || !requested_ids.iter().all(|id| arming_by_id.contains_key(id))))
    {
        return Err(RecordingValidationError::EventClassFacts);
    }
    let actual_frames = input.f_end.saturating_sub(input.f_start);
    if input.f_end > maximum_end {
        return Err(RecordingValidationError::Scope {
            expected: maximum_end,
            actual: input.f_end,
        });
    }
    for identity in &input.request.event_classes {
        registry.validate_identity(identity)?;
    }
    match (&input.request.start_on, &input.observation_start) {
        (None, None) if input.request.initial_snapshots.is_empty() => {}
        (Some(requested), Some(observed))
            if requested.event_class == observed.event_class
                && input.f_start == observed.frame
                && input.request.event_classes.iter().any(|identity| {
                    identity.id == observed.event_class
                        && identity.contract_sha256 == observed.contract_sha256
                }) => {}
        _ => return Err(RecordingValidationError::ObservationStartFacts),
    }
    let class_intervals = input
        .request
        .event_classes
        .iter()
        .map(|identity| {
            let scope = arming_by_id
                .get(identity.id.as_str())
                .copied()
                .unwrap_or(EventArmingScope::Observation);
            let start = match scope {
                EventArmingScope::Transaction => f_origin,
                EventArmingScope::Observation => input.f_start,
            };
            (
                identity.id.clone(),
                FrameInterval {
                    f_start: start,
                    f_end: input.f_end.max(start),
                },
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let observation_classes = arming_by_id
        .iter()
        .filter(|(_, scope)| **scope == EventArmingScope::Observation)
        .map(|(id, _)| (*id).to_string())
        .collect();
    let mut xid = (input.terminal.claimed_integrity == Integrity::Complete
        && super::xbox_xid::selected(&input.request))
    .then(|| {
        super::xbox_xid_interval::Checker::new(
            input.f_start,
            input.f_end,
            input.origin == RecordingOrigin::ExternalSaveAlignment,
            input.request.poll_replay.as_ref(),
        )
    });
    let mut opna = (input.terminal.claimed_integrity == Integrity::Complete
        && super::np2kai_opna::selected(&input.request))
    .then(|| {
        super::cpu_controller_interval::Checker::new(
            input.f_start,
            input.f_end,
            input.origin == RecordingOrigin::ExternalSaveAlignment,
            input.request.poll_replay.as_ref(),
        )
    });
    let mut sio2 = (input.terminal.claimed_integrity == Integrity::Complete
        && super::pcsx2_sio2::selected(&input.request))
    .then(|| {
        super::cpu_controller_interval::Checker::sio2(
            input.f_start,
            input.f_end,
            input.origin == RecordingOrigin::ExternalSaveAlignment,
            input.request.poll_replay.as_ref(),
        )
    });
    let mut maple = (input.terminal.claimed_integrity == Integrity::Complete
        && super::dc_maple::selected(&input.request))
    .then(|| {
        super::dc_maple_interval::Checker::new(
            input.f_start,
            input.f_end,
            input.origin,
            input.request.poll_replay.as_ref(),
        )
    });
    let mut si = (input.terminal.claimed_integrity == Integrity::Complete
        && super::gc_si::selected(&input.request))
    .then(|| {
        super::gc_si_interval::Checker::new(
            input.f_start,
            input.f_end,
            input.origin == RecordingOrigin::ExternalSaveAlignment,
            input.request.poll_replay.as_ref(),
        )
    });
    let mut acl = if input.terminal.claimed_integrity == Integrity::Complete
        && super::wii_acl::selected(&input.request)
    {
        let saved = input
            .request
            .save_start
            .as_ref()
            .and_then(|s| match &s.alignment {
                super::save_start::InstructionBoundary::DolphinPpc(b) => b.wii_acl_queue.as_ref(),
                _ => None,
            });
        Some(
            super::wii_acl_interval::Checker::new(
                input.f_start,
                input.f_end,
                saved,
                input.request.poll_replay.as_ref(),
            )
            .map_err(|e| EventValidationError::WiiAcl(e.to_string()))?,
        )
    } else {
        None
    };
    let stream = validate_event_stream_at_start(
        events,
        registry,
        &EventValidationSpec {
            f_start: f_origin,
            f_end: input.f_end,
            observation_start: input.f_start,
            class_intervals: class_intervals.clone(),
            event_classes: input.request.event_classes.clone(),
            event_filters: input.request.event_filters.clone(),
            limits: input.request.limits.clone(),
            stop_on: input.request.stop_on.clone(),
        },
        input.observation_start.as_ref(),
        &observation_classes,
        |row| {
            if let Some(check) = xid.as_mut() {
                check
                    .observe(row)
                    .map_err(|e| EventValidationError::XboxXid(e.to_string()))?;
            }
            if let Some(check) = opna.as_mut() {
                check
                    .observe(row)
                    .map_err(|e| EventValidationError::OpnaRead(e.to_string()))?;
            }
            if let Some(check) = sio2.as_mut() {
                check
                    .observe(row)
                    .map_err(|e| EventValidationError::Ps2Sio2(e.to_string()))?;
            }
            if let Some(check) = maple.as_mut() {
                check
                    .observe(row)
                    .map_err(|e| EventValidationError::DcMaple(e.to_string()))?;
            }
            if let Some(check) = acl.as_mut() {
                check
                    .observe(row)
                    .map_err(|e| EventValidationError::WiiAcl(e.to_string()))?;
            }
            if let Some(check) = si.as_mut() {
                check
                    .observe(row)
                    .map_err(|e| EventValidationError::GcSi(e.to_string()))?;
            }
            Ok(())
        },
    )?;
    let xbox_xid = xid
        .map(|m| m.finish())
        .transpose()
        .map_err(|e| EventValidationError::XboxXid(e.to_string()))?;
    let np2kai_opna = opna
        .map(|m| m.finish())
        .transpose()
        .map_err(|e| EventValidationError::OpnaRead(e.to_string()))?;
    let pcsx2_sio2 = sio2
        .map(|m| m.finish())
        .transpose()
        .map_err(|e| EventValidationError::Ps2Sio2(e.to_string()))?;
    let dc_maple = maple
        .map(|m| m.finish())
        .transpose()
        .map_err(|e| EventValidationError::DcMaple(e.to_string()))?;
    let wii_acl = acl
        .map(|v| v.finish())
        .transpose()
        .map_err(|e| EventValidationError::WiiAcl(e.to_string()))?;
    let gc_si = si
        .map(|si| si.finish())
        .transpose()
        .map_err(|e| EventValidationError::GcSi(e.to_string()))?;

    if input.terminal.claimed_integrity == Integrity::Complete
        && super::neogeo_controller::request_selected(&input.request)
        && (stream
            .class_counts
            .get(super::neogeo_controller::FENCE)
            .copied()
            != input.request.frames.checked_mul(2)
            || input.request.poll_replay.as_ref().is_some_and(|p| {
                p.entries.len() as u64
                    != stream
                        .class_counts
                        .get(super::neogeo_controller::READ)
                        .copied()
                        .unwrap_or(0)
            }))
    {
        return Err(RecordingValidationError::EventClassFacts);
    }
    for c in &input.request.event_classes {
        let alignment = input.request.save_start.as_ref().map(|s| &s.alignment);
        use super::save_start::InstructionBoundary;
        let valid = match c.id.as_str() {
            super::np2kai_save_boundary::NATIVE_PROFILE_FENCE => {
                matches!(alignment, Some(InstructionBoundary::Np2kaiIa32(_)))
            }
            super::flycast_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::FlycastSh4(_)))
            }
            super::xbox_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Xbox(_)))
            }
            super::ps2_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Ps2Ee(_)))
            }
            super::dolphin_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::DolphinPpc(_)))
            }
            super::neogeo_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::NeoM68k(_)))
            }
            super::psp_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Allegrex(_)))
            }
            super::saturn_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Saturn(_)))
            }
            super::pcfx_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Pcfx(_)))
            }
            super::psx_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::R3000(_)))
            }
            super::ngp_saved_state::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Tlcs(_)))
            }
            super::wswan_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::V30(_)))
            }
            super::sms_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Sms(_)))
            }
            super::nes_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Rp2a03(_)))
            }
            super::gb_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Sm83(_)))
            }
            super::gba_save_boundary::FENCE => {
                matches!(alignment, Some(InstructionBoundary::Arm7(_)))
            }
            _ => continue,
        };
        if !valid || input.origin != RecordingOrigin::ExternalSaveAlignment {
            return Err(RecordingValidationError::SaveStart);
        }
    }
    if let Some(save) = &input.request.save_start {
        let r = &input.request;
        let complete = input.terminal.claimed_integrity == Integrity::Complete;
        let native_boundary = match &save.alignment {
            super::save_start::InstructionBoundary::Sms(a) => Some(
                super::sms_save_boundary::input_profile(
                    &r.event_classes,
                    r.input_movie.is_some(),
                    r.poll_replay.as_ref(),
                    &a.saved_z80.model,
                ) && r.event_arming.is_empty()
                    && (!complete || a.matches_fences(&stream, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::Rp2a03(a) => Some(
                super::nes_save_boundary::input_profile(
                    &r.event_classes,
                    r.input_movie.is_some(),
                    r.poll_replay.as_ref(),
                ) && r.event_arming.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, save.bytes, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::Sm83(a) => Some(
                super::gb_save_boundary::input_profile(
                    &r.event_classes,
                    r.input_movie.is_some(),
                    r.poll_replay.as_ref(),
                ) && r.event_arming.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, save.bytes, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::Arm7(a) => Some(
                super::gba_save_boundary::input_profile(
                    &r.event_classes,
                    r.input_movie.is_some(),
                    r.poll_replay.as_ref(),
                ) && r.event_arming.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, save.bytes, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::Nds(a) => Some(
                super::nds_save_boundary::profile(&r.event_classes)
                    && r.event_arming.is_empty()
                    && r.input_movie.is_none()
                    && super::nds_key_input::valid_plan(
                        r.poll_replay.as_ref(),
                        r.event_classes
                            .iter()
                            .any(|c| c.id == super::nds_key_input::READ),
                    )
                    && (!complete || a.matches_fences(&stream, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::Z80(a) => Some(
                super::msx_save_boundary::profile(&r.event_classes, r.poll_replay.as_ref())
                    && r.input_movie.is_none()
                    && (!complete || a.matches_fences(&stream, input.f_start, input.f_end)),
            ),

            super::save_start::InstructionBoundary::M68k(a) => Some(
                super::md_save_boundary::input_profile(
                    &r.event_classes,
                    r.input_movie.is_some(),
                    r.poll_replay.as_ref(),
                ) && (!complete
                    || a.matches_fences(&stream, save.bytes, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::Np2kaiIa32(a) => Some(
                super::np2kai_opna::saved_profile(&r.event_classes, r.poll_replay.as_ref())
                    && r.input_movie.is_none()
                    && r.event_arming.is_empty()
                    && r.event_filters.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, input.f_start, input.f_end, &save.sha256)),
            ),
            super::save_start::InstructionBoundary::FlycastSh4(a) => Some(
                super::dc_maple::saved_profile(&r.event_classes, r.poll_replay.as_ref())
                    && r.input_movie.is_none()
                    && r.event_arming.is_empty()
                    && r.event_filters.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, input.f_start, input.f_end, &save.sha256)),
            ),
            super::save_start::InstructionBoundary::Xbox(a) => Some(
                super::xbox_xid::saved_profile(&r.event_classes, r.poll_replay.as_ref())
                    && r.input_movie.is_none()
                    && r.event_filters.is_empty()
                    && r.event_arming.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, input.f_start, input.f_end, &save.sha256)),
            ),
            super::save_start::InstructionBoundary::Ps2Ee(a) => Some(
                super::pcsx2_sio2::saved_profile(&r.event_classes, r.poll_replay.as_ref())
                    && r.input_movie.is_none()
                    && r.event_filters.is_empty()
                    && r.event_arming.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, input.f_start, input.f_end, &save.sha256)),
            ),
            super::save_start::InstructionBoundary::DolphinPpc(a) => Some(
                (super::gc_si::saved_profile(&r.event_classes, r.poll_replay.as_ref())
                    || super::wii_acl::saved_profile(&r.event_classes, r.poll_replay.as_ref()))
                    && r.input_movie.is_none()
                    && r.event_arming.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, input.f_start, input.f_end, &save.sha256)),
            ),
            super::save_start::InstructionBoundary::NeoM68k(a) => Some(
                super::neogeo_controller::saved_profile(&r.event_classes, r.poll_replay.as_ref())
                    && r.input_movie.is_none()
                    && r.event_arming.is_empty()
                    && r.event_filters.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, input.f_start, input.f_end, &save.sha256)),
            ),
            super::save_start::InstructionBoundary::Allegrex(a) => Some(
                super::psp_controller::saved_profile(&r.event_classes, r.poll_replay.as_ref())
                    && r.event_arming.is_empty()
                    && r.input_movie.is_none()
                    && (!complete
                        || a.matches_fences(&stream, input.f_start, input.f_end, &save.sha256)),
            ),
            super::save_start::InstructionBoundary::Saturn(a) => Some(
                ((super::saturn_save_boundary::profile(&r.event_classes)
                    && r.poll_replay.is_none())
                    || (super::saturn_pad::profile(&r.event_classes, true)
                        && super::saturn_pad::valid_input(r.poll_replay.as_ref())))
                    && r.event_filters.is_empty()
                    && r.event_arming.is_empty()
                    && r.input_movie.is_none()
                    && (!complete || a.matches_fences(&stream, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::Pcfx(a) => Some(
                ((super::pcfx_save_boundary::profile(&r.event_classes) && r.poll_replay.is_none())
                    || (super::pcfx_pad::profile(&r.event_classes, true)
                        && super::pcfx_pad::valid_input(r.poll_replay.as_ref())))
                    && r.event_filters.is_empty()
                    && r.event_arming.is_empty()
                    && r.input_movie.is_none()
                    && (!complete || a.matches_fences(&stream, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::R3000(a) => Some(
                super::psx_serial::saved_profile(&r.event_classes)
                    && r.event_arming.is_empty()
                    && super::psx_serial::valid_input(r)
                    && r.event_filters.is_empty()
                    && (!complete || a.matches_fences(&stream, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::Tlcs(a) => Some(
                ((super::ngp_input::saved_profile(&r.event_classes)
                    && r.input_movie.is_some()
                    && r.poll_replay.is_none())
                    || (super::ngp_port::profile(&r.event_classes, true)
                        && r.input_movie.is_none()
                        && super::ngp_port::valid_plan(r.poll_replay.as_ref())))
                    && r.event_arming.is_empty()
                    && r.event_filters.is_empty()
                    && (!complete
                        || a.matches_fences(&stream, save.bytes, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::V30(a) => Some(
                super::wswan_save_boundary::input_profile(
                    &r.event_classes,
                    r.input_movie.is_some(),
                    r.poll_replay.as_ref(),
                ) && (!complete
                    || a.matches_fences(&stream, save.bytes, input.f_start, input.f_end)),
            ),
            super::save_start::InstructionBoundary::HuC6280(a) => Some(
                super::pce_save_boundary::input_profile(
                    &r.event_classes,
                    r.input_movie.is_some(),
                    r.poll_replay.as_ref(),
                ) && (!complete
                    || a.matches_fences(&stream, save.bytes, input.f_start, input.f_end)),
            ),
            _ => None,
        };
        if native_boundary.is_some_and(|valid| {
            !valid
                || r.warmup_frames != 0
                || !r.event_filters.is_empty()
                || r.start_on.is_some()
                || r.stop_on.is_some()
        }) {
            return Err(RecordingValidationError::SaveStart);
        }
        if input.terminal.claimed_integrity == Integrity::Complete
            && !stream
                .first_save_dispatch
                .as_ref()
                .is_some_and(|e| save.check_first_dispatch(e).is_ok())
        {
            return Err(RecordingValidationError::SaveStart);
        }
    }
    if input.terminal.stop_event != stream.stop_event {
        return Err(RecordingValidationError::StopEventMismatch);
    }

    if !input.terminal.event_classes.is_empty() {
        let mut reported = std::collections::BTreeSet::new();
        let mut reported_dropped = 0u64;
        for facts in &input.terminal.event_classes {
            if !requested_ids.contains(facts.id.as_str())
                || !reported.insert(facts.id.as_str())
                || stream.class_counts.get(&facts.id).copied().unwrap_or(0) != facts.observed
                || facts.dropped > input.terminal.counters.dropped
            {
                return Err(RecordingValidationError::EventClassFacts);
            }
            if input.request.warmup_frames == 0 && input.request.start_on.is_none() {
                if facts.armed_interval.is_some() {
                    return Err(RecordingValidationError::EventClassFacts);
                }
            } else {
                let expected = class_intervals
                    .get(&facts.id)
                    .ok_or(RecordingValidationError::EventClassFacts)?;
                let observation_not_armed = arming_by_id.get(facts.id.as_str())
                    == Some(&EventArmingScope::Observation)
                    && input.f_end <= input.f_start
                    && !facts.armed;
                if observation_not_armed {
                    if facts.armed_interval.is_some() {
                        return Err(RecordingValidationError::EventClassFacts);
                    }
                } else if !facts.armed || facts.armed_interval.as_ref() != Some(expected) {
                    return Err(RecordingValidationError::EventClassFacts);
                }
            }
            reported_dropped = reported_dropped
                .checked_add(facts.dropped)
                .ok_or(RecordingValidationError::EventClassFacts)?;
        }
        if reported != requested_ids || reported_dropped != input.terminal.counters.dropped {
            return Err(RecordingValidationError::EventClassFacts);
        }
    }

    let counters_match = input.terminal.counters.events == stream.records
        && input.terminal.counters.bytes == stream.complete_bytes
        && input.terminal.counters.frames == actual_frames;
    let stop_closes_scope = stream.stop_event.as_ref().is_some_and(|event| {
        event.frame.checked_add(1) == Some(input.f_end)
            && if event.event_class == "frame_completed" {
                input.terminal.final_frame == input.f_end
            } else {
                input.terminal.final_frame == event.frame
            }
    });
    let partial_frame_stop = stream.stop_event.as_ref().is_some_and(|event| {
        event.event_class != "frame_completed"
            && event.frame.checked_add(1) == Some(input.f_end)
            && input.terminal.final_frame == event.frame
    });
    let stop_matches = match input.terminal.execution_outcome {
        ExecutionOutcome::TargetReached => {
            input.f_end == maximum_end
                && input.terminal.stop_event.is_none()
                && stream.stop_event.is_none()
        }
        ExecutionOutcome::EventStop => {
            input.request.stop_on.is_some()
                && input.terminal.stop_event.is_some()
                && input.terminal.stop_event == stream.stop_event
                && stop_closes_scope
        }
        _ => input.terminal.stop_event.is_none(),
    };
    let expected_boundary_records = class_intervals
        .get("frame_boundary")
        .map_or(actual_frames, |scope| scope.f_end - scope.f_start);
    let expected_completed_records = class_intervals
        .get("frame_completed")
        .map_or(actual_frames, |scope| scope.f_end - scope.f_start);
    let terminal_coordinate_matches = match input.terminal.execution_outcome {
        ExecutionOutcome::TargetReached => input.terminal.final_frame == input.f_end,
        ExecutionOutcome::EventStop => stop_closes_scope,
        _ => false,
    };
    let completed_frame_coverage = !input
        .request
        .event_classes
        .iter()
        .any(|identity| identity.id == "frame_completed")
        || stream.frame_completed_records
            == expected_completed_records.saturating_sub(u64::from(partial_frame_stop));
    let complete = input.terminal.operation_outcome == OperationOutcome::Completed
        && matches!(
            input.terminal.execution_outcome,
            ExecutionOutcome::TargetReached | ExecutionOutcome::EventStop
        )
        && input.terminal.claimed_integrity == Integrity::Complete
        && terminal_coordinate_matches
        && actual_frames > 0
        && input.terminal.counters.dropped == 0
        && input.terminal.loss.dropped == 0
        && !input.terminal.loss.truncated
        && input.terminal.loss.first_sequence_gap.is_none()
        && input
            .terminal
            .event_classes
            .iter()
            .all(|facts| facts.armed && facts.dropped == 0)
        && counters_match
        && stream.completeness == StreamCompleteness::Complete
        && stream.frame_boundary_records == expected_boundary_records
        && completed_frame_coverage
        && stop_matches
        && cleanup_complete(&input.terminal.cleanup)
        && matches!(
            input.terminal.final_execution_state,
            FinalExecutionState::Frozen | FinalExecutionState::Terminated
        );

    if input.terminal.operation_outcome == OperationOutcome::Completed && !complete {
        return Err(RecordingValidationError::InconsistentComplete(
            "producer claimed completion without exact scope, counters, cleanup, or stream"
                .to_string(),
        ));
    }

    let integrity = if complete {
        Integrity::Complete
    } else if stream.completeness == StreamCompleteness::PartialFinalLine
        || !counters_match
        || input.terminal.claimed_integrity == Integrity::Unverifiable
        || input.terminal.loss.truncated
        || input.terminal.loss.first_sequence_gap.is_some()
        || !cleanup_complete(&input.terminal.cleanup)
    {
        Integrity::Unverifiable
    } else {
        Integrity::Lossy
    };

    Ok(ValidatedRecording {
        xbox_xid,
        np2kai_opna,
        pcsx2_sio2,
        dc_maple,
        wii_acl,
        gc_si,
        stream,
        integrity,
        terminal: input.terminal,
    })
}

impl ValidatedRecording {
    pub fn stream(&self) -> &EventStreamReport {
        &self.stream
    }

    pub fn integrity(&self) -> Integrity {
        self.integrity
    }

    pub fn terminal(&self) -> &ProducerTerminalReport {
        &self.terminal
    }
}
