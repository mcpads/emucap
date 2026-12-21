//! The restored pipelines and the first instruction actually dispatched after restore.
use super::event::EventStreamReport;
use super::nds_saved_state::SchedulerBoundary;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const OP: &str = "nds_scheduler_instruction";
pub(crate) const FENCE: &str = "nds_scheduler_instruction_fence";
pub(crate) const CLOCK: &str = "desmume.dispatch_order";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FirstDispatch {
    pub cpu_id: u8,
    pub cpu_tick: u64,
    pub pc: u32,
    pub opcode: u32,
    pub width: u32,
    pub cpsr: u32,
    pub registers: [u32; 16],
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NdsAlignment {
    pub saved_scheduler: SchedulerBoundary,
    pub first_dispatch: FirstDispatch,
}

pub(crate) fn profile(classes: &[EventClassIdentity]) -> bool {
    let has = |id| classes.iter().any(|c| c.id == id);
    ["frame_boundary", "frame_completed", OP, FENCE]
        .into_iter()
        .all(has)
        && (classes.len() == 4
            || (classes.len() == 6
                && has(super::nds_key_input::READ)
                && has(super::nds_key_input::FENCE)))
}
impl NdsAlignment {
    pub(super) fn validate(&self, frames: u64) -> Result<()> {
        let b = &self.saved_scheduler;
        let f = &self.first_dispatch;
        ensure!(
            frames == 0
                && f.cpu_id < 2
                && b.cartridge_bytes > 0
                && [
                    &b.content_sha256,
                    &b.firmware_manifest_sha256,
                    &b.arm9.cpu_chunk_sha256,
                    &b.arm7.cpu_chunk_sha256
                ]
                .into_iter()
                .all(|s| super::publish::valid_hex_digest(s, 32))
                && f.width == if f.cpsr & 32 == 0 { 4 } else { 2 }
                && f.pc.is_multiple_of(f.width)
                && (f.width == 4 || f.opcode <= u16::MAX.into())
                && f.cpu_tick >= [b.arm9_tick, b.arm7_tick][usize::from(f.cpu_id)],
            "invalid restored DS scheduler or first dispatch declaration"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        let b = &self.saved_scheduler;
        r.system == "nds"
            && r.adapter_id == "desmume-nds-rust-gdb"
            && r.content.sha256.as_deref() == Some(b.content_sha256.as_str())
            && r.content.bytes == u64::from(b.cartridge_bytes)
            && r.firmware_manifest_sha256.as_deref() == Some(b.firmware_manifest_sha256.as_str())
    }
    pub(super) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        let f = &self.first_dispatch;
        ensure!(
            class == OP
                && domain == CLOCK
                && p["ordinal"] == tick
                && p["cpu_id"] == f.cpu_id
                && p["cpu_tick"] == f.cpu_tick
                && p["pc"] == f.pc
                && p["opcode"] == f.opcode
                && p["width"] == f.width
                && p["cpsr"] == f.cpsr
                && f.registers
                    .iter()
                    .enumerate()
                    .all(|(i, v)| p[format!("r{i}")] == *v),
            "first DS dispatch differs from the declared instruction"
        );
        Ok(())
    }
    pub(super) fn matches_fences(&self, stream: &EventStreamReport, start: u64, end: u64) -> bool {
        let [lo, hi] = stream.save_fences.as_slice() else {
            return false;
        };
        let Some(first) = &stream.first_save_dispatch else {
            return false;
        };
        let local = if self.first_dispatch.cpu_id == 0 {
            "arm9_ordinal"
        } else {
            "arm7_ordinal"
        };
        lo.frame == start
            && hi.frame.checked_add(1) == Some(end)
            && lo.sequence < first.sequence
            && first.sequence < hi.sequence
            && lo.payload["closing"] == false
            && hi.payload["closing"] == true
            && lo.payload["epoch"].as_u64().is_some_and(|epoch| epoch > 0)
            && ["arm9_ordinal", "arm7_ordinal", "arm9_tick", "arm7_tick"]
                .iter()
                .all(|&key| {
                    lo.payload[key]
                        .as_u64()
                        .zip(hi.payload[key].as_u64())
                        .is_some_and(|(a, b)| a <= b)
                })
            && lo.payload["epoch"] == hi.payload["epoch"]
            && lo.payload["epoch"] == first.payload["epoch"]
            && lo.payload["arm9_tick"] == self.saved_scheduler.arm9_tick
            && lo.payload["arm7_tick"] == self.saved_scheduler.arm7_tick
            && lo.clock.tick == first.clock.tick
            && lo.payload[local] == first.payload["local_ordinal"]
            && [lo, hi].into_iter().all(|e| {
                e.payload["arm9_ordinal"]
                    .as_u64()
                    .zip(e.payload["arm7_ordinal"].as_u64())
                    .and_then(|(a, b)| a.checked_add(b))
                    == Some(e.clock.tick)
                    && e.payload["ordinal"] == e.clock.tick
            })
            && hi.clock.tick.checked_sub(lo.clock.tick)
                == Some(stream.class_counts.get(OP).copied().unwrap_or(0))
    }
}
