//! Dreamcast port A standard-controller replies committed to SH-4 RAM.
use crate::bundle::flycast_save_boundary as sh4;
use crate::bundle::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin, RecordingRequest,
    RuntimeIdentity,
};
use anyhow::{ensure, Result};

pub(crate) const PUBLICATION: &str = "dreamcast_maple_publication";
pub(crate) const FENCE: &str = "dreamcast_maple_fence";
pub(crate) const CLOCK: &str = "flycast.maple_scheduler";
pub(crate) const ELF_FENCE: &str = "dreamcast_sh4_elf_launch_fence";
pub(crate) const FRAME_FENCE: &str = "dreamcast_sh4_instruction_fence";
pub(crate) const DOMAIN: &[u8] = b"emucap-dreamcast-maple-pad0-fields-v1\0";
pub(crate) const DIGITAL: u32 = 0x06fe;

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        sh4::CPU,
        if saved { sh4::FENCE } else { FRAME_FENCE },
        PUBLICATION,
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
    plan.is_none_or(|p| p.format == PollReplayFormat::DreamcastMapleV1 && p.valid())
}
pub(crate) fn saved_profile(
    ids: &[EventClassIdentity],
    plan: Option<&ControllerPollReplay>,
) -> bool {
    (sh4::profile(ids) && plan.is_none()) || (matches_profile(ids, true) && valid_plan(plan))
}
pub(crate) fn selected(r: &RecordingRequest) -> bool {
    r.event_classes
        .iter()
        .any(|c| matches!(c.id.as_str(), PUBLICATION | FENCE))
        || r.poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::DreamcastMapleV1)
}
pub(crate) fn valid_scope(r: &RecordingRequest, origin: RecordingOrigin) -> bool {
    let boundary = r.save_start.as_ref().map(|state| &state.alignment);
    let saved = match (origin, boundary) {
        (
            RecordingOrigin::ExternalSaveAlignment,
            Some(super::save_start::InstructionBoundary::FlycastSh4(boundary)),
        ) if boundary.maple_queue_count == Some(0) && boundary.maple_queue_offset.is_some() => true,
        (RecordingOrigin::LaunchFirstInstruction | RecordingOrigin::NextFrameBoundary, None) => {
            false
        }
        _ => return false,
    };
    let profile_matches = if origin == RecordingOrigin::LaunchFirstInstruction {
        let mut profile = classes(false);
        profile[3] = ELF_FENCE;
        r.poll_replay.is_none()
            && r.event_classes.len() == profile.len()
            && profile
                .iter()
                .all(|id| r.event_classes.iter().any(|c| c.id == *id))
    } else {
        matches_profile(&r.event_classes, saved)
    };
    profile_matches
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
        "Maple requires the full publication and SH-4 classes from an empty-queue save or next VBlank"
    );
    let recording_profile = crate::launch::flycast::instruction_recording_profile();
    ensure!(
        matches!(runtime.system.as_str(), "dc" | "dreamcast")
            && runtime.adapter_id == "flycast-native"
            && runtime.execution_profile.as_ref() == Some(&recording_profile),
        "Maple requires the managed Dreamcast interpreter profile"
    );
    ensure!(
        runtime.content.sha256.is_some()
            && !runtime.emulator_patchset_sha256.is_empty()
            && runtime.firmware_manifest_sha256.is_some(),
        "Maple requires qualified media, components and firmware"
    );
    Ok(())
}
