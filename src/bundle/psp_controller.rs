//! PPSSPP digital controller publications and copies in the fixed-RTC interpreter.
use super::psp_save_boundary;
use super::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin, RecordingRequest,
    RuntimeIdentity,
};
use anyhow::{ensure, Result};

pub(crate) const EVENT: &str = "psp_controller_event";
pub(crate) const FENCE: &str = "psp_controller_fence";
pub(crate) const CLOCK: &str = "ppsspp.controller_service";
pub(crate) const MASK: u32 = 0xf3f9;
pub(crate) const FRAME_FENCE: &str = "psp_allegrex_instruction_fence";

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        psp_save_boundary::CPU,
        if saved {
            psp_save_boundary::FENCE
        } else {
            FRAME_FENCE
        },
        EVENT,
        FENCE,
    ]
}

pub(crate) fn matches_profile(ids: &[EventClassIdentity], saved: bool) -> bool {
    ids.len() == 6
        && classes(saved)
            .iter()
            .all(|id| ids.iter().any(|c| c.id == *id))
}
pub(crate) fn selected(ids: &[EventClassIdentity]) -> bool {
    matches_profile(ids, false) || matches_profile(ids, true)
}

pub(crate) fn valid_plan(plan: Option<&ControllerPollReplay>) -> bool {
    plan.is_none_or(|p| p.format == PollReplayFormat::PspControllerV1 && p.valid())
}

pub(crate) fn saved_profile(
    ids: &[EventClassIdentity],
    plan: Option<&ControllerPollReplay>,
) -> bool {
    (psp_save_boundary::profile(ids) && plan.is_none())
        || (matches_profile(ids, true) && valid_plan(plan))
}

pub(crate) fn request_selected(r: &RecordingRequest) -> bool {
    r.event_classes
        .iter()
        .any(|c| matches!(c.id.as_str(), EVENT | FENCE))
        || r.poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::PspControllerV1)
}
pub(crate) fn valid_scope(r: &RecordingRequest, origin: RecordingOrigin) -> bool {
    let saved = origin == RecordingOrigin::ExternalSaveAlignment;
    let save_matches = match origin {
        RecordingOrigin::ExternalSaveAlignment => r.save_start.as_ref().is_some_and(|s| {
            matches!(
                s.alignment,
                super::save_start::InstructionBoundary::Allegrex(_)
            )
        }),
        RecordingOrigin::NextFrameBoundary => r.save_start.is_none(),
        _ => false,
    };
    save_matches
        && matches_profile(&r.event_classes, saved)
        && valid_plan(r.poll_replay.as_ref())
        && r.input_movie.is_none()
        && r.initial_state.is_none()
        && r.warmup_frames == 0
        && r.start_on.is_none()
        && r.stop_on.is_none()
        && r.event_filters.is_empty()
        && r.event_arming.is_empty()
}
pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    r: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    if request_selected(r) {
        let repeatable = runtime.execution_profile.as_ref().is_some_and(|p| {
            p.id == crate::launch::ppsspp::REPEATABLE_PROFILE_ID
                && p.conditions_sha256 == crate::launch::ppsspp::REPEATABLE_CONDITIONS_SHA256
        });
        ensure!(
            valid_scope(r, origin)
                && runtime.system == "psp"
                && runtime.adapter_id == "ppsspp-rust-ws"
                && repeatable,
            "PSP controller coverage requires the complete unfiltered controller and Allegrex profile at a marked save or frame boundary"
        );
    }
    Ok(())
}
