//! TLCS-900/H coordinates from a marked NGP save and the first opcode consumed after restore.
use super::{
    event::EventStreamReport, mednafen_saved_fields::NativeFields,
    recording_manifest::RuntimeIdentity,
};
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(crate) const FENCE: &str = "ngp_save_instruction_fence";
const DOMAIN: &str = "ngp.scheduler_tick";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TlcsBoundary {
    pub cpu: String,
    pub save_sha256: String,
    pub save_bytes: u64,
    pub content_md5: String,
    pub content_sha256: String,
    pub source_frame: u64,
    pub source_clock_tick: u64,
    pub source_phase: String,
    pub clock_tick: u64,
    pub pc: u32,
    pub opcode: u8,
    pub sr: u16,
    pub f_dash: u8,
    pub banks: [[u32; 4]; 4],
    pub index: [u32; 4],
    pub pad: u8,
    pub input_ram: u8,
}
#[derive(Serialize)]
pub struct ParkedTlcs {
    pub source_phase: &'static str,
    pub source_frame: u64,
    pub source_clock_tick: u64,
    pub content_md5: String,
    pub content_sha256: String,
    pub save_sha256: String,
    pub save_bytes: usize,
    pub pc: u32,
    pub sr: u16,
    pub f_dash: u8,
    pub banks: [[u32; 4]; 4],
    pub index: [u32; 4],
    pub pad: u8,
    pub input_ram: u8,
    pub ram_opcode: Option<u8>,
}

pub fn inspect(save: &Path, rom: &Path) -> Result<ParkedTlcs> {
    let save = crate::path_safety::read_bounded_regular_file_no_follow(save, 512 << 20)?;
    let rom = crate::path_safety::read_bounded_regular_file_no_follow(rom, 8 << 20)?;
    decode(&save, Some(&rom))
}
fn decode(bytes: &[u8], rom: Option<&[u8]>) -> Result<ParkedTlcs> {
    let fields = NativeFields::read(bytes, &[b"MAIN", b"TLCS"])?;
    let header = fields.wrapper;
    ensure!(
        header.len() >= 152 && &header[8..24] == b"ngp\0\0\0\0\0\0\0\0\0\0\0\0\0",
        "missing NGP save origin"
    );
    let phase = match &header[..8] {
        b"ECHNGCPU" => "cpu",
        b"ECHNGFRM" => "frame",
        _ => anyhow::bail!("unmarked NGP save"),
    };
    let origin = fields.bound_origin(bytes, rom, "NGP")?;
    let reg = |key, width| fields.scalar(b"TLCS", key, width);
    let words = |name: &[u8]| fields.words::<4>(b"TLCS", name);
    let active = fields.scalar(b"MAIN", b"FrameActive", 1)?;
    ensure!(
        active == u64::from(phase == "cpu"),
        "serialized NGP frame activity differs from its save origin"
    );
    let ram = fields.field(b"MAIN", b"CPUExRAM")?;
    ensure!(ram.len() == 0x4000, "invalid NGP external RAM size");
    let pc = reg(b"PC", 4)? as u32 & 0xffffff;
    Ok(ParkedTlcs {
        source_phase: phase,
        source_frame: origin.frame,
        source_clock_tick: origin.tick,
        content_sha256: origin.content_sha256,
        content_md5: origin.content_md5,
        save_sha256: hex::encode(Sha256::digest(bytes)),
        save_bytes: bytes.len(),
        pc,
        sr: reg(b"SR", 2)? as u16,
        f_dash: reg(b"F_DASH", 1)? as u8,
        banks: [
            words(b"GPRB0")?,
            words(b"GPRB1")?,
            words(b"GPRB2")?,
            words(b"GPRB3")?,
        ],
        index: words(b"GPR")?,
        input_ram: ram[0x6f82 - 0x4000],
        pad: fields.scalar(b"MAIN", b"NGPJoyLatch", 1)? as u8,
        ram_opcode: pc
            .checked_sub(0x4000)
            .and_then(|a| ram.get(a as usize))
            .copied(),
    })
}
impl TlcsBoundary {
    pub(super) fn validate(&self, frames: u64, bytes: u64, digest: &str) -> Result<()> {
        ensure!(
            self.cpu == "tlcs900h"
                && frames == 0
                && self.save_bytes == bytes
                && self.save_sha256 == digest
                && self.pc <= 0xffffff
                && self.clock_tick == 0
                && matches!(self.source_phase.as_str(), "cpu" | "frame")
                && super::publish::valid_hex_digest(&self.content_md5, 16)
                && super::publish::valid_hex_digest(&self.content_sha256, 32),
            "invalid immediate NGP save alignment"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "ngp"
            && r.adapter_id == "mednafen"
            && r.content.sha256.as_deref() == Some(&self.content_sha256)
    }
    pub(super) fn check_bytes(&self, bytes: &[u8]) -> Result<()> {
        let parked = decode(bytes, None)?;
        ensure!(
            self.source_phase == parked.source_phase
                && self.source_frame == parked.source_frame
                && self.source_clock_tick == parked.source_clock_tick
                && self.content_sha256 == parked.content_sha256
                && self.content_md5 == parked.content_md5
                && self.pc == parked.pc
                && self.sr == parked.sr
                && self.f_dash == parked.f_dash
                && self.banks == parked.banks
                && self.index == parked.index,
            "declared NGP coordinates differ from serialized TLCS state"
        );
        if self.source_phase == "cpu" {
            ensure!(
                self.pad == parked.pad
                    && self.input_ram == parked.input_ram
                    && parked.ram_opcode.is_none_or(|op| op == self.opcode),
                "declared NGP opcode or input differs from saved active frame"
            );
        }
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
            class == super::ngp_input::CPU
                && domain == DOMAIN
                && tick == self.clock_tick
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["opcode"] == self.opcode
                && p["sr"] == self.sr
                && p["f_dash"] == self.f_dash,
            "first TLCS instruction differs from declared save"
        );
        for (bank, regs) in self.banks.iter().enumerate() {
            for (v, name) in regs.iter().zip(["xwa", "xbc", "xde", "xhl"]) {
                ensure!(
                    p.get(format!("{name}{bank}"))
                        .context("missing TLCS bank")?
                        == *v,
                    "first TLCS register bank differs"
                );
            }
        }
        ensure!(
            self.index
                .iter()
                .zip(["xix", "xiy", "xiz", "xsp"])
                .all(|(v, k)| p[k] == *v),
            "first TLCS index registers differ"
        );
        Ok(())
    }
    pub(super) fn matches_fences(
        &self,
        s: &EventStreamReport,
        bytes: u64,
        start: u64,
        end: u64,
    ) -> bool {
        super::md_save_boundary::matches_fences(
            s,
            bytes,
            start,
            end,
            FENCE,
            super::ngp_input::CPU,
            DOMAIN,
            &self.content_md5,
            &self.content_sha256,
            &self.save_sha256,
        ) && s.save_fences.iter().all(|f| {
            f.payload["first_pad"] == self.pad && f.payload["first_input_ram"] == self.input_ram
        })
    }
}
