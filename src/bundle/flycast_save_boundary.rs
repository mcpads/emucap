//! Dreamcast VBlank continuation and the first SH-4 instruction fetched after restore.
use super::event::EventStreamReport;
use super::instruction_block::Schema;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES;
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const CPU: &str = "dreamcast_sh4_instruction";
pub const FENCE: &str = "dreamcast_sh4_save_fence";
pub const CLOCK: &str = "flycast.sh4_interpreter";
pub const MAGIC: &[u8; 8] = b"DCSHSA01";
const MARKER_LIMIT: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub system: String,
    pub content_sha256: String,
    pub firmware_manifest_sha256: String,
    pub binary_sha256: String,
    pub patchset_sha256: String,
    pub cpu: String,
    pub source_launch_id: String,
    pub source_park: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maple_queue_offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maple_queue_count: Option<u32>,
    pub state_bytes: u64,
    pub state_sha256: String,
    pub saved_frame: u64,
    pub opening_tick: u64,
    pub first_tick: u64,
    pub first_cells_le: String,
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
    pub(crate) fn validate(&self, frames: u64) -> Result<()> {
        ensure!(
            frames == 0
                && self.system == "dreamcast"
                && self.cpu == "sh4"
                && self.saved_frame < u64::MAX
                && self.first_tick >= self.opening_tick
                && matches!(self.source_park.as_str(), "post_scheduler" | "post_opcode"),
            "invalid Dreamcast marked VBlank or SH-4 continuation"
        );
        let generation = self.source_launch_id.strip_prefix("launch-").unwrap_or("");
        ensure!(
            !generation.is_empty()
                && generation.len() <= 120
                && generation
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "invalid Flycast source launch"
        );
        ensure!(
            [
                &self.binary_sha256,
                &self.patchset_sha256,
                &self.content_sha256,
                &self.firmware_manifest_sha256,
                &self.state_sha256
            ]
            .into_iter()
            .all(|s| lower_hex(s, 32))
                && (32..CORE_MAX_RECORDING_STATE_BYTES).contains(&self.state_bytes)
                && lower_hex(&self.first_cells_le, Schema::Sh4.cells() * 4),
            "invalid Dreamcast save identity or dispatch width"
        );
        let cells = hex::decode(&self.first_cells_le)?;
        Schema::Sh4.validate(&cells)?;
        ensure!(
            cells[8..12] == [0; 4],
            "restored SH-4 first dispatch is inside a delay slot"
        );
        Ok(())
    }

    pub(crate) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.adapter_id == "flycast-native"
            && r.execution_profile.as_ref()
                == Some(&crate::launch::flycast::instruction_recording_profile())
            && matches!(r.system.as_str(), "dc" | "dreamcast")
            && r.content.sha256.as_ref() == Some(&self.content_sha256)
            && r.firmware_manifest_sha256.as_ref() == Some(&self.firmware_manifest_sha256)
            && r.emulator_build == self.binary_sha256
            && r.emulator_patchset_sha256 == self.patchset_sha256
    }

    pub(crate) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        ensure!(
            class == CPU && domain == CLOCK && tick == self.first_tick && p["ordinal"] == 0,
            "first restored SH-4 dispatch domain, ordinal or tick differs"
        );
        let expected = hex::decode(&self.first_cells_le)?;
        let mut actual = Vec::with_capacity(expected.len());
        for key in [
            "pc",
            "opcode",
            "slot_kind",
            "fetch_sr",
            "sr",
            "fpscr",
            "pr",
            "gbr",
            "vbr",
            "ssr",
            "spc",
            "sgr",
            "dbr",
            "fpul",
            "mach",
            "macl",
        ] {
            let value = p[key]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .with_context(|| format!("invalid SH-4 {key}"))?;
            actual.extend(value.to_le_bytes());
        }
        for (key, bytes) in [
            ("gpr_le", 64),
            ("r_bank_le", 32),
            ("fr_bits_le", 64),
            ("xf_bits_le", 64),
        ] {
            let bank = p[key]
                .as_str()
                .with_context(|| format!("missing SH-4 {key}"))?;
            ensure!(bank.len() == bytes * 2, "invalid SH-4 bank width");
            actual.extend(hex::decode(bank)?);
        }
        ensure!(
            actual == expected,
            "first restored SH-4 registers or fetched opcode differ"
        );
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
            && open.frame == start
            && open.sequence == 1
            && first.frame == start
            && first.sequence > open.sequence
            && first.sequence < close.sequence
            && open.clock.tick == self.opening_tick
            && first.clock.tick == self.first_tick
            && first.clock.tick <= close.clock.tick
            && close.sequence.checked_add(2) == Some(s.records)
            && close.frame.checked_add(1) == Some(end)
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == 0
            && s.class_counts.get(CPU).copied().unwrap_or_default() > 0
            && close.payload["ordinal"].as_u64() == s.class_counts.get(CPU).copied()
            && first.payload["epoch"].as_u64().is_some_and(|e| e > 0)
            && [open, close].iter().all(|f| {
                f.class == FENCE
                    && f.clock.domain == CLOCK
                    && f.payload["epoch"] == first.payload["epoch"]
                    && f.payload["save_sha256"] == sha
            })
    }
}

