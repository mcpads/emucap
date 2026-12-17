//! NP2kai's PC-98 firmware reset vector after pccore_reset, before IA-32 dispatch.
use super::event::EventEnvelope;
use super::instruction_trace::{number, InstructionProfile};
use super::np2kai_save_boundary::{CLOCK, CPU};
use super::recording_manifest::{RecordingManifest, RecordingOrigin};
use crate::launch::np2kai::{REPEATABLE_CONDITIONS_SHA256, REPEATABLE_PROFILE_ID};
use anyhow::{ensure, Result};

pub(super) const UPSTREAM: &str = "5939e0c6d5985c4c08fc70f289a83290e5d3e6f7";
pub(super) const PATCHSET_0019: &str =
    "9f65c6a523014682c415bc74cbfe77fdded2f656c4d5640ea4ddd7bf72d8681f";

pub const FENCE: &str = "pc98_np2kai_ia32_launch_fence";
pub(super) const ENTRY_PC: u64 = 0x000f_fff0;

pub(super) fn profile(m: &RecordingManifest) -> Result<InstructionProfile> {
    let r = &m.request;
    let runtime = &m.runtime;
    let classes = ["frame_boundary", FENCE, CPU, "frame_completed"];
    ensure!(
        m.scope.origin == RecordingOrigin::LaunchFirstInstruction
            && m.scope.f_start == 0
            && runtime.system == "pc98"
            && runtime.adapter_id == "np2kai-libretro"
            && runtime
                .execution_profile
                .as_ref()
                .is_some_and(|profile| profile.id == REPEATABLE_PROFILE_ID
                    && profile.conditions_sha256 == REPEATABLE_CONDITIONS_SHA256)
            && runtime.content.sha256.is_some()
            && runtime.firmware_manifest_sha256.is_some()
            && super::publish::valid_hex_digest(&runtime.emulator_build, 32)
            && runtime.emulator_upstream_revision == UPSTREAM
            && matches!(
                runtime.emulator_patchset_sha256.as_str(),
                PATCHSET_0019 | super::np2kai_reset_stream::PATCHSET
            ),
        "NP2kai launch requires the identified fixed-calendar PC-98 profile"
    );
    ensure!(
        r.event_classes.len() == classes.len()
            && classes
                .iter()
                .all(|id| r.event_classes.iter().any(|c| c.id == *id))
            && r.warmup_frames == 0
            && r.save_start.is_none()
            && r.initial_state.is_none()
            && r.input_movie.is_none()
            && r.poll_replay.is_none()
            && r.event_arming.is_empty()
            && r.event_filters.is_empty()
            && r.start_on.is_none()
            && r.stop_on.is_none(),
        "unexpected NP2kai launch request scope"
    );
    Ok(InstructionProfile {
        cpu: "i386",
        class: CPU,
        fence: Some(FENCE),
    })
}

pub(super) fn check_fence(event: &EventEnvelope, closing: bool, first_seen: bool) -> Result<()> {
    ensure!(
        event.clock.domain == CLOCK
            && number(event, "entry_pc")? == ENTRY_PC
            && number(event, "epoch")? > 0
            && event.payload["initial_partial_frame"].as_bool() == Some(!closing),
        "invalid NP2kai launch fence"
    );
    if closing {
        ensure!(first_seen, "missing first PC-98 firmware instruction");
    } else {
        ensure!(
            event.frame == 0 && event.clock.tick == 0 && number(event, "ordinal")? == 0,
            "late NP2kai launch fence"
        );
    }
    Ok(())
}

pub(super) fn check_first(event: &EventEnvelope) -> Result<()> {
    ensure!(
        event.frame == 0
            && event.clock.domain == CLOCK
            && event.clock.tick == 0
            && number(event, "ordinal")? == 0
            && number(event, "pc")? == ENTRY_PC
            && number(event, "cs")? == 0xf000
            && number(event, "cs_base")? == 0xf0000
            && number(event, "eip")? == 0xfff0
            && number(event, "fetched_mask")? & 1 == 1,
        "first NP2kai decoder row differs from the PC-98 firmware reset vector"
    );
    Ok(())
}

#[cfg(test)]
#[path = "np2kai_launch_tests.rs"]
mod tests;
