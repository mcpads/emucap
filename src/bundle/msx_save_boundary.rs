//! Immediate Z80 M1 at a restored openMSX cartridge coordinate.
use super::event::EventStreamReport;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub(crate) const INSTRUCTION: &str = "msx_z80_instruction";
pub(crate) const FENCE: &str = "msx_z80_instruction_fence";
const CLOCK: &str = "openmsx.active_cpu_emutime";
#[path = "msx_saved_registers.rs"]
mod saved_registers;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Z80Boundary {
    pub cpu: String,
    pub system: String,
    pub content_sha256: String,
    pub tick: u64,
    pub vdp_frame: u64,
    pub pc: u16,
    pub opcode: u8,
    pub af: u16,
    pub bc: u16,
    pub de: u16,
    pub hl: u16,
    pub af2: u16,
    pub bc2: u16,
    pub de2: u16,
    pub hl2: u16,
    pub ix: u16,
    pub iy: u16,
    pub sp: u16,
    pub i: u8,
    pub r: u8,
    pub im: u8,
    pub iff1: bool,
    pub iff2: bool,
}

pub(crate) fn profile(
    classes: &[EventClassIdentity],
    plan: Option<&super::recording_manifest::ControllerPollReplay>,
) -> bool {
    if super::msx_psg::selected(classes) {
        return super::msx_psg::valid_plan(plan);
    }
    plan.is_none()
        && classes.len() == 4
        && [INSTRUCTION, FENCE, "frame_boundary", "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

impl Z80Boundary {
    pub fn from_dispatch(
        system: &str,
        content_sha256: &str,
        vdp_frame: u64,
        tick: u64,
        payload: &Value,
    ) -> Result<Self> {
        let mut fields = payload
            .as_object()
            .context("missing Z80 register payload")?
            .clone();
        fields.remove("epoch");
        fields.remove("ordinal");
        fields.insert("cpu".into(), json!("z80"));
        fields.insert("system".into(), json!(system));
        fields.insert("content_sha256".into(), json!(content_sha256));
        fields.insert("tick".into(), json!(tick));
        fields.insert("vdp_frame".into(), json!(vdp_frame));
        let boundary: Self = serde_json::from_value(Value::Object(fields))
            .context("invalid Z80 dispatch payload")?;
        boundary.validate(0)?;
        Ok(boundary)
    }
    pub(super) fn validate(&self, frames: u64) -> Result<()> {
        ensure!(
            frames == 0
                && self.cpu == "z80"
                && self.im <= 2
                && matches!(self.system.as_str(), "msx" | "msx1" | "msx2" | "msx2p")
                && super::publish::valid_hex_digest(&self.content_sha256, 32)
                && !self.content_sha256.bytes().any(|c| c.is_ascii_uppercase()),
            "invalid immediate Z80 cartridge save alignment"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == self.system
            && r.adapter_id == "openmsx-rust-xml"
            && r.content.sha256.as_deref() == Some(self.content_sha256.as_str())
            && r.content
                .sha1
                .as_deref()
                .is_some_and(|s| super::publish::valid_hex_digest(s, 20))
            && r.firmware_manifest_sha256
                .as_deref()
                .is_some_and(|s| super::publish::valid_hex_digest(s, 32))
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
                && domain == CLOCK
                && p["ordinal"] == 0
                && p["epoch"].as_u64().is_some_and(|v| v > 0)
                && Self::from_dispatch(
                    &self.system,
                    &self.content_sha256,
                    self.vdp_frame,
                    tick,
                    p
                )? == *self,
            "first actual Z80 dispatch differs from declared save alignment"
        );
        Ok(())
    }
    pub(super) fn matches_fences(&self, stream: &EventStreamReport, start: u64, end: u64) -> bool {
        let [opening, closing] = stream.save_fences.as_slice() else {
            return false;
        };
        let Some(first) = &stream.first_save_dispatch else {
            return false;
        };
        start == self.vdp_frame
            && opening.frame == start
            && first.frame == start
            && opening.sequence == 1
            && first.sequence
                == 2 + u64::from(stream.class_counts.contains_key(super::msx_psg::FENCE))
            && closing.frame.checked_add(1) == Some(end)
            && opening.clock.domain == CLOCK
            && closing.clock.domain == CLOCK
            && opening.clock.tick == self.tick
            && closing.clock.tick >= self.tick
            && opening.payload["ordinal"] == 0
            && closing.payload["ordinal"].as_u64().is_some_and(|n| n > 0)
            && opening.payload["epoch"] == first.payload["epoch"]
            && closing.payload["epoch"] == first.payload["epoch"]
            && opening.payload["closing"] == false
            && closing.payload["closing"] == true
    }
    pub fn check_cartridge_bytes(&self, bytes: &[u8], expected_sha1: &str) -> Result<()> {
        ensure!(
            saved_registers::check(bytes, self)?.0 == expected_sha1,
            "native Z80 save contains a different cartridge"
        );
        Ok(())
    }
    pub fn check_runtime_bytes(
        &self,
        bytes: &[u8],
        expected_cartridge_sha1: &str,
        expected_firmware_manifest_sha256: &str,
    ) -> Result<()> {
        let (cartridge, firmware) = saved_registers::check(bytes, self)?;
        ensure!(
            cartridge == expected_cartridge_sha1 && firmware == expected_firmware_manifest_sha256,
            "native Z80 saved cartridge or firmware differs from the running machine"
        );
        Ok(())
    }
    pub(super) fn check_bytes(&self, bytes: &[u8]) -> Result<()> {
        saved_registers::check(bytes, self).map(|_| ())
    }
}

#[cfg(test)]
#[path = "msx_save_boundary_tests.rs"]
mod tests;
