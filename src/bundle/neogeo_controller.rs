//! Main 68000 guest controller reads under MAME’s Neo Geo driver.
use super::neogeo_save_boundary;
use super::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin, RecordingRequest,
    RuntimeIdentity,
};
use anyhow::{ensure, Result};

pub(crate) const READ: &str = "neogeo_controller_read";
pub(crate) const FENCE: &str = "neogeo_controller_read_fence";
pub(crate) const CLOCK: &str = "mame.device_execute";
pub(crate) const FRAME_FENCE: &str = "neogeo_m68k_instruction_fence";

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        neogeo_save_boundary::CPU,
        if saved {
            neogeo_save_boundary::FENCE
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
            .all(|id| ids.iter().any(|c| c.id == *id))
}
pub(crate) fn selected(ids: &[EventClassIdentity]) -> bool {
    matches_profile(ids, false) || matches_profile(ids, true)
}

pub(crate) fn valid_plan(plan: Option<&ControllerPollReplay>) -> bool {
    plan.is_none_or(|p| p.format == PollReplayFormat::NeoGeoControllerV1 && p.valid())
}

pub(crate) fn saved_profile(
    ids: &[EventClassIdentity],
    plan: Option<&ControllerPollReplay>,
) -> bool {
    (neogeo_save_boundary::profile(ids) && plan.is_none())
        || (matches_profile(ids, true) && valid_plan(plan))
}

pub(crate) fn request_selected(r: &RecordingRequest) -> bool {
    r.event_classes
        .iter()
        .any(|c| matches!(c.id.as_str(), READ | FENCE))
        || r.poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::NeoGeoControllerV1)
}
pub(crate) fn valid_scope(r: &RecordingRequest, origin: RecordingOrigin) -> bool {
    let saved = origin == RecordingOrigin::ExternalSaveAlignment;
    let save_matches = match origin {
        RecordingOrigin::ExternalSaveAlignment => r.save_start.as_ref().is_some_and(|s| {
            matches!(
                s.alignment,
                super::save_start::InstructionBoundary::NeoM68k(_)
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
        ensure!(
            valid_scope(r, origin)
                && matches!(runtime.system.as_str(),"neogeo_mvs"|"neogeo_aes"|"neogeo_cd")
                && valid_machine_plan(&runtime.system,r.poll_replay.as_ref())
                && runtime.adapter_id == "mame-neogeo-rust-gdb"
                && runtime.firmware_manifest_sha256.is_some() && runtime.loaded_rom_regions_sha256.is_some(),
            "Neo Geo controller coverage requires a qualified main 68000 profile at a marked save or native screen boundary"
        );
    }
    Ok(())
}

pub(crate) fn word_valid(selector: u16, word: u32) -> bool {
    match selector {
        0 | 1 => word & !0xff00 == 0,
        2 => word & !0x0f00 == 0,
        _ => false,
    }
}

fn mask(system: &str, selector: u16) -> Option<u16> {
    match (system, selector) {
        ("neogeo_mvs" | "neogeo_aes" | "neogeo_cd", 0 | 1) => Some(0xff00),
        ("neogeo_mvs", 2) => Some(0x0500),
        ("neogeo_aes" | "neogeo_cd", 2) => Some(0x0f00),
        _ => None,
    }
}

pub(crate) const HASH_DOMAIN: &[u8] = b"emucap-neogeo-controller-reads-v1\0";

#[derive(Debug, Copy, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Read {
    pub epoch: u64,
    pub index: u64,
    pub next_cpu_ordinal: u64,
    pub address: u32,
    pub selector: u16,
    pub mem_mask: u16,
    pub replay_mask: u16,
    pub native_word: u16,
    pub supplied_word: u16,
    pub applied_word: u16,
    pub replayed: bool,
}
impl Read {
    pub(crate) fn validate(
        &self,
        system: &str,
        entry: Option<&super::recording_manifest::ControllerPollWord>,
    ) -> Result<()> {
        ensure!(
            read_mask(system, self.address, self.selector, self.mem_mask) == Some(self.replay_mask),
            "invalid Neo Geo read address, selector, or bus lanes"
        );
        ensure!(
            if let Some(e) = entry {
                self.replayed
                    && e.selector == self.selector
                    && e.controller_word == u32::from(self.supplied_word)
                    && self.supplied_word & !self.replay_mask == 0
                    && self.applied_word
                        == (self.native_word & !self.replay_mask) | self.supplied_word
            } else {
                !self.replayed && self.supplied_word == 0 && self.applied_word == self.native_word
            },
            "Neo Geo native controller read disagrees with replay or preserved bits"
        );
        Ok(())
    }
}

pub(crate) fn valid_machine_plan(system: &str, plan: Option<&ControllerPollReplay>) -> bool {
    mask(system, 0).is_some()
        && valid_plan(plan)
        && plan.is_none_or(|p| {
            p.entries.iter().all(|entry| {
                mask(system, entry.selector)
                    .is_some_and(|m| entry.controller_word & !u32::from(m) == 0)
            })
        })
}

pub(crate) fn read_mask(system: &str, address: u32, selector: u16, mem_mask: u16) -> Option<u16> {
    let mask = mask(system, selector)?;
    let base = [0x300000, 0x340000, 0x380000][usize::from(selector)];
    ((base..base + 0x20000).contains(&address)
        && address & 1 == 0
        && !(system == "neogeo_mvs" && selector == 0 && address & 0x80 != 0)
        && matches!(mem_mask, 0xff00 | 0xffff))
    .then_some(mask)
}

#[cfg(test)]
#[path = "neogeo_controller_tests.rs"]
mod tests;
