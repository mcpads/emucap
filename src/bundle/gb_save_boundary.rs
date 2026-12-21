//! First serviced SM83 cartridge opcode after loading an external Game Boy save.
use super::event::EventStreamReport;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FENCE: &str = "gb_save_instruction_fence";
pub(crate) const INSTRUCTION: &str = "gb_sm83_dispatch";
const CLOCK: &str = "mesen_main_cycle";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sm83Boundary {
    pub cpu: String,
    pub content_sha256: String,
    pub bios_sha256: String,
    pub runtime_components_sha256: String,
    pub save_sha256: String,
    pub native_frame: u32,
    pub clock_tick: u64,
    pub pc: u16,
    pub opcode: u8,
    pub content_offset: u32,
    pub key1: u8,
    pub registers: Sm83Registers,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sm83Registers {
    pub a: u8,
    pub flags: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
    pub e: u8,
    pub h: u8,
    pub l: u8,
    pub sp: u16,
    pub halt_counter: u16,
    pub ime: bool,
    pub ei_pending: bool,
    pub halt_bug: bool,
    pub stopped: bool,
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
        &super::portable_input::GB,
        super::recording_manifest::PollReplayFormat::GbP1V1,
    )
}

impl Sm83Boundary {
    pub(super) fn validate(&self, frames: u64, save: &str) -> Result<()> {
        ensure!(
            frames == 0
                && self.cpu == "sm83"
                && self.pc < 0x8000
                && self.content_offset < 8 * 1024 * 1024
                && self.content_offset % 0x4000 == u32::from(self.pc % 0x4000)
                && self.clock_tick < 1 << 53
                && self.registers.flags & 15 == 0
                && self.save_sha256 == save
                && [
                    &self.content_sha256,
                    &self.bios_sha256,
                    &self.runtime_components_sha256
                ]
                .into_iter()
                .all(|s| super::publish::valid_hex_digest(s, 32)
                    && !s.bytes().any(|b| b.is_ascii_uppercase())),
            "invalid restored SM83 cartridge coordinate or identity"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, runtime: &RuntimeIdentity) -> bool {
        matches!(runtime.system.as_str(), "gb" | "gbc")
            && runtime.adapter_id == "mesen2-live"
            && u64::from(self.content_offset) < runtime.content.bytes
            && runtime.content.sha256.as_deref() == Some(self.content_sha256.as_str())
            && runtime.firmware_manifest_sha256.as_deref() == Some(self.bios_sha256.as_str())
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
            "first serviced SM83 dispatch differs from declaration"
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
        stream.class_counts.get(FENCE) == Some(&2)
            && count > 0
            && start == u64::from(self.native_frame)
            && open.sequence == 1
            && first.sequence
                == if stream
                    .class_counts
                    .contains_key(super::portable_input::GB.fence)
                {
                    3
                } else {
                    2
                }
            && close.sequence.checked_add(2) == Some(stream.records)
            && first.sequence < close.sequence
            && open.frame == start
            && close.frame.checked_add(1) == Some(end)
            && open.clock.tick == self.clock_tick
            && close.clock.tick >= open.clock.tick
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == 0
            && close.payload["ordinal"] == count
            && same_span("native_count")
            && same_span("native_fetch_count")
            && open.payload["native_frame"] == self.native_frame
            // The display callback can fall on either side of the native frame increment.
            && close.payload["native_frame"].as_u64().is_some_and(|n| n == close.frame || n == end)
            && [open, close].iter().all(|event| {
                event.class == FENCE
                    && event.clock.domain == CLOCK
                    && event.payload["epoch"] == first.payload["epoch"]
                    && event.payload["opcode"] == self.opcode
                    && event.payload["content_offset"] == self.content_offset
                    && event.payload["key1"] == self.key1
                    && event.payload["save_bytes"] == bytes
                    && event.payload["save_sha256"] == self.save_sha256
                    && event.payload["content_sha256"] == self.content_sha256
                    && event.payload["bios_sha256"] == self.bios_sha256
                    && event.payload["runtime_components_sha256"] == self.runtime_components_sha256
            })
    }
}
