//! Marked PPST SaveStart v5 and v8 in the managed, fixed-RTC Allegrex interpreter.
use std::io::{self, Read};

use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::event::EventStreamReport;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};

pub(crate) const CPU: &str = "psp_allegrex_instruction";
pub(crate) const FENCE: &str = "psp_allegrex_save_fence";
pub(crate) const CLOCK: &str = "ppsspp.core_timing";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub content_sha256: String,
    pub saved_vblank: u32,
    pub tick: u64,
    pub pc: u32,
    pub opcode: u32,
    /// SHA-256 over the little-endian dispatch row from next_pc through the final VFPU control.
    pub allegrex_registers_sha256: String,
}

pub(crate) fn profile(classes: &[EventClassIdentity]) -> bool {
    classes.len() == 4
        && [CPU, FENCE, "frame_boundary", "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

pub(super) fn fence_for_manifest(
    manifest: &super::recording_manifest::RecordingManifest,
) -> Result<&'static str> {
    use super::recording_manifest::RecordingOrigin;
    const LAUNCH: &str = "psp_allegrex_launch_fence";
    const FRAME: &str = super::psp_controller::FRAME_FENCE;
    use super::psp_launch_module;
    psp_launch_module::validate_request(
        &manifest.runtime,
        &manifest.request,
        manifest.scope.origin,
    )?;
    let fence = match manifest.scope.origin {
        RecordingOrigin::ExternalSaveAlignment
            if manifest.request.save_start.as_ref().is_some_and(|s| {
                matches!(
                    s.alignment,
                    super::save_start::InstructionBoundary::Allegrex(_)
                )
            }) =>
        {
            FENCE
        }
        RecordingOrigin::LaunchFirstInstruction if manifest.scope.f_start == 0 => {
            if manifest
                .request
                .event_classes
                .iter()
                .any(|c| c.id == psp_launch_module::FENCE)
            {
                psp_launch_module::FENCE
            } else {
                LAUNCH
            }
        }
        RecordingOrigin::NextFrameBoundary => FRAME,
        _ => anyhow::bail!("unsupported Allegrex trace origin"),
    };
    ensure!(
        [FENCE, LAUNCH, FRAME, psp_launch_module::FENCE]
            .into_iter()
            .all(|id| manifest.request.event_classes.iter().any(|c| c.id == id) == (id == fence)),
        "Allegrex fence does not match its origin"
    );
    Ok(fence)
}

impl Boundary {
    pub(crate) fn from_save(bytes: &[u8]) -> Result<Self> {
        const HEADER: usize = 48 + 128;
        const MARKER: usize = 1 + 64 + 4 + 888;
        const MIN_PREFIX: usize = 16 + 4 + MARKER;
        // PPSSPP 2.0.1 puts the disc ID, disc version and boot type before our RTC flag.
        const BOOT_INFO: usize = 16 + 8 + 1;
        ensure!(bytes.len() >= HEADER, "truncated PPST header");
        let word = |i| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let stored = &bytes[HEADER..];
        let size = word(12) as usize;
        ensure!(
            word(0) == 5
                && stored.len() == word(8) as usize
                && (MIN_PREFIX..=128 << 20).contains(&size),
            "invalid PPST size or revision"
        );
        let mut buffer = [0u8; MIN_PREFIX + BOOT_INFO];
        let len = size.min(buffer.len());
        let prefix = &mut buffer[..len];
        match word(4) {
            0 => {
                ensure!(size == stored.len(), "invalid uncompressed PPST");
                prefix.copy_from_slice(&stored[..len]);
            }
            2 => {
                ensure!(
                    zstd::zstd_safe::find_frame_compressed_size(stored).ok() == Some(stored.len())
                        && zstd::zstd_safe::get_frame_content_size(stored).ok()
                            == Some(Some(size as u64)),
                    "invalid PPST compressed frame"
                );
                let mut decoder = zstd::stream::read::Decoder::new(stored)?;
                decoder.window_log_max(27)?;
                decoder.read_exact(prefix)?;
                ensure!(
                    io::copy(&mut decoder.take((size - len + 1) as u64), &mut io::sink())?
                        == (size - len) as u64,
                    "PPST decompressed length mismatch"
                );
            }
            _ => anyhow::bail!("unsupported marked PPST compression"),
        }
        ensure!(
            &prefix[..16] == b"SaveStart\0\0\0\0\0\0\0",
            "missing PPST SaveStart"
        );
        let offset = match u32::from_le_bytes(prefix[16..20].try_into()?) {
            5 => 20,
            8 => 20 + BOOT_INFO,
            _ => anyhow::bail!("missing marked PPST CPU coordinate"),
        };
        let marker = prefix
            .get(offset..offset + MARKER)
            .context("truncated marked PPST CPU coordinate")?;
        ensure!(marker[0] == 1, "missing fixed-profile PPST clock");
        let row = &marker[69..];
        ensure!(row[..8] == [0; 8], "invalid saved first ordinal");
        let result = Self {
            content_sha256: std::str::from_utf8(&marker[1..65])?.to_owned(),
            saved_vblank: u32::from_le_bytes(marker[65..69].try_into()?),
            tick: u64::from_le_bytes(row[8..16].try_into()?),
            pc: u32::from_le_bytes(row[16..20].try_into()?),
            opcode: u32::from_le_bytes(row[20..24].try_into()?),
            allegrex_registers_sha256: hex::encode(Sha256::digest(&row[24..])),
        };
        result.validate(0)?;
        Ok(result)
    }

    pub(crate) fn validate(&self, frames: u64) -> Result<()> {
        let digest = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        ensure!(
            frames == 0
                && self.saved_vblank <= i32::MAX as u32
                && self.pc & 3 == 0
                && digest(&self.content_sha256)
                && digest(&self.allegrex_registers_sha256),
            "invalid Allegrex save alignment"
        );
        Ok(())
    }

    pub(crate) fn matches_runtime(&self, runtime: &RuntimeIdentity) -> bool {
        runtime.execution_profile.as_ref().is_some_and(|p| {
            p.id == crate::launch::ppsspp::REPEATABLE_PROFILE_ID
                && p.conditions_sha256 == crate::launch::ppsspp::REPEATABLE_CONDITIONS_SHA256
        }) && runtime.system == "psp"
            && runtime.adapter_id == "ppsspp-rust-ws"
            && runtime.content.sha256.as_deref() == Some(self.content_sha256.as_str())
    }

    pub(crate) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        ensure!(
            class == CPU
                && domain == CLOCK
                && tick == self.tick
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["opcode"] == self.opcode,
            "first Allegrex fetch differs from save"
        );
        let mut digest = Sha256::new();
        for field in [
            "next_pc",
            "delay_slot",
            "hi",
            "lo",
            "llbit",
            "fcr0",
            "fcr31",
            "fpcond",
        ] {
            let word = match field {
                "delay_slot" | "llbit" | "fpcond" => {
                    u32::from(p[field].as_bool().context("invalid Allegrex flag")?)
                }
                _ => u32::try_from(p[field].as_u64().context("invalid Allegrex register")?)?,
            };
            digest.update(word.to_le_bytes());
        }
        for (field, size) in [
            ("gpr_le", 128),
            ("fpr_bits_le", 128),
            ("vfpu_bits_le", 512),
            ("vfpu_ctrl_le", 64),
        ] {
            let bank = p[field]
                .as_str()
                .context("missing Allegrex register bank")?;
            ensure!(
                bank.len() == 2 * size,
                "invalid Allegrex register bank width"
            );
            digest.update(hex::decode(bank)?);
        }
        ensure!(
            hex::encode(digest.finalize()) == self.allegrex_registers_sha256,
            "first Allegrex registers differ from save"
        );
        Ok(())
    }

    pub(crate) fn matches_fences(
        &self,
        s: &EventStreamReport,
        start: u64,
        end: u64,
        save: &str,
    ) -> bool {
        let (Some(first), [open, close]) = (&s.first_save_dispatch, s.save_fences.as_slice())
        else {
            return false;
        };
        s.class_counts.get(FENCE) == Some(&2)
            && open.sequence == 1
            && close.sequence.checked_add(2) == Some(s.records)
            && open.frame == start
            && start == u64::from(self.saved_vblank)
            && close.frame.checked_add(1) == Some(end)
            && open.clock.tick == self.tick
            && first.clock.tick == self.tick
            && first.frame == start
            && first.sequence > open.sequence
            && first.sequence < close.sequence
            && close.clock.tick >= first.clock.tick
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == 0
            && close.payload["ordinal"].as_u64() == s.class_counts.get(CPU).copied()
            && [open, close].iter().all(|e| {
                e.class == FENCE
                    && e.clock.domain == CLOCK
                    && e.payload["epoch"] == first.payload["epoch"]
                    && e.payload["save_sha256"] == save
            })
    }
}

/// Produce the external recording declaration directly from a managed PPST file.
pub fn inspect(path: &std::path::Path) -> Result<Value> {
    let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
        path,
        crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES,
    )?;
    let alignment = Boundary::from_save(&bytes)?;
    Ok(
        serde_json::json!({"path":path.canonicalize()?, "bytes":bytes.len(), "sha256":hex::encode(Sha256::digest(&bytes)), "alignment_frames":0, "alignment":alignment}),
    )
}

#[cfg(test)]
#[path = "psp_save_boundary_tests.rs"]
mod tests;
