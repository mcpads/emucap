//! Managed BIOS vector boot on the initial MAME device-reset notification.
use super::instruction_trace::InstructionProfile;
use super::recording_manifest::{RecordingManifest, RecordingOrigin};
use anyhow::{ensure, Result};
pub const BLOCK: &str = "neogeo_m68k_instruction_block";
pub const FENCE: &str = "neogeo_m68k_launch_fence";
pub(super) fn profile(m: &RecordingManifest) -> Result<InstructionProfile> {
    let r = &m.runtime;
    let q = &m.request;
    let cold = q.event_classes.iter().any(|c| c.id == FENCE);
    let fence = if cold {
        FENCE
    } else {
        "neogeo_m68k_instruction_fence"
    };
    let class = if q.event_classes.iter().any(|c| c.id == BLOCK) {
        BLOCK
    } else {
        "neogeo_m68k_instruction"
    };
    let classes = ["frame_boundary", fence, class, "frame_completed"];
    ensure!(
        matches!(r.system.as_str(), "neogeo_aes" | "neogeo_mvs" | "neogeo_cd")
            && matches!(
                r.emulator_patchset_sha256.as_str(),
                "a9834beb7b2f5f7d998c844a472b687767bdbd924b6cb1c4daba9520233b2f4a"
                    | "65961f3f4b6a6df8222c57f1995c0e8de851a2d67daa00c211afeb170ab38293"
            )
            && r.adapter_id == "mame-neogeo-rust-gdb"
            && r.firmware_manifest_sha256.is_some()
            && r.loaded_rom_regions_sha256.is_some()
            && r.content.sha256.is_some()
            && if cold {
                m.scope.f_start == 0 && m.scope.origin == RecordingOrigin::LaunchFirstInstruction
            } else {
                m.scope.origin == RecordingOrigin::NextFrameBoundary
            }
            && q.event_classes.len() == 4
            && classes
                .iter()
                .all(|id| q.event_classes.iter().any(|c| c.id == *id))
            && q.start_on.is_none()
            && q.stop_on.is_none()
            && q.warmup_frames == 0
            && q.event_arming.is_empty()
            && q.event_filters.is_empty()
            && q.poll_replay.is_none()
            && q.save_start.is_none()
            && q.initial_state.is_none()
            && q.input_movie.is_none(),
        "unqualified Neo Geo cold reset-vector profile"
    );
    Ok(InstructionProfile {
        cpu: "m68000",
        class,
        fence: Some(fence),
    })
}

use super::event::EventEnvelope;
use anyhow::Context;

fn number(event: &EventEnvelope, key: &str) -> Result<u64> {
    event
        .payload
        .get(key)
        .and_then(|v| v.as_u64())
        .with_context(|| format!("missing Neo Geo {key}"))
}

pub(super) fn check_fence(
    event: &EventEnvelope,
    closing: bool,
    seen: bool,
    epoch: u64,
    ordinal: u64,
    launch_pc: &mut Option<u64>,
    launch_sp: &mut Option<u64>,
) -> Result<()> {
    let (pc, sp) = (number(event, "reset_pc")?, number(event, "reset_sp")?);
    ensure!(
        epoch == 1 && pc % 2 == 0 && sp % 2 == 0 && event.clock.domain == "mame.device_execute",
        "incorrect Neo Geo vector basis"
    );
    if closing {
        ensure!(
            *launch_pc == Some(pc) && *launch_sp == Some(sp) && seen,
            "Neo Geo reset vector differs across fences"
        );
    } else {
        ensure!(
            event.frame == 0 && ordinal == 0 && event.clock.tick == 0,
            "late Neo Geo reset coordinate"
        );
        *launch_pc = Some(pc);
        *launch_sp = Some(sp);
    }
    Ok(())
}

pub(super) fn check_first(
    event: &EventEnvelope,
    ordinal: u64,
    pc: u64,
    sp: Option<u64>,
) -> Result<()> {
    let (actual_pc, stack, sr) = if event.class == BLOCK {
        let hex = event.payload["block_hex"]
            .as_str()
            .context("missing M68000 packed bytes")?;
        let initial = hex::decode(hex.get(48..216).context("truncated M68000 initial state")?)?;
        let cell =
            |i: usize| u32::from_le_bytes(initial[4 * i..4 * i + 4].try_into().unwrap()) as u64;
        (cell(0), cell(18), cell(2))
    } else {
        (
            number(event, "pc")?,
            number(event, "a7")?,
            number(event, "sr")?,
        )
    };
    ensure!(
        ordinal == 0
            && actual_pc == pc
            && sp == Some(stack)
            && sr == 0x2700
            && event.clock.tick == 34,
        "first 68000 dispatch differs from reset vector and supervisor stack"
    );
    Ok(())
}
