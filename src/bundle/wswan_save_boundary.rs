//! First opcode consumed after restoring a marked WonderSwan cartridge save.
use super::{
    event::EventStreamReport,
    mednafen_fetch::WS_CLASS,
    recording_manifest::{
        ControllerPollReplay, EventClassIdentity, PollReplayFormat, RuntimeIdentity,
    },
};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FENCE: &str = "wswan_save_instruction_fence";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct V30Boundary {
    pub cpu: String,
    pub content_md5: String,
    pub content_sha256: String,
    pub save_sha256: String,
    pub save_bytes: u64,
    pub source_frame: u64,
    pub source_clock_tick: u64,
    pub source_phase: String,
    pub clock_tick: u64,
    pub pc: u32,
    pub ip: u16,
    pub flags: u16,
    pub regs: [u16; 8],
    pub segments: [u16; 4],
    pub banks: [u8; 4],
    pub rep_refetch: bool,
    pub opcode: u8,
    pub content_offset: Option<u32>,
}
pub(crate) fn input_profile(
    classes: &[EventClassIdentity],
    movie: bool,
    replay: Option<&ControllerPollReplay>,
) -> bool {
    classes.len() == 6
        && [
            "frame_boundary",
            "frame_completed",
            FENCE,
            WS_CLASS,
            "wswan_keypad_latch_with_cpu",
            "wswan_keypad_latch_fence",
        ]
        .iter()
        .all(|id| classes.iter().any(|c| c.id == *id))
        && replay.is_none_or(|p| !movie && p.format == PollReplayFormat::WsKeypadV1 && p.valid())
}
impl V30Boundary {
    pub(super) fn validate(&self, frames: u64, bytes: u64, digest: &str) -> Result<()> {
        let lower = |s: &str, n| {
            super::publish::valid_hex_digest(s, n) && !s.bytes().any(|c| c.is_ascii_uppercase())
        };
        ensure!(
            self.cpu == "v30mz"
                && frames == 0
                && self.save_bytes == bytes
                && self.save_sha256 == digest
                && lower(&self.content_sha256, 32)
                && lower(&self.content_md5, 16)
                && matches!(self.source_phase.as_str(), "cpu" | "frame")
                && self.pc == ((u32::from(self.segments[1]) << 4) + u32::from(self.ip)) & 0xfffff,
            "invalid immediate WonderSwan save alignment"
        );
        Ok(())
    }
    pub(super) fn check_bytes(&self, bytes: &[u8]) -> Result<()> {
        let parked = super::wswan_saved_state::decode(bytes, None)?;
        ensure!(
            self.source_phase == parked.source_phase
                && self.source_frame == parked.source_frame
                && self.source_clock_tick == parked.source_clock_tick
                && self.content_md5 == parked.content_md5
                && self.content_sha256 == parked.content_sha256
                && self.clock_tick >= u64::from(parked.local_tick),
            "WonderSwan native save metadata differs from declaration"
        );
        // Native interrupt entry charges 32 cycles before fetching the handler.
        if self.clock_tick == u64::from(parked.local_tick) {
            ensure!(
                self.regs == parked.regs
                    && self.segments == parked.segments
                    && self.ip == parked.ip
                    && self.flags == parked.flags
                    && self.banks == parked.banks
                    && self.rep_refetch == parked.rep_refetch,
                "first V30MZ registers differ from the save at the same CPU tick"
            );
        }
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "wswan"
            && r.adapter_id == "mednafen"
            && r.content.sha256.as_deref() == Some(&self.content_sha256)
    }
    pub(super) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        ensure!(
            class == WS_CLASS
                && domain == "wswan.cpu_cycle"
                && self.clock_tick == tick
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["ip"] == self.ip
                && p["flags"] == self.flags
                && p["opcode"] == self.opcode
                && p["rep_refetch"] == self.rep_refetch
                && self
                    .regs
                    .iter()
                    .zip(["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"])
                    .all(|(n, k)| p[k] == *n)
                && self
                    .segments
                    .iter()
                    .zip(["es", "cs", "ss", "ds"])
                    .all(|(n, k)| p[k] == *n)
                && self
                    .banks
                    .iter()
                    .zip(["bank0", "bank1", "bank2", "bank3"])
                    .all(|(n, k)| p[k] == *n)
                && match self.content_offset {
                    Some(off) =>
                        p["source_kind"] == 1
                            && p["file_offset"] == off
                            && p["raw_byte"] == self.opcode,
                    None => p["source_kind"] == 0 && p["file_offset"] == 0 && p["raw_byte"] == 0,
                },
            "first restored V30MZ fetch differs from declared save alignment"
        );
        Ok(())
    }
    pub(super) fn matches_fences(
        &self,
        stream: &EventStreamReport,
        bytes: u64,
        start: u64,
        end: u64,
    ) -> bool {
        super::md_save_boundary::matches_fences(
            stream,
            bytes,
            start,
            end,
            FENCE,
            WS_CLASS,
            "wswan.cpu_cycle",
            &self.content_md5,
            &self.content_sha256,
            &self.save_sha256,
        )
    }
}
