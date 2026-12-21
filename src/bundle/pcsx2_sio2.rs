//! PS2 SIO2 port zero completed DualShock2 POLL output FIFO responses.
use crate::bundle::ps2_save_boundary as cpu;
use crate::bundle::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin, RecordingRequest,
    RuntimeIdentity,
};
use anyhow::{ensure, Result};

pub(crate) const READ: &str = "ps2_sio2_pad_response";
pub(crate) const FENCE: &str = "ps2_sio2_pad_fence";
pub(crate) const CLOCK: &str = "pcsx2.ee_interpreter_cycle_q3";
pub(crate) const FRAME_FENCE: &str = "ps2_ee_instruction_fence";
pub(crate) const DOMAIN: &[u8] = b"emucap-pcsx2-sio2-pad0-fields-v1\0";

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        cpu::CPU,
        if saved { cpu::FENCE } else { FRAME_FENCE },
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
    plan.is_none_or(|p| p.format == PollReplayFormat::Pcsx2Sio2V1 && p.valid())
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
            .is_some_and(|p| p.format == PollReplayFormat::Pcsx2Sio2V1)
}
pub(crate) fn valid_scope(r: &RecordingRequest, origin: RecordingOrigin) -> bool {
    let boundary = r.save_start.as_ref().map(|state| &state.alignment);
    let saved = match (origin, boundary) {
        (
            RecordingOrigin::ExternalSaveAlignment,
            Some(super::save_start::InstructionBoundary::Ps2Ee(_)),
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
        "SIO2 requires complete EE and joystick classes from a marked save or frame fence"
    );
    ensure!(
        runtime.system == "ps2" && runtime.adapter_id == "pcsx2-rust-pine",
        "expected managed PCSX2 EE adapter"
    );
    ensure!(
        runtime.content.sha256.is_some()
            && !runtime.emulator_patchset_sha256.is_empty()
            && runtime.firmware_manifest_sha256.is_some(),
        "SIO2 requires qualified media, native build and firmware"
    );
    Ok(())
}

pub(crate) fn validate_row(
    p: &serde_json::Value,
    entry: Option<&super::recording_manifest::ControllerPollWord>,
) -> Result<()> {
    use anyhow::Context;
    ensure!(
        p["port"] == 0
            && p["slot"] == 0
            && p["command"] == 0x42
            && matches!(p["mode"].as_u64(), Some(0x41 | 0x73 | 0x79))
            && p["tx_bytes"].as_u64().is_some_and(|n| n >= 5),
        "invalid SIO2 transaction selector"
    );
    let native = u16::try_from(
        p["native_word"]
            .as_u64()
            .context("missing native buttons")?,
    )?;
    let applied = u16::try_from(
        p["applied_word"]
            .as_u64()
            .context("missing applied buttons")?,
    )?;
    let supplied = u16::try_from(
        p["supplied_word"]
            .as_u64()
            .context("missing replay buttons")?,
    )?;
    if let Some(e) = entry {
        ensure!(
            p["replayed"] == true
                && e.selector == 0
                && e.controller_word == u32::from(supplied)
                && applied == supplied,
            "SIO2 replay differs"
        );
    } else {
        ensure!(
            p["replayed"] == false && supplied == 0 && native == applied,
            "SIO2 observed buttons changed"
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "pcsx2_sio2_tests.rs"]
mod tests;
