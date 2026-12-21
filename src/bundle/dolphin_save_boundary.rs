//! A marked Dolphin VI-field state and its independently observed first interpreter dispatch.
use super::event::EventStreamReport;
use super::instruction_block::{self, Schema};
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES;
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const CPU: &str = "dolphin_ppc_instruction_block";
pub const FENCE: &str = "dolphin_ppc_save_fence";
pub const CLOCK: &str = "dolphin.ppc_core_timing";
pub const MAGIC: &[u8; 8] = b"DLPPCS01";
pub const WII_QUEUE_MAGIC: &[u8; 8] = b"DLPPCS02";
const MARKER_LIMIT: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub system: String,
    pub content_sha256: String,
    pub firmware_manifest_sha256: String,
    pub runtime_components_sha256: String,
    pub emulator_build: String,
    pub emulator_patchset_sha256: String,
    pub state_sha256: String,
    pub saved_frame: u64,
    pub opening_tick: u64,
    pub first_tick: u64,
    pub first_cells_le: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wii_acl_queue: Option<super::wii_acl_queue::SavedQueue>,
}

pub fn profile(classes: &[EventClassIdentity]) -> bool {
    classes.len() == 4
        && [CPU, FENCE, "frame_boundary", "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

pub(super) fn lower_hex(s: &str, bytes: usize) -> bool {
    s.len() == bytes * 2
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Boundary {
    pub(crate) fn validate(&self, frames: u64) -> Result<()> {
        ensure!(
            frames == 0
                && self.saved_frame < u64::MAX
                && self.first_tick >= self.opening_tick
                && matches!(self.system.as_str(), "gamecube" | "wii")
                && [
                    &self.content_sha256,
                    &self.firmware_manifest_sha256,
                    &self.runtime_components_sha256,
                    &self.emulator_build,
                    &self.emulator_patchset_sha256,
                    &self.state_sha256
                ]
                .into_iter()
                .all(|s| lower_hex(s, 32))
                && lower_hex(&self.first_cells_le, Schema::Dolphin.cells() * 4),
            "invalid Dolphin save boundary or first dispatch"
        );
        if let Some(queue) = &self.wii_acl_queue {
            ensure!(self.system == "wii", "Wii ACL queue on a GameCube marker");
            queue.validate()?;
        }
        Schema::Dolphin.validate(&hex::decode(&self.first_cells_le)?)?;
        Ok(())
    }

    pub(crate) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.adapter_id == "dolphin-native"
            && r.execution_profile.as_ref().is_some_and(|p| {
                let wii =
                    r.system == "wii" && *p == crate::launch::dolphin::wii_acl_recording_profile();
                if self.wii_acl_queue.is_some() {
                    return wii;
                }
                wii || *p == crate::launch::dolphin::instruction_recording_profile()
                    || (r.system == "gamecube"
                        && *p == crate::launch::dolphin::gc_pad_recording_profile())
            })
            && r.system == self.system
            && r.content.sha256.as_ref() == Some(&self.content_sha256)
            && r.firmware_manifest_sha256.as_ref() == Some(&self.firmware_manifest_sha256)
            && r.runtime_components_sha256.as_ref() == Some(&self.runtime_components_sha256)
            && r.emulator_build == self.emulator_build
            && r.emulator_patchset_sha256 == self.emulator_patchset_sha256
    }

    pub(crate) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        ensure!(
            class == CPU && domain == CLOCK && p["ordinal"] == 0 && tick == self.first_tick,
            "first restored Dolphin block ordinal, domain or tick differs"
        );
        let block = hex::decode(
            p["block_hex"]
                .as_str()
                .context("missing first Dolphin block")?,
        )?;
        let expected = hex::decode(&self.first_cells_le)?;
        let h = instruction_block::decode(Schema::Dolphin, &block, |ordinal, _, _, cells| {
            ensure!(
                ordinal != 0 || cells == expected,
                "first restored Dolphin dispatch cells differ"
            );
            Ok(())
        })?;
        ensure!(
            h.ordinal == 0 && h.tick == tick && p["rows"] == h.rows,
            "first restored Dolphin block header differs"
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
            && s.saved_block_rows > 0
            && close.payload["ordinal"] == s.saved_block_rows
            && first.payload["epoch"].as_u64().is_some_and(|e| e > 0)
            && [open, close].iter().all(|f| {
                f.class == FENCE
                    && f.clock.domain == CLOCK
                    && f.payload["epoch"] == first.payload["epoch"]
                    && f.payload["save_sha256"] == sha
            })
    }
}

// Current native State.cpp writer emits one LZ4 block for states smaller than LZ4_MAX_INPUT_SIZE.
// The first literal is DoState's one-byte is_wii flag. Dolphin itself decodes the device state.
fn verify_native(raw: &[u8], boundary: &Boundary) -> Result<()> {
    ensure!(
        raw.len() >= 32
            && raw[8..12] == [0; 4]
            && u32::from_le_bytes(raw[24..28].try_into()?) == 0xBAADBABEu32 + 192,
        "expected a Dolphin version 192 state"
    );
    let version_len = u32::from_le_bytes(raw[28..32].try_into()?) as usize;
    ensure!(version_len <= 4096, "Dolphin revision string exceeds bound");
    let data = raw
        .get(32 + version_len..)
        .context("truncated Dolphin revision string")?;
    ensure!(
        data.len() >= 38
            && data[..8] == [0x4d, 0x45, 1, 0, 16, 0, 0, 0]
            && data[16..32] == *b"EMUCAPPS\x05\0\0\0\x10\0\0\0",
        "expected the current presentation-preserving Dolphin LZ4 state"
    );
    let expanded = u64::from_le_bytes(data[8..16].try_into()?);
    let size = u32::from_le_bytes(data[32..36].try_into()?) as usize;
    ensure!(
        (1..=512 * 1024 * 1024).contains(&expanded) && size == data.len() - 36,
        "invalid bounded Dolphin state length or trailing data"
    );
    let mut lz = &data[36..];
    let mut readout = boundary
        .wii_acl_queue
        .as_ref()
        .map(|q| super::wii_acl_queue::QueueReadout::new(q, expanded))
        .transpose()?;
    let mut produced = 0u64;
    while let Some((&token, rest)) = lz.split_first() {
        lz = rest;
        let literals = lz_len(&mut lz, token >> 4)?;
        let (literal, rest) = lz
            .split_at_checked(literals)
            .context("truncated Dolphin state literals")?;
        if produced == 0 {
            ensure!(
                literal.first() == Some(&u8::from(boundary.system == "wii")),
                "raw Dolphin state hardware differs"
            );
        }
        produced += literals as u64;
        ensure!(produced <= expanded, "Dolphin literals exceed stated size");
        if let Some(r) = &mut readout {
            r.literals(literal);
        }
        if rest.is_empty() {
            break;
        }
        let (off, rest) = rest
            .split_at_checked(2)
            .context("missing Dolphin LZ4 offset")?;
        let distance = u16::from_le_bytes(off.try_into()?) as u64;
        ensure!(
            distance > 0 && distance <= produced,
            "invalid Dolphin LZ4 back-reference"
        );
        lz = rest;
        let count = 4 + lz_len(&mut lz, token & 15)?;
        produced += count as u64;
        ensure!(
            produced < expanded && !lz.is_empty(),
            "invalid Dolphin state match or end"
        );
        if let Some(r) = &mut readout {
            r.back_reference(distance as usize, count);
        }
    }
    ensure!(
        produced == expanded && hex::encode(Sha256::digest(raw)) == boundary.state_sha256,
        "raw Dolphin state length or SHA-256 differs"
    );
    if let (Some(r), Some(queue)) = (readout, &boundary.wii_acl_queue) {
        r.verify(queue)?;
    }
    Ok(())
}

fn lz_len(input: &mut &[u8], n: u8) -> Result<usize> {
    let mut len = usize::from(n);
    if n == 15 {
        loop {
            let (&next, rest) = input
                .split_first()
                .context("truncated Dolphin LZ4 length")?;
            *input = rest;
            len = len
                .checked_add(usize::from(next))
                .context("Dolphin LZ4 length overflow")?;
            if next != 255 {
                break;
            }
        }
    }
    Ok(len)
}

pub fn unpack(bytes: &[u8]) -> Result<(Boundary, &[u8])> {
    let with_queue = bytes.starts_with(WII_QUEUE_MAGIC);
    ensure!(
        (12..=CORE_MAX_RECORDING_STATE_BYTES).contains(&(bytes.len() as u64))
            && (with_queue || bytes.starts_with(MAGIC)),
        "expected qualified marked Dolphin state"
    );
    let len = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(
        len <= if with_queue { 16384 } else { MARKER_LIMIT },
        "Dolphin marker exceeds limit"
    );
    let marker = bytes
        .get(12..12 + len)
        .context("truncated Dolphin marker")?;
    let boundary: Boundary = serde_json::from_slice(marker)?;
    ensure!(
        with_queue == boundary.wii_acl_queue.is_some(),
        "Wii ACL sideband and marker version differ"
    );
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
#[path = "dolphin_save_boundary_tests.rs"]
mod tests;
