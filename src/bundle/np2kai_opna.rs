//! PC-9801-86 OPNA0 register 14 reads from the first joystick port.
use crate::bundle::np2kai_save_boundary as cpu;
use crate::bundle::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin, RecordingRequest,
    RuntimeIdentity,
};
use anyhow::{ensure, Result};

pub(crate) const READ: &str = "np2kai_opna_joy_read";
pub(crate) const FENCE: &str = "np2kai_opna_joy_fence";
pub(crate) const CLOCK: &str = "np2kai.ia32_work";
pub(crate) const FRAME_FENCE: &str = "pc98_np2kai_ia32_instruction_fence";
pub(crate) const DOMAIN: &[u8] = b"emucap-np2kai-opna-pad0-fields-v1\0";
pub(crate) const DIGITAL: u32 = 0x3f;

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        cpu::CPU,
        if saved {
            cpu::NATIVE_PROFILE_FENCE
        } else {
            FRAME_FENCE
        },
        READ,
        FENCE,
    ]
}
pub(crate) fn matches_profile(ids: &[EventClassIdentity], saved: bool) -> bool {
    ids.len() == 6
        && classes(saved)
            .iter()
            .all(|name| ids.iter().any(|c| c.id == *name))
}
pub(crate) fn valid_plan(plan: Option<&ControllerPollReplay>) -> bool {
    plan.is_none_or(|p| p.format == PollReplayFormat::Np2kaiOpnaV1 && p.valid())
}
pub(crate) fn saved_profile(
    ids: &[EventClassIdentity],
    plan: Option<&ControllerPollReplay>,
) -> bool {
    (cpu::profile(ids) && plan.is_none()) || (matches_profile(ids, true) && valid_plan(plan))
}
pub(crate) fn selected(r: &RecordingRequest) -> bool {
    r.event_classes
        .iter()
        .any(|c| matches!(c.id.as_str(), READ | FENCE))
        || r.poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::Np2kaiOpnaV1)
}
pub(crate) fn valid_scope(r: &RecordingRequest, origin: RecordingOrigin) -> bool {
    let boundary = r.save_start.as_ref().map(|state| &state.alignment);
    let saved = match (origin, boundary) {
        (
            RecordingOrigin::ExternalSaveAlignment,
            Some(super::save_start::InstructionBoundary::Np2kaiIa32(_)),
        ) => true,
        (RecordingOrigin::NextFrameBoundary, None) => false,
        _ => return false,
    };
    matches_profile(&r.event_classes, saved)
        && valid_plan(r.poll_replay.as_ref())
        && r.initial_state.is_none()
        && r.input_movie.is_none()
        && r.warmup_frames == 0
        && (1..=super::instruction_block::MAX_FRAMES).contains(&r.frames)
        && r.event_filters.is_empty()
        && r.event_arming.is_empty()
        && r.start_on.is_none()
        && r.stop_on.is_none()
}

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    request: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    if !selected(request) {
        return Ok(());
    }
    ensure!(
        valid_scope(request, origin),
        "OPNA requires complete IA-32 and joystick classes from a marked save or frame fence"
    );
    ensure!(
        runtime.system == "pc98" && runtime.adapter_id == "np2kai-libretro",
        "expected managed NP2kai IA-32 adapter"
    );
    ensure!(
        runtime.content.sha256.is_some()
            && !runtime.emulator_patchset_sha256.is_empty()
            && runtime.firmware_manifest_sha256.is_some(),
        "OPNA requires qualified media, native build and firmware"
    );
    Ok(())
}
