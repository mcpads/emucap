//! An exact MAME state and the first restored main-CPU dispatch observed from those bytes.
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::event::EventStreamReport;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES;

pub const CPU: &str = "neogeo_m68k_instruction";
pub const FENCE: &str = "neogeo_m68k_save_fence";
pub const CLOCK: &str = "mame.device_execute";
pub const MAGIC: &[u8; 8] = b"NGM68K01";
const MARKER_LIMIT: usize = 4096;
const STATE_EXPANSION_LIMIT: u64 = 128 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub system: String,
    pub driver: String,
    pub content_sha256: String,
    pub firmware_manifest_sha256: String,
    pub loaded_rom_regions_sha256: String,
    pub emulator_build: String,
    pub emulator_patchset_sha256: String,
    pub state_sha256: String,
    pub saved_frame: u64,
    pub opening_tick: u64,
    pub first_row_le: String,
}

pub fn profile(classes: &[EventClassIdentity]) -> bool {
    classes.len() == 4
        && [CPU, FENCE, "frame_boundary", "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

fn lower_hex(s: &str, bytes: usize) -> bool {
    s.len() == bytes * 2
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Boundary {
    fn row(&self) -> Result<[u8; 96]> {
        ensure!(
            lower_hex(&self.first_row_le, 96),
            "expected a full 96-byte 68000 dispatch row"
        );
        let mut buf = [0; 96];
        hex::decode_to_slice(&self.first_row_le, &mut buf)?;
        Ok(buf)
    }
    pub(crate) fn validate(&self, frames: u64) -> Result<()> {
        let row = self.row()?;
        let pc = u32::from_le_bytes(row[16..20].try_into()?);
        ensure!(
            frames == 0
                && self.saved_frame < u64::MAX
                && self.driver.len() <= 18
                && !self.driver.is_empty()
                && self
                    .driver
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                && match self.system.as_str() {
                    "neogeo_aes" => self.driver == "aes",
                    "neogeo_cd" => self.driver == "neocdz",
                    "neogeo_mvs" => !matches!(self.driver.as_str(), "aes" | "neocdz"),
                    _ => false,
                }
                && [
                    &self.content_sha256,
                    &self.firmware_manifest_sha256,
                    &self.loaded_rom_regions_sha256,
                    &self.emulator_build,
                    &self.emulator_patchset_sha256,
                    &self.state_sha256
                ]
                .into_iter()
                .all(|s| lower_hex(s, 32))
                && row[..8] == [0; 8]
                && u64::from_le_bytes(row[8..16].try_into()?) >= self.opening_tick
                && pc & 1 == 0,
            "invalid marked Neo Geo save boundary"
        );
        Ok(())
    }
    pub(crate) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.adapter_id == "mame-neogeo-rust-gdb"
            && r.system == self.system
            && r.content.sha256.as_ref() == Some(&self.content_sha256)
            && r.firmware_manifest_sha256.as_ref() == Some(&self.firmware_manifest_sha256)
            && r.loaded_rom_regions_sha256.as_ref() == Some(&self.loaded_rom_regions_sha256)
            && r.emulator_build == self.emulator_build
            && r.emulator_patchset_sha256 == self.emulator_patchset_sha256
    }
    pub(crate) fn check_save(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            unpack(bytes)?.0 == *self,
            "Neo Geo marked state differs from its declaration"
        );
        Ok(())
    }
    pub(crate) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        let row = self.row()?;
        let word = |i: usize| u32::from_le_bytes(row[i..i + 4].try_into().unwrap());
        let half = |i: usize| u16::from_le_bytes(row[i..i + 2].try_into().unwrap());
        ensure!(
            class == CPU
                && domain == CLOCK
                && p["ordinal"] == 0
                && tick == u64::from_le_bytes(row[8..16].try_into()?)
                && p["pc"] == word(16)
                && p["opcode"] == half(20)
                && p["sr"] == half(22)
                && p["usp"] == word(88)
                && p["ssp"] == word(92),
            "restored M68000 dispatch differs in PC, opcode, tick or status/stack"
        );
        for i in 0..8 {
            ensure!(
                p[format!("d{i}")] == word(24 + 4 * i) && p[format!("a{i}")] == word(56 + 4 * i),
                "restored M68000 D{i}/A{i} differs"
            );
        }
        Ok(())
    }
    pub(crate) fn matches_fences(
        &self,
        s: &EventStreamReport,
        start: u64,
        end: u64,
        sha: &str,
    ) -> bool {
        let (Some(first), [open, close]) = (&s.first_save_dispatch, s.save_fences.as_slice())
        else {
            return false;
        };
        s.class_counts.get(FENCE) == Some(&2)
            && start == self.saved_frame
            && open.sequence == 1
            && open.frame == start
            && if s.class_counts.contains_key(super::neogeo_controller::FENCE) {
                first.sequence >= 3 && first.sequence < close.sequence
            } else {
                first.sequence == 2
            }
            && first.frame == start
            && open.clock.tick == self.opening_tick
            && open.clock.tick <= first.clock.tick
            && close.sequence.checked_add(2) == Some(s.records)
            && close.frame.checked_add(1) == Some(end)
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == 0
            && close.payload["ordinal"].as_u64() == s.class_counts.get(CPU).copied()
            && close.clock.tick >= first.clock.tick
            && first.payload["epoch"].as_u64().is_some_and(|x| x > 0)
            && [open, close].iter().all(|f| {
                f.class == FENCE
                    && f.clock.domain == CLOCK
                    && f.payload["epoch"] == first.payload["epoch"]
                    && f.payload["save_sha256"] == sha
            })
    }
}

