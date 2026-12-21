//! Original and independently restored observations of the first consumed V810 opcode.
use super::event::EventStreamReport;
use super::mednafen_saved_fields::NativeFields;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) const CPU: &str = "pcfx_cpu_instruction";
pub(crate) const FENCE: &str = "pcfx_v810_save_fence";
const DOMAIN: &str = "pcfx.v810_clock";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub cpu: String,
    pub save_sha256: String,
    pub save_bytes: u64,
    pub disc_game_md5: String,
    pub media_graph_sha256: String,
    pub bios_sha256: String,
    pub source_frame: u64,
    pub source_clock_tick: u64,
    pub clock_delta: u64,
    pub pc: u32,
    pub opcode: u16,
    pub accurate: bool,
    pub r: [u32; 32],
    pub restored_opening_tick: u64,
    pub host_sha256: String,
    pub patchset_sha256: String,
    pub eipc: u32,
    pub eipsw: u32,
    pub fepc: u32,
    pub fepsw: u32,
    pub ecr: u32,
    pub psw: u32,
    pub pir: u32,
    pub tkcw: u32,
    pub chcw: u32,
    pub addtre: u32,
}

pub fn profile(classes: &[EventClassIdentity]) -> bool {
    classes.len() == 4
        && [CPU, FENCE, "frame_boundary", "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

pub(super) fn native_save(bytes: &[u8]) -> Result<&[u8]> {
    ensure!(
        bytes.starts_with(b"FXV8CAL1") && (12..=64 << 20).contains(&bytes.len()),
        "expected calibrated PC-FX save"
    );
    let n = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(
        (1..=8192).contains(&n) && n < bytes.len() - 12,
        "invalid calibration header size"
    );
    Ok(&bytes[12 + n..])
}

pub(super) fn cpu_fence(
    origin: super::recording_manifest::RecordingOrigin,
    saved: bool,
) -> Result<&'static str> {
    use super::recording_manifest::RecordingOrigin;
    match (origin, saved) {
        (RecordingOrigin::ResetRelease | RecordingOrigin::NextFrameBoundary, false) => {
            Ok("pcfx_instruction_fence")
        }
        (RecordingOrigin::ExternalSaveAlignment, true) => Ok(FENCE),
        _ => anyhow::bail!("PC-FX dispatch fence differs from recording origin"),
    }
}

impl Boundary {
    pub fn from_save(bytes: &[u8]) -> Result<Self> {
        Self::from_recording(bytes, None)
    }

    fn from_recording(bytes: &[u8], recording_launch: Option<&str>) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Marker {
            first: Boundary,
            source_launch: String,
            calibration_launch: String,
        }
        let raw = native_save(bytes)?;
        let n = bytes.len() - raw.len() - 12;
        let marker: Marker = serde_json::from_slice(&bytes[12..12 + n])?;
        ensure!(
            [&marker.source_launch, &marker.calibration_launch]
                .iter()
                .all(|id| !id.is_empty()
                    && id.len() <= 96
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
                && marker.source_launch != marker.calibration_launch
                && recording_launch
                    .is_none_or(|id| id != marker.source_launch && id != marker.calibration_launch),
            "missing independent launch identities"
        );
        let mut result = marker.first;
        result.validate(0, raw.len() as u64, &hex::encode(Sha256::digest(raw)))?;
        let fields = NativeFields::read(raw, &[b"MAIN", b"V810"])?;
        fields.verify_history(raw, 217, "PC-FX")?;
        let w = fields.wrapper;
        ensure!(
            w.starts_with(b"ECHFXFRMpcfx")
                && w[12..24] == [0; 12]
                && hex::encode(&w[24..40]) == result.disc_game_md5
                && hex::encode(&w[72..104]) == result.bios_sha256
                && u64::from_le_bytes(w[104..112].try_into()?) == result.source_clock_tick
                && u64::from_le_bytes(w[112..120].try_into()?) == result.source_frame
                && hex::encode(&w[120..152]) == result.media_graph_sha256
                && w[152] == u8::from(result.accurate)
                && w[153..185] == Sha256::digest(marker.source_launch.as_bytes())[..],
            "PC-FX marker disagrees with sealed optical frame"
        );
        ensure!(
            fields.scalar(b"MAIN", b"ClockOriginsPresent", 1)? == 1
                && fields.scalar(b"MAIN", b"timestamp", 4)? == result.restored_opening_tick
                && fields.field(b"V810", b"P_REG")?.len() == 128
                && fields.field(b"V810", b"S_REG")?.len() == 128,
            "missing native V810 state or restored clock origin"
        );
        result.save_bytes = bytes.len() as u64;
        result.save_sha256 = hex::encode(Sha256::digest(bytes));
        Ok(result)
    }

    pub(super) fn validate(&self, frames: u64, bytes: u64, digest: &str) -> Result<()> {
        ensure!(
            self.cpu == "v810"
                && frames == 0
                && self.source_frame > 0
                && self
                    .restored_opening_tick
                    .checked_add(self.clock_delta)
                    .is_some()
                && self.r[0] == 0
                && super::publish::valid_hex_digest(&self.host_sha256, 32)
                && super::publish::valid_hex_digest(&self.patchset_sha256, 32)
                && self.save_bytes == bytes
                && self.save_sha256 == digest
                && self.pc & 1 == 0
                && super::publish::valid_hex_digest(&self.disc_game_md5, 16)
                && super::publish::valid_hex_digest(&self.media_graph_sha256, 32)
                && super::publish::valid_hex_digest(&self.bios_sha256, 32),
            "invalid calibrated PC-FX V810 frame save declaration"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "pcfx"
            && r.adapter_id == "mednafen"
            && r.emulator_build == self.host_sha256
            && r.emulator_patchset_sha256 == self.patchset_sha256
            && r.content.sha256.as_deref() == Some(&self.media_graph_sha256)
    }
    pub(super) fn check_bytes(
        &self,
        bytes: &[u8],
        runtime: Option<&RuntimeIdentity>,
    ) -> Result<()> {
        ensure!(
            Self::from_recording(bytes, runtime.map(|r| r.launch_id.as_str()))? == *self,
            "PC-FX V810 dispatch, disc graph, BIOS or frame differs from saved bytes"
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
                && self.restored_opening_tick.checked_add(self.clock_delta) == Some(tick)
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["opcode"] == self.opcode
                && p["accurate"] == self.accurate
                && p["eipc"] == self.eipc
                && p["eipsw"] == self.eipsw
                && p["fepc"] == self.fepc
                && p["fepsw"] == self.fepsw
                && p["ecr"] == self.ecr
                && p["psw"] == self.psw
                && p["pir"] == self.pir
                && p["tkcw"] == self.tkcw
                && p["chcw"] == self.chcw
                && p["addtre"] == self.addtre
                && self
                    .r
                    .iter()
                    .enumerate()
                    .all(|(i, n)| p[format!("r{i}")] == *n),
            "first actual PC-FX V810 dispatch differs from native save alignment"
        );
        Ok(())
    }
    pub(super) fn matches_fences(&self, stream: &EventStreamReport, start: u64, end: u64) -> bool {
        let (Some(first), [open, close]) =
            (&stream.first_save_dispatch, stream.save_fences.as_slice())
        else {
            return false;
        };
        stream.class_counts.get(FENCE) == Some(&2)
            && open.sequence == 1
            && close.sequence.checked_add(2) == Some(stream.records)
            && open.frame == start
            && close.frame.checked_add(1) == Some(end)
            && first.sequence > open.sequence
            && first.sequence < close.sequence
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == 0
            && close.payload["ordinal"].as_u64() == stream.class_counts.get(CPU).copied()
            && open.clock.tick == self.restored_opening_tick
            && first.clock.tick <= close.clock.tick
            && [open, close].iter().all(|f| {
                f.clock.domain == DOMAIN
                    && f.payload["epoch"] == first.payload["epoch"]
                    && f.payload["save_bytes"] == self.save_bytes
                    && f.payload["save_sha256"] == self.save_sha256
                    && f.payload["media_graph_sha256"] == self.media_graph_sha256
                    && f.payload["disc_game_md5"] == self.disc_game_md5
                    && f.payload["bios_sha256"] == self.bios_sha256
            })
    }
}

pub fn inspect(path: &std::path::Path) -> Result<super::save_start::SaveStartInput> {
    use super::save_start::{InstructionBoundary, SaveStart, SaveStartInput};
    let bytes = crate::path_safety::read_bounded_regular_file_no_follow(path, 64 << 20)?;
    let a = Boundary::from_save(&bytes)?;
    Ok(SaveStartInput {
        path: path.canonicalize()?,
        declaration: SaveStart {
            sha256: a.save_sha256.clone(),
            bytes: a.save_bytes,
            alignment_frames: 0,
            alignment: InstructionBoundary::Pcfx(Box::new(a)),
        },
    })
}

#[cfg(test)]
#[path = "pcfx_save_boundary_tests.rs"]
mod tests;
