//! First ARM7 instruction after restoring a native GBA save.
use super::event::EventStreamReport;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FENCE: &str = "gba_save_instruction_fence";
pub(crate) const INSTRUCTION: &str = "gba_arm7tdmi_dispatch";
const CLOCK: &str = "mesen_main_cycle";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Arm7Boundary {
    pub cpu: String,
    pub content_sha256: String,
    pub bios_sha256: String,
    pub runtime_components_sha256: String,
    pub save_sha256: String,
    pub clock_tick: u64,
    pub native_frame: u32,
    pub pc: u32,
    pub width: u8,
    pub opcode: u32,
    pub registers: Arm7Registers,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Arm7Registers {
    pub r0: u32,
    pub r1: u32,
    pub r2: u32,
    pub r3: u32,
    pub r4: u32,
    pub r5: u32,
    pub r6: u32,
    pub r7: u32,
    pub r8: u32,
    pub r9: u32,
    pub r10: u32,
    pub r11: u32,
    pub r12: u32,
    pub r13: u32,
    pub r14: u32,
    pub r15: u32,
    pub cpsr: u32,
    pub spsr: u32,
    pub r8_usr: u32,
    pub r9_usr: u32,
    pub r10_usr: u32,
    pub r11_usr: u32,
    pub r12_usr: u32,
    pub r13_usr: u32,
    pub r14_usr: u32,
    pub r8_fiq: u32,
    pub r9_fiq: u32,
    pub r10_fiq: u32,
    pub r11_fiq: u32,
    pub r12_fiq: u32,
    pub r13_fiq: u32,
    pub r14_fiq: u32,
    pub r13_svc: u32,
    pub r14_svc: u32,
    pub r13_irq: u32,
    pub r14_irq: u32,
    pub r13_abt: u32,
    pub r14_abt: u32,
    pub r13_und: u32,
    pub r14_und: u32,
    pub spsr_fiq: u32,
    pub spsr_svc: u32,
    pub spsr_irq: u32,
    pub spsr_abt: u32,
    pub spsr_und: u32,
    pub spsr_valid: bool,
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
        &super::portable_input::GBA,
        super::recording_manifest::PollReplayFormat::GbaKeyinputV1,
    )
}

impl Arm7Boundary {
    pub(super) fn validate(&self, frames: u64, save: &str) -> Result<()> {
        let regs = &self.registers;
        let thumb = regs.cpsr & 0x20 != 0;
        let mode = regs.cpsr & 31;
        ensure!(
            frames == 0
                && self.cpu == "arm7tdmi"
                && self.clock_tick < 1 << 53
                && self.width == if thumb { 2 } else { 4 }
                && self.pc.is_multiple_of(u32::from(self.width))
                && (!thumb || self.opcode <= 0xffff)
                && matches!(mode, 0x10..=0x13 | 0x17 | 0x1b | 0x1f)
                && regs.spsr_valid != matches!(mode, 0x10 | 0x1f),
            "invalid restored ARM7 mode, opcode width or coordinate"
        );
        ensure!(
            self.save_sha256 == save
                && [
                    &self.content_sha256,
                    &self.bios_sha256,
                    &self.runtime_components_sha256
                ]
                .into_iter()
                .all(|s| super::publish::valid_hex_digest(s, 32)
                    && !s.bytes().any(|b| b.is_ascii_uppercase())),
            "invalid GBA cartridge, BIOS, runtime or save identity"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "gba"
            && r.adapter_id == "mesen2-live"
            && r.content.sha256.as_deref() == Some(self.content_sha256.as_str())
            && r.firmware_manifest_sha256.as_deref() == Some(self.bios_sha256.as_str())
            && r.runtime_components_sha256.as_deref()
                == Some(self.runtime_components_sha256.as_str())
    }
    pub(super) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        let registers = serde_json::to_value(&self.registers)?;
        ensure!(
            class == INSTRUCTION
                && domain == CLOCK
                && tick == self.clock_tick
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["width"] == self.width
                && p["opcode"] == self.opcode
                && registers
                    .as_object()
                    .is_some_and(|r| r.iter().all(|(k, v)| p.get(k) == Some(v))),
            "first restored GBA pipeline or ARM7 registers differ from declaration"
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
        let Some(frames) = end.checked_sub(start) else {
            return false;
        };
        let closing_frame = close.payload["native_frame"].as_u64();
        let expected = u64::from(self.native_frame).checked_add(frames);
        stream.class_counts.get(FENCE) == Some(&2)
            && start == u64::from(self.native_frame)
            && count > 0
            && open.sequence == 1
            && close.sequence.checked_add(2) == Some(stream.records)
            && open.frame == start
            && close.frame.checked_add(1) == Some(end)
            && open.sequence < first.sequence
            && first.sequence < close.sequence
            && open.clock.tick == self.clock_tick
            && close.clock.tick >= open.clock.tick
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == 0
            && open.payload["restored_dispatch_count"] == 0
            && close.payload["ordinal"] == count
            && close.payload["restored_dispatch_count"] == count
            && open.payload["native_count"]
                .as_u64()
                .and_then(|n| n.checked_add(count))
                == close.payload["native_count"].as_u64()
            && open.payload["native_frame"] == self.native_frame
            && expected
                .is_some_and(|n| closing_frame == Some(n) || closing_frame == n.checked_sub(1))
            && [open, close].into_iter().all(|e| {
                e.class == FENCE
                    && e.clock.domain == CLOCK
                    && e.payload["epoch"] == first.payload["epoch"]
                    && e.payload["save_bytes"] == bytes
                    && e.payload["save_sha256"] == self.save_sha256
                    && e.payload["content_sha256"] == self.content_sha256
                    && e.payload["bios_sha256"] == self.bios_sha256
                    && e.payload["runtime_components_sha256"] == self.runtime_components_sha256
            })
    }
}
