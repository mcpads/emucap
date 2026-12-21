//! Marked native VSync state and independent EE interpreter calibration.
use super::event::EventStreamReport;
use super::instruction_block::{self, Schema};
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES as LIMIT;
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read};
pub const CPU: &str = "ps2_ee_instruction_block";
pub const FENCE: &str = "ps2_ee_save_fence";
pub const CLOCK: &str = "pcsx2.ee_interpreter_cycle_q3";
const PENDING: &[u8; 8] = b"PSEEP001";
const CALIBRATED: &[u8; 8] = b"PSEES001";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub system: String,
    pub cpu: String,
    pub content_sha256: String,
    pub firmware_manifest_sha256: String,
    pub runtime_components_sha256: String,
    pub emulator_build: String,
    pub emulator_patchset_sha256: String,
    pub source_launch_id: String,
    pub state_sha256: String,
    pub state_bytes: u64,
    pub saved_frame: u64,
    pub opening_tick: u64,
    pub original_ordinal: u64,
    pub parked_pc: u32,
    pub cards: [Option<Card>; 2],
    pub first_tick: Option<u64>,
    pub first_cells_le: Option<String>,
}
pub fn profile(classes: &[EventClassIdentity]) -> bool {
    classes.len() == 4
        && [CPU, FENCE, "frame_boundary", "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Card {
    pub bytes: u64,
    pub sio_checksum: u64,
    pub sha256: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Native {
    pub frame: u64,
    pub tick: u64,
    pub ordinal: u64,
    pub pc: u32,
    pub cards: [Option<Card>; 2],
}

pub fn read_native(raw: &[u8]) -> Result<Native> {
    ensure!(
        raw.len() as u64 <= LIMIT && raw.starts_with(b"PK\x03\x04"),
        "expected native PCSX2 ZIP"
    );
    let mut zip = zip::ZipArchive::new(Cursor::new(raw))?;
    let tail = raw
        .get(raw.len().saturating_sub(22)..)
        .context("missing ZIP trailer")?;
    ensure!(
        tail.len() == 22
            && tail.starts_with(b"PK\x05\x06")
            && tail[4..8] == [0; 4]
            && tail[8..10] == tail[10..12]
            && tail[20..] == [0; 2]
            && u16::from_le_bytes(tail[10..12].try_into()?) as usize == zip.len()
            && zip.len() <= 64
            && zip.offset() == 0
            && !zip.has_overlapping_files()?,
        "unsupported, duplicate, overlapping or truncated PCSX2 ZIP members"
    );
    for member in [
        "eeMemory.bin",
        "iopMemory.bin",
        "eeHwRegs.bin",
        "iopHwRegs.bin",
        "Scratchpad.bin",
        "vu0Memory.bin",
        "vu1Memory.bin",
        "vu0MicroMem.bin",
        "vu1MicroMem.bin",
        "SPU2.bin",
        "PAD.bin",
        "GS.bin",
    ] {
        ensure!(
            zip.index_for_name(member).is_some(),
            "missing native ZIP member {member}"
        );
    }
    let data =
        |zip: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str, limit: u64| -> Result<Vec<u8>> {
            let member = zip.by_name(name)?;
            ensure!(
                !member.encrypted() && member.size() <= limit,
                "invalid state ZIP member"
            );
            let size = member.size() as usize;
            let mut bytes = Vec::with_capacity(size);
            member.take(limit + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() == size, "invalid state member size");
            Ok(bytes)
        };
    let version = data(&mut zip, "PCSX2 Savestate Version.id", 36)?;
    ensure!(
        version.len() == 36 && version[..4] == 0x9a590000u32.to_le_bytes(),
        "unsupported native PS2 state version"
    );
    let m = data(&mut zip, "EmuCap EE VSync Origin v1.bin", 132)?;
    ensure!(
        m.len() == 132 && &m[..8] == b"EEVIF001",
        "invalid EE VSync member"
    );
    let mut cards = [None, None];
    for (card, wire) in cards.iter_mut().zip(m[36..].as_chunks::<48>().0.iter()) {
        let bytes = u64::from_le_bytes(wire[..8].try_into()?);
        if bytes == 0 {
            ensure!(wire.iter().all(|&v| v == 0), "invalid absent PCSX2 card");
        } else {
            ensure!(
                bytes <= 131072 * 528 && bytes.is_multiple_of(528),
                "invalid PCSX2 card geometry"
            );
            *card = Some(Card {
                bytes,
                sio_checksum: u64::from_le_bytes(wire[8..16].try_into()?),
                sha256: hex::encode(&wire[16..]),
            });
        }
    }
    let native = Native {
        cards,
        frame: u64::from_le_bytes(m[8..16].try_into()?),
        tick: u64::from_le_bytes(m[16..24].try_into()?),
        ordinal: u64::from_le_bytes(m[24..32].try_into()?),
        pc: u32::from_le_bytes(m[32..36].try_into()?),
    };
    let phase = data(&mut zip, "EmuCap EE Interpreter Phase v1.bin", 20)?;
    ensure!(
        phase.len() == 20
            && phase[16..20] == 1u32.to_le_bytes()
            && u32::from_le_bytes(phase[12..16].try_into()?) <= 1,
        "invalid saved EE interpreter VSync phase"
    );
    let internal = data(&mut zip, "PCSX2 Internal Structures.dat", 16 * 1024 * 1024)?;
    ensure!(
        internal.len() > 301 && &internal[..4] == b"BIOS" && internal[4..32] == [0; 28],
        "missing saved BIOS tag"
    );
    let elf_len = u32::from_le_bytes(internal[296..300].try_into()?) as usize;
    ensure!(
        elf_len <= 4096 && 301 + elf_len + 32 + 1096 <= internal.len(),
        "truncated saved EE register bank"
    );
    let tag = &internal[301 + elf_len..];
    ensure!(
        tag.starts_with(b"cpuRegs") && tag[7..32] == [0; 25],
        "missing serialized EE register tag"
    );
    let bank = &tag[32..];
    let pc = u32::from_le_bytes(bank[680..684].try_into()?);
    let cycle = u64::from_le_bytes(bank[1088..1096].try_into()?);
    let phase_cycles = u32::from_le_bytes(phase[..4].try_into()?);
    ensure!(
        native.pc == pc
            && cycle
                .checked_mul(8)
                .and_then(|v| v.checked_add(phase_cycles.into()))
                == Some(native.tick),
        "native VSync marker differs from serialized EE registers/phase"
    );
    Ok(native)
}

impl Boundary {
    fn validate_phase(&self, calibrated: bool) -> Result<()> {
        use super::dolphin_save_boundary::lower_hex;
        ensure!(
            self.cpu == "ee"
                && self.system == "ps2"
                && self.saved_frame < u64::MAX
                && self.opening_tick < u64::MAX
                && self.state_bytes < LIMIT
                && self
                    .source_launch_id
                    .strip_prefix("launch-")
                    .is_some_and(|s| !s.is_empty()
                        && s.len() <= 120
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
                && [
                    &self.content_sha256,
                    &self.firmware_manifest_sha256,
                    &self.runtime_components_sha256,
                    &self.emulator_build,
                    &self.emulator_patchset_sha256,
                    &self.state_sha256
                ]
                .iter()
                .all(|s| lower_hex(s, 32)),
            "invalid marked EE identity"
        );
        ensure!(
            self.first_tick.is_some() == calibrated && self.first_cells_le.is_some() == calibrated,
            "incorrect EE calibration phase"
        );
        if let (Some(tick), Some(cells)) = (self.first_tick, &self.first_cells_le) {
            ensure!(
                tick >= self.opening_tick && lower_hex(cells, 292 * 4),
                "invalid first EE state/tick"
            );
            Schema::EmotionEngine.validate(&hex::decode(cells)?)?;
        }
        Ok(())
    }
    fn check_raw(&self, raw: &[u8]) -> Result<()> {
        ensure!(
            raw.len() as u64 == self.state_bytes
                && self.state_sha256 == hex::encode(Sha256::digest(raw)),
            "native ZIP digest or length differs"
        );
        ensure!(
            read_native(raw)?
                == Native {
                    frame: self.saved_frame,
                    tick: self.opening_tick,
                    ordinal: self.original_ordinal,
                    pc: self.parked_pc,
                    cards: self.cards.clone(),
                },
            "native EE marker differs from declaration"
        );
        Ok(())
    }
    pub(crate) fn validate(&self, frames: u64) -> Result<()> {
        ensure!(frames == 0, "EE restore requires immediate VSync");
        self.validate_phase(true)
    }
    pub(crate) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        self.system == r.system
            && r.adapter_id == "pcsx2-rust-pine"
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
            class == CPU
                && domain == CLOCK
                && p["ordinal"] == 0
                && tick == self.first_tick.unwrap_or(u64::MAX),
            "first restored EE block ordinal, domain or tick differs"
        );
        let block = hex::decode(p["block_hex"].as_str().context("missing first EE block")?)?;
        let expected = hex::decode(
            self.first_cells_le
                .as_deref()
                .context("missing first EE row")?,
        )?;
        let h =
            instruction_block::decode(Schema::EmotionEngine, &block, |ordinal, _, _, cells| {
                ensure!(
                    ordinal != 0 || cells == expected,
                    "first restored EE dispatch cells differ"
                );
                Ok(())
            })?;
        ensure!(
            h.ordinal == 0 && h.tick == tick && p["rows"] == h.rows,
            "first restored EE block header differs"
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
            && first.clock.tick == self.first_tick.unwrap_or(u64::MAX)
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

pub fn pack(marker: &Boundary, raw: &[u8]) -> Result<Vec<u8>> {
    let calibrated = marker.first_cells_le.is_some();
    marker.validate_phase(calibrated)?;
    marker.check_raw(raw)?;
    let json = serde_json::to_vec(marker)?;
    ensure!(
        json.len() <= 8192 && (12 + json.len() + raw.len()) as u64 <= LIMIT,
        "oversized PCSX2 envelope"
    );
    let mut result = Vec::with_capacity(12 + json.len() + raw.len());
    result.extend_from_slice(if calibrated { CALIBRATED } else { PENDING });
    result.extend_from_slice(&(json.len() as u32).to_le_bytes());
    result.extend_from_slice(&json);
    result.extend_from_slice(raw);
    Ok(result)
}

pub fn unpack(bytes: &[u8], calibrated: bool) -> Result<(Boundary, &[u8])> {
    ensure!(
        (12..=LIMIT).contains(&(bytes.len() as u64))
            && bytes.starts_with(if calibrated { CALIBRATED } else { PENDING }),
        "unexpected PCSX2 calibration phase"
    );
    let n = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(n <= 8192, "oversized PCSX2 marker");
    let (header, raw) = bytes[12..]
        .split_at_checked(n)
        .context("truncated PCSX2 marker")?;
    let marker: Boundary = serde_json::from_slice(header)?;
    marker.validate_phase(calibrated)?;
    marker.check_raw(raw)?;
    Ok((marker, raw))
}

pub fn inspect(path: &std::path::Path) -> Result<Value> {
    let bytes = crate::path_safety::read_bounded_regular_file_no_follow(path, LIMIT)?;
    let (marker, _) = unpack(&bytes, true)?;
    Ok(
        json!({"path":path.canonicalize()?,"sha256":hex::encode(Sha256::digest(&bytes)),"bytes":bytes.len(),"alignment_frames":0,"alignment":marker}),
    )
}
