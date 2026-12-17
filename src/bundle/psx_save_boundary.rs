//! Verify the first dispatched R3000A opcode against a marked PS-X EXE save.
use super::{event::EventStreamReport, psx_saved_state, recording_manifest::RuntimeIdentity};
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FENCE: &str = "psx_save_instruction_fence";
const CPU: &str = "psx_cpu_instruction";
const DOMAIN: &str = "psx.cpu_clock";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub cpu: String,
    pub content_md5: String,
    pub content_sha256: String,
    pub bios_sha256: String,
    pub save_sha256: String,
    pub save_bytes: u64,
    pub source_phase: String,
    pub direct_ports: u8,
    pub source_frame: u64,
    pub source_clock_tick: u64,
    pub clock_tick: u64,
    pub preceding_transitions: u64,
    pub pc: u32,
    pub opcode: u32,
    pub next_pc: u32,
    pub branch_delay: u32,
    pub hi: u32,
    pub lo: u32,
    pub gpr: [u32; 32],
    pub load_target: u32,
    pub load_value: u32,
    pub sr: u32,
    pub cause: u32,
    pub epc: u32,
}

impl Boundary {
    pub(super) fn validate(&self, frames: u64, bytes: u64, digest: &str) -> Result<()> {
        ensure!(
            self.cpu == "r3000a"
                && matches!(self.direct_ports, 1 | 3)
                && frames == 0
                && self.save_bytes == bytes
                && self.save_sha256 == digest
                && matches!(self.source_phase.as_str(), "cpu" | "frame")
                && self.preceding_transitions <= 1
                && self.pc & 3 == 0
                && self.branch_delay <= 3
                && self.load_target <= 32
                && self.gpr[0] == 0
                && super::publish::valid_hex_digest(&self.content_sha256, 32)
                && super::publish::valid_hex_digest(&self.content_md5, 16)
                && super::publish::valid_hex_digest(&self.bios_sha256, 32),
            "invalid immediate R3000A executable save alignment"
        );
        Ok(())
    }

    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "psx"
            && r.adapter_id == "mednafen"
            && r.content.sha256.as_deref() == Some(&self.content_sha256)
    }

    pub(super) fn check_bytes(&self, bytes: &[u8]) -> Result<()> {
        let s = psx_saved_state::decode(bytes, None, None)?;
        let origin = s.origin.as_ref().context("unmarked PSX executable save")?;
        ensure!(
            self.source_phase == origin.source_phase
                && self.direct_ports == origin.direct_ports
                && self.source_clock_tick == origin.source_clock_tick
                && self.source_frame == origin.source_frame
                && self.content_md5 == origin.content_md5
                && self.content_sha256 == origin.content_sha256
                && Some(&self.bios_sha256) == s.bios_sha256.as_ref()
                && self.save_sha256 == s.save_sha256
                && self.save_bytes == s.save_bytes as u64,
            "PSX save origin, executable or firmware differs"
        );
        let mut gpr = s.gpr;
        let mut load_target = s.load_target;
        if self.preceding_transitions == 0 {
            ensure!(
                self.pc == s.pc
                    && self.next_pc == s.next_pc
                    && self.branch_delay == s.branch_delay
                    && self.epc == s.epc
                    && self.sr == s.sr
                    && (self.cause ^ s.cause) & !0xfc00 == 0,
                "first R3000A pipeline differs from saved state"
            );
        } else {
            let address_error = s.pc & 3 != 0;
            let vector = if s.sr & (1 << 22) != 0 {
                0xbfc00180
            } else {
                0x80000080
            };
            let code = if address_error { 4 } else { 0 };
            let delay = s.branch_delay;
            let epc = if delay & 2 != 0 {
                s.pc.wrapping_sub(4)
            } else {
                s.pc
            };
            ensure!(
                self.pc == vector
                    && self.next_pc == vector + 4
                    && self.branch_delay == 0
                    && self.epc == epc
                    && self.sr == (s.sr & !63 | (s.sr << 2) & 63)
                    && self.cause >> 30 == delay
                    && (self.cause >> 2) & 31 == code
                    && self.cause & !(0xf000_ff00 | 0x7c) == 0
                    && (self.cause ^ s.cause) & 0x300 == 0,
                "first R3000A exception vector or stacked pipeline differs"
            );
            if address_error {
                ensure!(
                    self.cause & 0x3000_0000 == 0,
                    "instruction address fault cannot carry a fetched coprocessor"
                );
            } else {
                ensure!(
                    s.sr & 1 != 0 && s.sr & self.cause & 0xff00 != 0,
                    "R3000A interrupt was masked"
                );
                if load_target < 32 {
                    gpr[load_target as usize] = s.load_value;
                }
                load_target = 32;
            }
        }
        gpr[0] = 0;
        ensure!(
            gpr == self.gpr
                && (self.hi, self.lo, self.load_target, self.load_value)
                    == (s.hi, s.lo, load_target, s.load_value),
            "restored R3000A register file or delayed load differs"
        );
        Ok(())
    }
    pub(super) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        ensure!(
            class == CPU
                && domain == DOMAIN
                && tick == self.clock_tick
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["opcode"] == self.opcode
                && p["next_pc"] == self.next_pc
                && p["branch_delay"] == self.branch_delay
                && p["hi"] == self.hi
                && p["lo"] == self.lo
                && p["load_target"] == self.load_target
                && p["load_value"] == self.load_value
                && p["sr"] == self.sr
                && p["cause"] == self.cause
                && p["epc"] == self.epc
                && self
                    .gpr
                    .iter()
                    .enumerate()
                    .all(|(i, v)| p[format!("gpr{i}")] == *v),
            "first R3000A dispatch differs from declared save alignment"
        );
        Ok(())
    }
    pub(super) fn matches_fences(&self, s: &EventStreamReport, start: u64, end: u64) -> bool {
        super::md_save_boundary::matches_fences(
            s,
            self.save_bytes,
            start,
            end,
            FENCE,
            CPU,
            DOMAIN,
            &self.content_md5,
            &self.content_sha256,
            &self.save_sha256,
        ) && s.save_fences.iter().all(|f| {
            f.payload["bios_sha256"] == self.bios_sha256
                && f.payload["preceding_transitions"] == self.preceding_transitions
        })
    }
}
