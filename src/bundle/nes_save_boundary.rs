//! First serviced RP2A03 opcode after loading an external NES cartridge save.
use super::event::EventStreamReport;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FENCE: &str = "nes_save_instruction_fence";
pub(crate) const INSTRUCTION: &str = "nes_rp2a03_dispatch";
const CLOCK: &str = "mesen_main_cycle";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rp2a03Boundary {
    pub cpu: String,
    pub content_sha256: String,
    pub prg_offset: u32,
    pub master_tick: u64,
    pub fetch_tick: u64,
    pub fetch_master_tick: u64,
    pub runtime_components_sha256: String,
    pub save_sha256: String,
    pub native_frame: u32,
    pub clock_tick: u64,
    pub pc: u16,
    pub opcode: u8,
    pub content_offset: u32,
    pub registers: Rp2a03Registers,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rp2a03Registers {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub sp: u8,
    pub ps: u8,
}

pub(crate) fn input_profile(
    classes: &[EventClassIdentity],
    movie: bool,
    plan: Option<&super::recording_manifest::ControllerPollReplay>,
) -> bool {
    super::portable_input::saved_input_profile(
        classes,
        movie,
        plan,
        FENCE,
        &super::portable_input::NES,
        super::recording_manifest::PollReplayFormat::NesPort0V1,
    )
}

impl Rp2a03Boundary {
    pub(super) fn validate(&self, frames: u64, save: &str) -> Result<()> {
        ensure!(
            frames == 0
                && self.cpu == "rp2a03"
                && self.pc >= 0x8000
                && self.prg_offset < 255 * 0x4000
                && self.prg_offset % 0x4000 == u32::from(self.pc % 0x4000)
                && matches!(
                    self.content_offset.checked_sub(self.prg_offset),
                    Some(16 | 528)
                )
                && self.clock_tick < self.fetch_tick
                && self.fetch_tick < 1 << 53
                && self.master_tick < self.fetch_master_tick
                && self.fetch_master_tick < 1 << 53
                && self.save_sha256 == save
                && [&self.content_sha256, &self.runtime_components_sha256]
                    .into_iter()
                    .all(|s| super::publish::valid_hex_digest(s, 32)
                        && !s.bytes().any(|b| b.is_ascii_uppercase())),
            "invalid restored RP2A03 cartridge coordinate or identity"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, runtime: &RuntimeIdentity) -> bool {
        runtime.system == "nes"
            && runtime.adapter_id == "mesen2-live"
            && u64::from(self.content_offset) < runtime.content.bytes
            && runtime.content.sha256.as_deref() == Some(self.content_sha256.as_str())
            && runtime.runtime_components_sha256.as_deref()
                == Some(self.runtime_components_sha256.as_str())
    }
    pub(super) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        let regs = serde_json::to_value(&self.registers)?;
        ensure!(
            class == INSTRUCTION
                && domain == CLOCK
                && tick == self.clock_tick
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["opcode_prefix"] == self.opcode
                && regs
                    .as_object()
                    .is_some_and(|r| r.iter().all(|(k, v)| p.get(k) == Some(v))),
            "first serviced RP2A03 dispatch differs from declaration"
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
        let ([open, close], Some(first), Some(&count)) = (
            stream.save_fences.as_slice(),
            &stream.first_save_dispatch,
            stream.class_counts.get(INSTRUCTION),
        ) else {
            return false;
        };
        let same_span = |key: &str| match (open.payload[key].as_u64(), close.payload[key].as_u64())
        {
            (Some(lo), Some(hi)) => hi.checked_sub(lo) == Some(count),
            _ => false,
        };
        let pending = close.payload["pending_fetch_phase"].as_u64();
        let Some(first_count) = open.payload["native_fetch_count"].as_u64() else {
            return false;
        };
        let returned = close.payload["native_fetch_count"]
            .as_u64()
            .and_then(|n| n.checked_sub(first_count));
        let reads = close.payload["observed_reads"].as_u64();
        let returned_before_last = count.checked_sub(1);
        let pending_coordinate = close.payload["pending_pc"]
            .as_u64()
            .zip(close.payload["pending_dispatch_tick"].as_u64());
        let bus_span = match pending {
            Some(0) => {
                returned == Some(count) && reads == returned && pending_coordinate == Some((0, 0))
            }
            Some(phase @ (1 | 2)) => {
                returned_before_last.is_some()
                    && returned == returned_before_last
                    && reads
                        == if phase == 1 {
                            returned_before_last
                        } else {
                            Some(count)
                        }
                    && pending_coordinate.is_some()
                    && pending_coordinate == stream.last_mesen_save_dispatch
            }
            _ => false,
        };
        stream.class_counts.get(FENCE) == Some(&2)
            && reads.is_some_and(|n| n > 0)
            && count > 0
            && start == u64::from(self.native_frame)
            && open.sequence == 1
            && first.sequence == 2 + u64::from(stream.class_counts.contains_key(super::portable_input::NES.fence))
            && close.sequence.checked_add(2) == Some(stream.records)
            && first.sequence < close.sequence
            && open.frame == start
            && close.frame.checked_add(1) == Some(end)
            && open.clock.tick == self.clock_tick
            && close.clock.tick >= self.fetch_tick
            && open.payload["native_master_tick"] == self.master_tick
            && close.payload["native_master_tick"].as_u64().is_some_and(|t| t >= self.fetch_master_tick)
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == 0
            && close.payload["ordinal"] == count
            && same_span("native_count")
            && bus_span
            && open.payload["pending_fetch_phase"] == 0 && open.payload["pending_pc"] == 0
            && open.payload["pending_dispatch_tick"] == 0 && open.payload["observed_reads"] == 0
            && open.payload["native_frame"] == self.native_frame
            // The display callback can fall on either side of the native frame increment.
            && close.payload["native_frame"].as_u64().is_some_and(|n| n == close.frame || n == end)
            && [open, close].iter().all(|event| {
                event.class == FENCE
                    && event.clock.domain == CLOCK
                    && event.payload["epoch"] == first.payload["epoch"]
                    && event.payload["opcode"] == self.opcode
                    && event.payload["content_offset"] == self.content_offset
                    && event.payload["prg_offset"] == self.prg_offset
                    && event.payload["fetch_tick"] == self.fetch_tick
                    && event.payload["fetch_master_tick"] == self.fetch_master_tick
                    && event.payload["save_bytes"] == bytes
                    && event.payload["save_sha256"] == self.save_sha256
                    && event.payload["content_sha256"] == self.content_sha256
                    && event.payload["runtime_components_sha256"] == self.runtime_components_sha256
            })
    }
}
