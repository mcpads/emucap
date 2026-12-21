//! First EE dispatch after the native loader transfers control to a standalone PS2 ELF.
use super::event::EventEnvelope;
use super::instruction_block::{self, Schema};
use super::instruction_trace::{number, InstructionProfile};
use super::recording_manifest::{RecordingManifest, RecordingOrigin};
use anyhow::{ensure, Context, Result};

pub const CPU: &str = "ps2_ee_instruction_block";
pub const FENCE: &str = "ps2_ee_elf_entry_fence";

pub const BIOS_FENCE: &str = "ps2_ee_bios_reset_fence";

pub(super) fn profile(m: &RecordingManifest) -> Result<InstructionProfile> {
    let r = &m.runtime;
    let q = &m.request;
    let bios = q.event_classes.iter().any(|c| c.id == BIOS_FENCE);
    let fence = if bios { BIOS_FENCE } else { FENCE };
    let classes = ["frame_boundary", CPU, fence, "frame_completed"];
    let profile = if bios {
        crate::launch::pcsx2::bios_reset_profile()
    } else {
        crate::launch::pcsx2::elf_entry_profile()
    };
    ensure!(
        m.scope.origin
            == (if bios {
                RecordingOrigin::ResetRelease
            } else {
                RecordingOrigin::LaunchFirstInstruction
            })
            && (!bios || m.scope.f_start == 0)
            && r.system == "ps2"
            && r.adapter_id == "pcsx2-rust-pine"
            && r.execution_profile.as_ref() == Some(&profile)
            && r.content.bytes > 0
            && r.content
                .sha256
                .as_deref()
                .is_some_and(|v| super::publish::valid_hex_digest(v, 32))
            && (bios
                || r.content
                    .path_hint
                    .as_deref()
                    .and_then(|s| std::path::Path::new(s).extension())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("elf")))
            && r.firmware_manifest_sha256
                .as_deref()
                .is_some_and(|v| super::publish::valid_hex_digest(v, 32)),
        "PS2 loader entry needs an identified standalone ELF, BIOS and interpreter profile"
    );
    ensure!(
        q.event_classes.len() == classes.len()
            && classes
                .iter()
                .all(|id| q.event_classes.iter().any(|c| c.id == *id))
            && q.warmup_frames == 0
            && q.save_start.is_none()
            && q.initial_state.is_none()
            && q.input_movie.is_none()
            && q.poll_replay.is_none()
            && q.event_arming.is_empty()
            && q.event_filters.is_empty()
            && q.start_on.is_none()
            && q.stop_on.is_none(),
        "unexpected PS2 loader entry request"
    );
    Ok(InstructionProfile {
        cpu: "ee",
        class: CPU,
        fence: Some(fence),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pc: u32,
    opcode: u32,
    frame: u64,
    ordinal: u64,
    tick: u64,
}

impl Entry {
    pub(super) fn observe_fence(
        slot: &mut Option<Self>,
        event: &EventEnvelope,
        closing: bool,
        first_seen: bool,
        media: Option<&str>,
    ) -> Result<()> {
        let entry = Self {
            pc: number(event, "entry_pc")?.try_into()?,
            opcode: number(event, "entry_opcode")?.try_into()?,
            frame: number(event, "entry_frame")?,
            ordinal: number(event, "entry_ordinal")?,
            tick: number(event, "entry_tick")?,
        };
        let identity_matches = if event.class == BIOS_FENCE {
            use sha2::{Digest, Sha256};
            let raw = hex::decode(
                event.payload["firmware_members_le"]
                    .as_str()
                    .context("missing PS2 firmware members")?,
            )?;
            ensure!(raw.len() <= 512, "oversize PS2 BIOS manifest");
            let members: std::collections::BTreeMap<String, String> = serde_json::from_slice(&raw)?;
            ensure!(
                serde_json::to_vec(&members)? == raw
                    && members.contains_key("bios")
                    && members.iter().all(|(name, sha)| matches!(
                        name.as_str(),
                        "bios" | "nvm" | "mec" | "rom1" | "rom2"
                    ) && super::publish::valid_hex_digest(
                        sha, 32
                    )),
                "invalid PS2 BIOS member manifest"
            );
            media == Some(hex::encode(Sha256::digest(&raw)).as_str())
                && entry.pc == 0xbfc00000
                && entry.ordinal == 0
                && entry.frame == 0
                && entry.tick == 0
        } else {
            event.payload["elf_sha256"].as_str() == media
                && event.payload["initial_partial_frame"].as_bool() == Some(!closing)
        };
        ensure!(
            entry.pc.is_multiple_of(4)
                && number(event, "epoch")? > 0
                && media.is_some()
                && identity_matches,
            "PS2 entry fence media, alignment, epoch or phase mismatch"
        );
        if closing {
            ensure!(
                first_seen && slot.as_ref() == Some(&entry),
                "PS2 entry missing its first dispatch or closing declaration changed"
            );
        } else {
            ensure!(
                slot.is_none()
                    && entry.frame == event.frame
                    && entry.ordinal == number(event, "ordinal")?
                    && entry.tick == event.clock.tick,
                "PS2 ELF entry differs from the opening native coordinates"
            );
            *slot = Some(entry);
        }
        Ok(())
    }

    pub(super) fn check_first(&self, event: &EventEnvelope) -> Result<()> {
        let raw = hex::decode(
            event.payload["block_hex"]
                .as_str()
                .context("missing EE entry block")?,
        )?;
        let h = instruction_block::header(Schema::EmotionEngine, &raw)?;
        // EIB1 starts each block with a full EE state. Its first three 64-bit cells
        // hold virtual PC, fetched opcode and branch-delay status.
        let state = &raw[instruction_block::HEADER_BYTES..];
        let word = |i: usize| u64::from_le_bytes(state[i * 8..i * 8 + 8].try_into().unwrap());
        if self.pc == 0xbfc0_0000 {
            // EE cell 72 starts CP0. cpuReset installs Status.BEV/ERL and the R5900 PRId.
            ensure!(
                word(72 + 12) == 0x7040_0004 && word(72 + 15) == 0x2e20,
                "first EE BIOS dispatch lacks the native reset Status or PRId"
            );
        }
        ensure!(
            h.ordinal == self.ordinal
                && h.tick == self.tick
                && event.frame == self.frame
                && event.clock.tick == self.tick
                && word(0) == u64::from(self.pc)
                && word(1) == u64::from(self.opcode)
                && word(2) == 0,
            "first decoded EE dispatch differs from the native ELF loader entry"
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "ps2_elf_entry_tests.rs"]
mod tests;
