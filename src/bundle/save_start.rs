//! External save identity and the first instruction after a declared producer boundary.
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::PathBuf;

use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::event::EventEnvelope;
use super::recording_manifest::StateArtifactIdentity;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SnesInstructionBoundary {
    pub pc: u32,
    pub master_clock: u64,
    pub cpu_cycle: u64,
    pub a: u16,
    pub x: u16,
    pub y: u16,
    pub d: u16,
    pub db: u8,
    pub sp: u16,
    pub p: u8,
    pub emulation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum InstructionBoundary {
    Snes(SnesInstructionBoundary),
    Sms(Box<super::sms_save_boundary::SmsStart>),
    Nds(Box<super::nds_save_boundary::NdsAlignment>),
    Z80(super::msx_save_boundary::Z80Boundary),
    M68k(super::md_save_boundary::M68kBoundary),
    Rp2a03(Box<super::nes_save_boundary::Rp2a03Boundary>),
    Sm83(Box<super::gb_save_boundary::Sm83Boundary>),
    Arm7(Box<super::gba_save_boundary::Arm7Boundary>),
    Saturn(Box<super::saturn_save_boundary::Boundary>),
    Pcfx(Box<super::pcfx_save_boundary::Boundary>),
    R3000(Box<super::psx_save_boundary::Boundary>),
    Tlcs(Box<super::ngp_saved_state::TlcsBoundary>),
    V30(Box<super::wswan_save_boundary::V30Boundary>),
    HuC6280(super::pce_save_boundary::HuC6280Boundary),
    Ps2Ee(Box<super::ps2_save_boundary::Boundary>),
    Xbox(Box<super::xbox_save_boundary::Boundary>),
    DolphinPpc(Box<super::dolphin_save_boundary::Boundary>),
    Np2kaiIa32(Box<super::np2kai_save_boundary::Boundary>),
    FlycastSh4(Box<super::flycast_save_boundary::Boundary>),
    NeoM68k(Box<super::neogeo_save_boundary::Boundary>),
    Allegrex(Box<super::psp_save_boundary::Boundary>),
    R4300(Box<super::r4300_save_boundary::R4300Boundary>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveStart {
    pub sha256: String,
    pub bytes: u64,
    pub alignment_frames: u64,
    pub alignment: InstructionBoundary,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveStartInput {
    /// Existing absolute save path. Control MCP requires this file below
    /// `EMUCAP_MEMORY_IMPORT_ROOT`; trusted library callers retain the path-based API.
    pub path: PathBuf,
    #[serde(flatten)]
    pub declaration: SaveStart,
}

impl SaveStartInput {
    pub fn acquire(&self) -> Result<Vec<u8>> {
        self.declaration.validate()?;
        ensure!(
            self.path.is_absolute(),
            "external save path must be absolute"
        );
        let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
            &self.path,
            self.declaration.bytes,
        )?;
        self.declaration.check_bytes(&bytes)?;
        Ok(bytes)
    }

    /// Acquire from a caller-authorized open file without reopening `path`.
    pub fn acquire_from_file(&self, file: &File) -> Result<Vec<u8>> {
        self.declaration.validate()?;
        ensure!(
            self.path.is_absolute(),
            "external save path must be absolute"
        );
        let mut file = file.try_clone()?;
        file.seek(SeekFrom::Start(0))?;
        let bytes =
            crate::path_safety::read_bounded_opened_regular_file(file, self.declaration.bytes)?;
        self.declaration.check_bytes(&bytes)?;
        Ok(bytes)
    }
}

impl SaveStart {
    /// Native producers that report the restored frame before their first event.
    pub(crate) fn progress_frame(&self) -> Option<u64> {
        match &self.alignment {
            InstructionBoundary::Ps2Ee(b) => Some(b.saved_frame),
            InstructionBoundary::Xbox(b) => Some(b.saved_frame),
            InstructionBoundary::DolphinPpc(b) => Some(b.saved_frame),
            InstructionBoundary::Np2kaiIa32(b) => Some(b.saved_frame),
            _ => None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "external save requires a lowercase SHA-256"
        );
        ensure!(
            (1..=crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES)
                .contains(&self.bytes),
            "external save byte count is outside the supported bound"
        );
        let a = match &self.alignment {
            InstructionBoundary::Ps2Ee(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::Xbox(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::DolphinPpc(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::Np2kaiIa32(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::FlycastSh4(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::NeoM68k(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::Allegrex(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::Sms(a) => {
                return a.validate(self.alignment_frames, self.bytes, &self.sha256)
            }
            InstructionBoundary::Nds(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::Z80(a) => return a.validate(self.alignment_frames),
            InstructionBoundary::Rp2a03(a) => {
                return a.validate(self.alignment_frames, &self.sha256)
            }
            InstructionBoundary::Sm83(a) => return a.validate(self.alignment_frames, &self.sha256),
            InstructionBoundary::Arm7(a) => return a.validate(self.alignment_frames, &self.sha256),
            InstructionBoundary::Snes(a) => a,
            InstructionBoundary::M68k(a) => return a.validate(self.alignment_frames, &self.sha256),
            InstructionBoundary::Saturn(a) => {
                return a.validate(self.alignment_frames, self.bytes, &self.sha256)
            }
            InstructionBoundary::Pcfx(a) => {
                return a.validate(self.alignment_frames, self.bytes, &self.sha256)
            }
            InstructionBoundary::R3000(a) => {
                return a.validate(self.alignment_frames, self.bytes, &self.sha256)
            }
            InstructionBoundary::Tlcs(a) => {
                return a.validate(self.alignment_frames, self.bytes, &self.sha256)
            }
            InstructionBoundary::V30(a) => {
                return a.validate(self.alignment_frames, self.bytes, &self.sha256)
            }
            InstructionBoundary::HuC6280(a) => {
                return a.validate(self.alignment_frames, &self.sha256)
            }
            InstructionBoundary::R4300(a) => {
                ensure!(
                    self.bytes <= super::r4300_save_boundary::MAX_NATIVE_STATE_BYTES,
                    "R4300 native save exceeds its input bound"
                );
                return a.validate(self.alignment_frames);
            }
        };
        ensure!(
            self.alignment_frames == 1,
            "SNES external save origin requires one neutral native PPU frame step"
        );
        ensure!(
            a.pc <= 0xffffff && a.master_clock < (1 << 53) && a.cpu_cycle < (1 << 53),
            "SNES instruction coordinate is outside the producer range"
        );
        Ok(())
    }
    pub fn z80(&self) -> Option<&super::msx_save_boundary::Z80Boundary> {
        if let InstructionBoundary::Z80(a) = &self.alignment {
            Some(a)
        } else {
            None
        }
    }
    pub fn r4300(&self) -> Option<&super::r4300_save_boundary::R4300Boundary> {
        match &self.alignment {
            InstructionBoundary::R4300(a) => Some(a),
            _ => None,
        }
    }
    pub(crate) fn matches_runtime(
        &self,
        runtime: &super::recording_manifest::RuntimeIdentity,
    ) -> bool {
        match &self.alignment {
            InstructionBoundary::Ps2Ee(a) => a.matches_runtime(runtime),
            InstructionBoundary::Xbox(a) => a.matches_runtime(runtime),
            InstructionBoundary::DolphinPpc(a) => a.matches_runtime(runtime),
            InstructionBoundary::Np2kaiIa32(a) => a.matches_runtime(runtime),
            InstructionBoundary::FlycastSh4(a) => a.matches_runtime(runtime),
            InstructionBoundary::NeoM68k(a) => a.matches_runtime(runtime),
            InstructionBoundary::Allegrex(a) => a.matches_runtime(runtime),
            InstructionBoundary::Rp2a03(a) => a.matches_runtime(runtime),
            InstructionBoundary::Sm83(a) => a.matches_runtime(runtime),
            InstructionBoundary::Arm7(a) => a.matches_runtime(runtime),
            InstructionBoundary::Z80(a) => a.matches_runtime(runtime),
            InstructionBoundary::Sms(a) => a.matches_runtime(runtime),
            InstructionBoundary::Nds(a) => a.matches_runtime(runtime),
            InstructionBoundary::M68k(a) => a.matches_runtime(runtime),
            InstructionBoundary::Saturn(a) => a.matches_runtime(runtime),
            InstructionBoundary::Pcfx(a) => a.matches_runtime(runtime),
            InstructionBoundary::R3000(a) => a.matches_runtime(runtime),
            InstructionBoundary::Tlcs(a) => a.matches_runtime(runtime),
            InstructionBoundary::V30(a) => a.matches_runtime(runtime),
            InstructionBoundary::HuC6280(a) => a.matches_runtime(runtime),
            InstructionBoundary::Snes(_) => runtime.system == "snes",
            InstructionBoundary::R4300(a) => {
                runtime.system == "n64"
                    && runtime.adapter_id == "mupen64plus-native"
                    && runtime.content.sha256.as_deref() == Some(a.content_sha256.as_str())
            }
        }
    }

    pub fn identity(&self) -> StateArtifactIdentity {
        StateArtifactIdentity {
            format: match self.alignment {
                InstructionBoundary::M68k(_)
                | InstructionBoundary::Saturn(_)
                | InstructionBoundary::Pcfx(_)
                | InstructionBoundary::R3000(_)
                | InstructionBoundary::Tlcs(_)
                | InstructionBoundary::V30(_)
                | InstructionBoundary::HuC6280(_) => "mednafen-savestate",
                InstructionBoundary::Z80(_) => "openmsx-savestate",
                InstructionBoundary::Nds(_) => "desmume-native",
                InstructionBoundary::Snes(_)
                | InstructionBoundary::Rp2a03(_)
                | InstructionBoundary::Sms(_)
                | InstructionBoundary::Sm83(_)
                | InstructionBoundary::Arm7(_) => "mesen-savestate",
                InstructionBoundary::Ps2Ee(_) => "pcsx2_ee_marked_v1",
                InstructionBoundary::Xbox(_) => "xemu_image_marked_v1",
                InstructionBoundary::DolphinPpc(_) => "dolphin_ppc_marked_v1",
                InstructionBoundary::Np2kaiIa32(_) => "np2kai_ia32_marked_v1",
                InstructionBoundary::FlycastSh4(_) => "flycast_sh4_marked_v1",
                InstructionBoundary::NeoM68k(_) => "neogeo_m68k_marked_v1",
                InstructionBoundary::Allegrex(_) => "ppsspp-ppst",
                InstructionBoundary::R4300(_) => "mupen64plus-native",
            }
            .into(),
            bytes: self.bytes,
            sha256: self.sha256.clone(),
        }
    }
    pub fn check_bytes(&self, bytes: &[u8]) -> Result<()> {
        self.check_bytes_for_media(bytes, None)
    }
    pub(super) fn check_bytes_for_media(
        &self,
        bytes: &[u8],
        runtime: Option<&super::recording_manifest::RuntimeIdentity>,
    ) -> Result<()> {
        self.validate()?;
        ensure!(
            bytes.len() as u64 == self.bytes && hex::encode(Sha256::digest(bytes)) == self.sha256,
            "external save bytes differ from the declared identity"
        );
        if let InstructionBoundary::Sms(a) = &self.alignment {
            ensure!(
                super::sms_saved_state::SmsCoordinate::from_save(bytes)? == a.saved_z80,
                "serialized Z80 boundary or media differs from declaration"
            );
        }
        if let InstructionBoundary::Nds(a) = &self.alignment {
            ensure!(
                super::nds_saved_state::SchedulerBoundary::from_save(bytes)? == a.saved_scheduler,
                "saved DS coordinates or media differ from declaration"
            );
        }
        if let Some(z80) = self.z80() {
            return if let Some(r) = runtime {
                z80.check_runtime_bytes(
                    bytes,
                    r.content.sha1.as_deref().unwrap_or(""),
                    r.firmware_manifest_sha256.as_deref().unwrap_or(""),
                )
            } else {
                z80.check_bytes(bytes)
            };
        }
        if let Some(console) = match self.alignment {
            InstructionBoundary::Arm7(_) => Some(5u32),
            InstructionBoundary::Rp2a03(_) => Some(2u32),
            InstructionBoundary::Sm83(_) => Some(1u32),
            _ => None,
        } {
            ensure!(
                bytes.starts_with(b"MSS")
                    && bytes.get(7..11) == Some(4u32.to_le_bytes().as_slice())
                    && bytes.get(11..15) == Some(console.to_le_bytes().as_slice()),
                "expected Mesen format 4 save for the declared console"
            );
        }
        if let InstructionBoundary::Xbox(a) = &self.alignment {
            ensure!(
                crate::xemu_bridge::image_save_boundary(bytes)? == **a,
                "Xbox image declaration differs from seal"
            );
        }
        if let InstructionBoundary::Ps2Ee(a) = &self.alignment {
            ensure!(
                super::ps2_save_boundary::unpack(bytes, true)?.0 == **a,
                "PCSX2 save marker differs from declaration"
            );
        }
        if let InstructionBoundary::Np2kaiIa32(a) = &self.alignment {
            ensure!(
                super::np2kai_save_boundary::unpack(bytes, true)?.0 == **a,
                "NP2kai marked save differs from declaration"
            );
        }
        if let InstructionBoundary::FlycastSh4(a) = &self.alignment {
            ensure!(
                super::flycast_save_boundary::unpack(bytes)?.0 == **a,
                "Flycast marked save differs from declaration"
            );
        }
        if let InstructionBoundary::DolphinPpc(a) = &self.alignment {
            ensure!(
                super::dolphin_save_boundary::unpack(bytes)?.0 == **a,
                "Dolphin save marker differs from declaration"
            );
        }
        if let InstructionBoundary::NeoM68k(a) = &self.alignment {
            a.check_save(bytes)?;
        }
        if let InstructionBoundary::Allegrex(a) = &self.alignment {
            ensure!(
                super::psp_save_boundary::Boundary::from_save(bytes)? == **a,
                "PPST saved coordinate differs from declaration"
            );
        }
        if let InstructionBoundary::Saturn(a) = &self.alignment {
            return a.check_bytes(bytes);
        }
        if let InstructionBoundary::Pcfx(a) = &self.alignment {
            return a.check_bytes(bytes, runtime);
        }
        if let InstructionBoundary::R3000(a) = &self.alignment {
            a.check_bytes(bytes)?;
        }
        if let InstructionBoundary::Tlcs(a) = &self.alignment {
            a.check_bytes(bytes)?;
        }
        if let InstructionBoundary::V30(a) = &self.alignment {
            a.check_bytes(bytes)?;
        }
        if let InstructionBoundary::HuC6280(a) = &self.alignment {
            super::pce_save_boundary::saved_registers::check(bytes, a)?;
        }
        Ok(())
    }
    pub fn check_first_dispatch(&self, event: &EventEnvelope) -> Result<()> {
        self.check_dispatch(
            &event.class,
            &event.clock.domain,
            event.clock.tick,
            &event.payload,
        )
    }

    pub(crate) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &serde_json::Value,
    ) -> Result<()> {
        let a = match &self.alignment {
            InstructionBoundary::Snes(a) => a,
            InstructionBoundary::Rp2a03(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Sm83(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Arm7(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Sms(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Nds(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Z80(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::M68k(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Ps2Ee(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Xbox(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::DolphinPpc(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Np2kaiIa32(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::FlycastSh4(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::NeoM68k(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Allegrex(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Saturn(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Pcfx(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::R3000(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::Tlcs(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::V30(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::HuC6280(a) => return a.check_dispatch(class, domain, tick, p),
            InstructionBoundary::R4300(a) => {
                ensure!(
                    class == "n64_r4300_instruction"
                        && domain == "mupen64plus.interpreter_count"
                        && &super::r4300_save_boundary::R4300Boundary::from_dispatch(
                            &a.content_sha256,
                            tick,
                            p
                        )? == a.as_ref(),
                    "first actual R4300 dispatch differs from declared save alignment"
                );
                return Ok(());
            }
        };
        ensure!(
            class == "snes_cpu_dispatch"
                && domain == "snes_master"
                && tick == a.master_clock
                && p["ordinal"] == 0
                && p["pc"] == a.pc
                && p["k"] == a.pc >> 16
                && p["cpu_cycle"] == a.cpu_cycle
                && p["a"] == a.a
                && p["x"] == a.x
                && p["y"] == a.y
                && p["d"] == a.d
                && p["dbr"] == a.db
                && p["sp"] == a.sp
                && p["ps"] == a.p
                && p["emulation"] == a.emulation,
            "first captured instruction differs from the declared external save alignment"
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "save_start_tests.rs"]
mod tests;
