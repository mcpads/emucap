//! GameCube standard pad 0 publications at the SI channel latch or direct command response.
use crate::bundle::dolphin_save_boundary as ppc;
use crate::bundle::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin, RecordingRequest,
    RuntimeIdentity,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

pub(crate) const PUBLICATION: &str = "dolphin_gc_si_publication";
pub(crate) const FENCE: &str = "dolphin_gc_si_fence";
pub(crate) const CLOCK: &str = "dolphin.si_core_timing";
pub(crate) const FRAME_FENCE: &str = "dolphin_ppc_instruction_fence";
pub(crate) const DOMAIN: &[u8] = b"emucap-gamecube-si-pad0-fields-v1\0";
pub(crate) const DIGITAL: u32 = 0x1f7f;

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        ppc::CPU,
        if saved { ppc::FENCE } else { FRAME_FENCE },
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
    plan.is_none_or(|p| p.format == PollReplayFormat::GcSiPad0V1 && p.valid())
}
pub(crate) fn saved_profile(
    ids: &[EventClassIdentity],
    plan: Option<&ControllerPollReplay>,
) -> bool {
    (ppc::profile(ids) && plan.is_none()) || (matches_profile(ids, true) && valid_plan(plan))
}
pub(crate) fn selected(r: &RecordingRequest) -> bool {
    r.event_classes
        .iter()
        .any(|c| matches!(c.id.as_str(), PUBLICATION | FENCE))
        || r.poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::GcSiPad0V1)
}
pub(crate) fn valid_scope(r: &RecordingRequest, origin: RecordingOrigin) -> bool {
    let boundary = r.save_start.as_ref().map(|state| &state.alignment);
    let saved = match (origin, boundary) {
        (
            RecordingOrigin::ExternalSaveAlignment,
            Some(super::save_start::InstructionBoundary::DolphinPpc(boundary)),
        ) if boundary.system == "gamecube" => true,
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
        "GC SI requires the full publication and PPC classes from a saved or next VI field"
    );
    let recording_profile = crate::launch::dolphin::gc_pad_recording_profile();
    ensure!(
        runtime.system == "gamecube"
            && runtime.adapter_id == "dolphin-native"
            && runtime.execution_profile.as_ref() == Some(&recording_profile),
        "GC SI requires the managed GameCube interpreter profile"
    );
    ensure!(
        runtime.content.sha256.is_some()
            && runtime.runtime_components_sha256.is_some()
            && runtime.firmware_manifest_sha256.is_some(),
        "GC SI requires qualified media, components and firmware"
    );
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Counts {
    pub periodic: u64,
    pub direct: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Interval {
    pub first: Counts,
    pub end: Counts,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Publication {
    pub epoch: u64,
    pub index: u64,
    pub next_cpu_ordinal: u64,
    pub selector: u16,
    pub native_hi: u32,
    pub native_lo: u32,
    pub applied_hi: u32,
    pub applied_lo: u32,
    pub supplied_word: u32,
    pub replayed: bool,
}
impl Publication {
    pub(super) fn validate(
        &self,
        entry: Option<&super::recording_manifest::ControllerPollWord>,
    ) -> Result<()> {
        ensure!(
            self.selector <= 1
                && self.native_lo == self.applied_lo
                && self.supplied_word & !DIGITAL == 0
                && if let Some(entry) = entry {
                    self.replayed
                        && entry.selector == self.selector
                        && entry.controller_word == self.supplied_word
                        && self.applied_hi
                            == (self.native_hi & !(DIGITAL << 16)) | (self.supplied_word << 16)
                } else {
                    !self.replayed && self.supplied_word == 0 && self.native_hi == self.applied_hi
                },
            "GC SI source, replay value, analog data, or protected bits differ"
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "gc_si_tests.rs"]
mod tests;
