//! Port-zero XID input reports returned by the control or interrupt IN endpoint.
use super::recording_manifest::{
    ControllerPollReplay, ControllerPollWord, EventClassIdentity, PollReplayFormat,
};
pub(crate) const REPORT: &str = "xbox_xid_report";
pub(crate) const FENCE: &str = "xbox_xid_report_fence";
pub(crate) const CLOCK: &str = super::xbox_save_boundary::CLOCK;
pub(crate) const FRAME_FENCE: &str = "xbox_x86_instruction_fence";

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        super::xbox_save_boundary::CPU,
        if saved {
            super::xbox_save_boundary::FENCE
        } else {
            FRAME_FENCE
        },
        REPORT,
        FENCE,
    ]
}
pub(crate) fn matches_profile(ids: &[EventClassIdentity], saved: bool) -> bool {
    ids.len() == 6
        && classes(saved)
            .iter()
            .all(|id| ids.iter().any(|c| c.id == *id))
}
pub(crate) fn saved_profile(
    ids: &[EventClassIdentity],
    plan: Option<&ControllerPollReplay>,
) -> bool {
    (super::xbox_save_boundary::profile(ids) && plan.is_none())
        || (matches_profile(ids, true)
            && plan.is_none_or(|p| p.format == PollReplayFormat::XboxXidV1 && p.valid()))
}
pub(crate) fn report(row: &ControllerPollWord) -> Option<(u64, u64, [u8; 20])> {
    let transfer = u64::from(row.selector >> 8);
    let length = u64::from(row.selector & 255);
    if row.controller_word > 255
        || !(transfer == 0 && (1..=20).contains(&length) || transfer == 1 && length == 20)
    {
        return None;
    }
    let mut bytes = [0; 20];
    bytes[1] = 20;
    bytes[2] = row.controller_word as u8;
    bytes[4..].copy_from_slice(row.xid_controls.as_ref()?);
    Some((transfer, length, bytes))
}

use super::recording_manifest::{RecordingOrigin, RecordingRequest, RuntimeIdentity};
use anyhow::{ensure, Result};
pub(crate) const DOMAIN: &[u8] = b"emucap-xbox-xid-port0-v1\0";
fn valid_plan(plan: Option<&ControllerPollReplay>) -> bool {
    plan.is_none_or(|p| p.format == PollReplayFormat::XboxXidV1 && p.valid())
}
pub(crate) fn selected(r: &RecordingRequest) -> bool {
    r.event_classes
        .iter()
        .any(|c| matches!(c.id.as_str(), REPORT | FENCE))
        || r.poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::XboxXidV1)
}
pub(crate) fn valid_scope(r: &RecordingRequest, origin: RecordingOrigin) -> bool {
    let boundary = r.save_start.as_ref().map(|state| &state.alignment);
    let saved = match (origin, boundary) {
        (
            RecordingOrigin::ExternalSaveAlignment,
            Some(super::save_start::InstructionBoundary::Xbox(_)),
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
        "XID requires complete x86 and USB report classes from a marked save or frame fence"
    );
    ensure!(
        runtime.system == "xbox" && runtime.adapter_id == "xemu-rust-qmp-gdb",
        "expected managed Xbox x86 adapter"
    );
    ensure!(
        runtime.content.sha256.is_some()
            && runtime.runtime_components_sha256.is_some()
            && runtime.execution_profile.as_ref().is_some_and(|p| p.id
                == crate::launch::xemu::INSTRUCTION_RECORDING_PROFILE_ID
                && super::publish::valid_hex_digest(&p.conditions_sha256, 32))
            && super::publish::valid_hex_digest(&runtime.emulator_build, 32)
            && super::publish::valid_hex_digest(&runtime.emulator_patchset_sha256, 32)
            && runtime.firmware_manifest_sha256.is_some(),
        "XID requires qualified media, native build and firmware"
    );
    Ok(())
}