// The header includes the MAME driver and the native registered-item layout signature.
// MAME checks that signature against its own item table on every native load.
fn verify_native(raw: &[u8], boundary: &Boundary) -> Result<()> {
    ensure!(
        raw.len() > 32 && raw.starts_with(b"MAMESAVE") && raw[8] == 2 && matches!(raw[9], 0 | 2),
        "expected a native MAME version 2 state"
    );
    let driver = &raw[10..28];
    let end = driver.iter().position(|b| *b == 0).unwrap_or(driver.len());
    ensure!(
        &driver[..end] == boundary.driver.as_bytes() && driver[end..].iter().all(|b| *b == 0),
        "MAME state driver differs from marked machine"
    );
    ensure!(
        hex::encode(Sha256::digest(raw)) == boundary.state_sha256,
        "raw MAME state SHA-256 differs"
    );
    let compressed = &raw[32..];
    let mut decode = flate2::Decompress::new(true);
    let mut scratch = [0; 32768];
    loop {
        let (input, output) = (decode.total_in(), decode.total_out());
        let status = decode.decompress(
            &compressed[input as usize..],
            &mut scratch,
            flate2::FlushDecompress::None,
        )?;
        ensure!(
            decode.total_out() <= STATE_EXPANSION_LIMIT,
            "MAME state exceeds expanded limit"
        );
        if status == flate2::Status::StreamEnd {
            ensure!(
                decode.total_in() == compressed.len() as u64 && decode.total_out() > 0,
                "MAME state has empty payload or trailing bytes"
            );
            break;
        }
        ensure!(
            decode.total_in() != input || decode.total_out() != output,
            "truncated MAME state stream"
        );
    }
    Ok(())
}

pub fn mark(raw: &[u8], boundary: Boundary) -> Result<Vec<u8>> {
    boundary.validate(0)?;
    let marker = serde_json::to_vec(&boundary)?;
    ensure!(
        marker.len() <= MARKER_LIMIT
            && raw.len() as u64 <= CORE_MAX_RECORDING_STATE_BYTES - (12 + marker.len()) as u64,
        "Neo Geo marker or state exceeds limit"
    );
    verify_native(raw, &boundary)?;
    let mut out = Vec::with_capacity(12 + marker.len() + raw.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(marker.len() as u32).to_le_bytes());
    out.extend_from_slice(&marker);
    out.extend_from_slice(raw);
    Ok(out)
}

pub fn unpack(bytes: &[u8]) -> Result<(Boundary, &[u8])> {
    ensure!(
        (12..=CORE_MAX_RECORDING_STATE_BYTES).contains(&(bytes.len() as u64))
            && bytes.starts_with(MAGIC),
        "expected qualified marked Neo Geo state"
    );
    let len = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(len <= MARKER_LIMIT, "Neo Geo marker exceeds limit");
    let marker = bytes
        .get(12..12 + len)
        .context("truncated Neo Geo marker")?;
    let boundary: Boundary = serde_json::from_slice(marker)?;
    boundary.validate(0)?;
    let raw = &bytes[12 + len..];
    verify_native(raw, &boundary)?;
    Ok((boundary, raw))
}

pub fn inspect(path: &std::path::Path) -> Result<Value> {
    let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
        path,
        CORE_MAX_RECORDING_STATE_BYTES,
    )?;
    let (boundary, _) = unpack(&bytes)?;
    Ok(
        serde_json::json!({"path":path.canonicalize()?,"sha256":hex::encode(Sha256::digest(&bytes)),"bytes":bytes.len(),"alignment_frames":0,"alignment":boundary}),
    )
}

#[cfg(test)]
#[path = "neogeo_save_boundary_tests.rs"]
mod tests;