// EMUCAPFC + serializer 854, Dreamcast 16 MiB layout. Between the AICA MIDI
// queue and mcfg_SerializeDevices, only the GD-ROM DMA and PIO payloads vary.
fn native_maple_count(raw: &[u8]) -> Result<(usize, u32)> {
    fn word(raw: &[u8], at: usize) -> Result<u32> {
        let bytes = raw
            .get(at..)
            .and_then(|tail| tail.get(..4))
            .ok_or_else(|| anyhow::anyhow!("truncated Flycast queue layout"))?;
        Ok(u32::from_le_bytes(bytes.try_into()?))
    }
    let midi_bytes = word(raw, 2_137_906)? as usize;
    let dma_at = 2_274_442usize
        .checked_add(midi_bytes)
        .ok_or_else(|| anyhow::anyhow!("invalid Flycast MIDI queue length"))?;
    let dma_bytes = word(raw, dma_at)? as usize;
    ensure!(dma_bytes <= 2352 * 16, "invalid Flycast GD-ROM DMA length");
    let pio_at = dma_at
        .checked_add(12 + dma_bytes)
        .ok_or_else(|| anyhow::anyhow!("invalid Flycast GD-ROM DMA offset"))?;
    let pio_words = word(raw, pio_at)? as usize;
    ensure!(pio_words <= 32768, "invalid Flycast GD-ROM PIO length");
    let queue_at = pio_at
        .checked_add(69 + 2 * pio_words)
        .ok_or_else(|| anyhow::anyhow!("invalid Flycast GD-ROM PIO offset"))?;
    Ok((queue_at, word(raw, queue_at)?))
}

fn verify_native(raw: &[u8], marker: &Boundary) -> Result<()> {
    ensure!(
        raw.len() >= 32 && raw.starts_with(b"EMUCAPFC") && raw.len() as u64 == marker.state_bytes,
        "expected a complete managed Flycast state"
    );
    match (marker.maple_queue_offset, marker.maple_queue_count) {
        (Some(offset), Some(count)) => {
            ensure!(
                native_maple_count(raw)? == (usize::try_from(offset)?, count),
                "marked Maple queue index does not match the raw serializer layout"
            );
        }
        (None, None) => (),
        _ => anyhow::bail!("incomplete Maple queue binding"),
    }
    let word = |offset| u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap());
    ensure!(
        word(8) <= 5
            && word(12) <= 4
            && u64::from_le_bytes(raw[16..24].try_into()?) == raw.len() as u64 - 24,
        "invalid Flycast interpreter continuation or payload length"
    );
    ensure!(
        word(24) == 854 && word(28) == 0x01000000,
        "unsupported Flycast serializer or Dreamcast RAM size"
    );
    ensure!(
        hex::encode(Sha256::digest(raw)) == marker.state_sha256,
        "Flycast native save SHA-256 differs"
    );
    Ok(())
}

pub fn unpack(bytes: &[u8]) -> Result<(Boundary, &[u8])> {
    ensure!(
        (12..=CORE_MAX_RECORDING_STATE_BYTES).contains(&(bytes.len() as u64))
            && bytes.starts_with(MAGIC),
        "expected qualified marked Flycast state"
    );
    let len = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(len <= MARKER_LIMIT, "Flycast marker exceeds limit");
    let marker = bytes
        .get(12..12 + len)
        .context("truncated Flycast marker")?;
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
#[path = "flycast_save_boundary_tests.rs"]
mod tests;
