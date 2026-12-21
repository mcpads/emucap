//! Immediate HuC6280 dispatch from a hash-bound completed HuCard frame.
#[path = "pce_saved_registers.rs"]
pub(super) mod saved_registers;
use super::event::EventStreamReport;
use super::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RuntimeIdentity,
};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FENCE: &str = "pce_save_instruction_fence";
pub(crate) const INSTRUCTION: &str = "pce_cpu_instruction";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HuC6280Boundary {
    pub cpu: String,
    pub content_md5: String,
    pub content_sha256: String,
    pub save_sha256: String,
    pub clock_tick: u64,
    pub pc: u16,
    pub physical: u32,
    pub opcode: u8,
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub s: u8,
    pub p: u8,
    pub speed: u8,
    pub mpr: [u8; 8],
}
pub(crate) fn input_profile(
    classes: &[EventClassIdentity],
    movie: bool,
    plan: Option<&ControllerPollReplay>,
) -> bool {
    classes.len() == 6
        && [
            "frame_boundary",
            "frame_completed",
            INSTRUCTION,
            FENCE,
            "pce_controller_poll_with_cpu",
            "pce_controller_poll_fence",
        ]
        .iter()
        .all(|id| classes.iter().any(|c| c.id == *id))
        && plan.is_none_or(|p| !movie && p.format == PollReplayFormat::PcePort0V1 && p.valid())
}
impl HuC6280Boundary {
    pub(super) fn validate(&self, frames: u64, save: &str) -> Result<()> {
        let lower = |s: &str, n| {
            super::publish::valid_hex_digest(s, n) && !s.bytes().any(|c| c.is_ascii_uppercase())
        };
        ensure!(
            frames == 0
                && self.cpu == "huc6280"
                && self.speed <= 1
                && self.physical
                    == ((u32::from(self.mpr[usize::from(self.pc >> 13)]) << 13)
                        | (u32::from(self.pc) & 0x1fff)),
            "invalid immediate HuC6280 boundary or MPR mapping"
        );
        ensure!(
            self.save_sha256 == save
                && lower(&self.content_md5, 16)
                && lower(&self.content_sha256, 32),
            "invalid HuCard save or content identity"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "pce"
            && r.adapter_id == "mednafen"
            && r.content.sha256.as_deref() == Some(self.content_sha256.as_str())
    }
    pub(super) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        ensure!(
            class == INSTRUCTION
                && domain == "pce.master_clock"
                && self.clock_tick == tick
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["opcode"] == self.opcode
                && p["physical"] == self.physical
                && p["a"] == self.a
                && p["x"] == self.x
                && p["y"] == self.y
                && p["s"] == self.s
                && p["p"] == self.p
                && p["speed"] == self.speed
                && self
                    .mpr
                    .iter()
                    .enumerate()
                    .all(|(i, n)| p[format!("mpr{i}")] == *n),
            "first native HuC6280 dispatch differs from the declared save alignment"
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
        if !stream
            .save_fences
            .first()
            .is_some_and(|f| f.clock.tick == self.clock_tick)
        {
            return false;
        }
        super::md_save_boundary::matches_fences(
            stream,
            bytes,
            start,
            end,
            FENCE,
            INSTRUCTION,
            "pce.master_clock",
            &self.content_md5,
            &self.content_sha256,
            &self.save_sha256,
        )
    }
}
