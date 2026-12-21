//! A completed optical field with a directly dispatchable master SH-2 pipeline.
use super::event::EventStreamReport;
use super::mednafen_saved_fields::NativeFields;
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) const CPU: &str = "saturn_master_instruction";
pub(crate) const FENCE: &str = "saturn_master_save_fence";
const DOMAIN: &str = "saturn.master_sh2_cycle";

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
    pub delay_slot: bool,
    pub r: [u32; 16],
    pub sr: u32,
    pub gbr: u32,
    pub vbr: u32,
    pub mach: u32,
    pub macl: u32,
    pub pr: u32,
}

pub fn profile(classes: &[EventClassIdentity]) -> bool {
    classes.len() == 4
        && [CPU, FENCE, "frame_boundary", "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

pub(super) fn master_fence(
    origin: super::recording_manifest::RecordingOrigin,
    saved: bool,
) -> Result<&'static str> {
    use super::recording_manifest::RecordingOrigin;
    match (origin, saved) {
        (RecordingOrigin::NextFrameBoundary, false) => Ok("saturn_master_instruction_fence"),
        (RecordingOrigin::ExternalSaveAlignment, true) => Ok(FENCE),
        _ => anyhow::bail!("Saturn master fence differs from recording origin"),
    }
}

impl Boundary {
    pub fn from_save(bytes: &[u8]) -> Result<Self> {
        let fields = NativeFields::read(bytes, &[b"MAIN", b"SH2-M", b"EMUCAP-MSH2", b"BIOS_HASH"])?;
        ensure!(
            fields.wrapper.get(..8) == Some(b"ECHSSFRM")
                && fields.wrapper.get(8..24) == Some(b"ss\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
            "unmarked Saturn optical frame save"
        );
        let origin = fields.bound_origin(bytes, None, "Saturn optical disc")?;
        ensure!(
            origin.frame > 0
                && fields.scalar(b"MAIN", b"FrameActive", 1)? == 0
                && fields.scalar(b"MAIN", b"DispatchCPU", 4)? == 0
                && fields.scalar(b"MAIN", b"SchedulerTime", 4)? == 0,
            "Saturn scheduler is not parked at a completed optical field"
        );
        ensure!(
            fields.scalar(b"EMUCAP-MSH2", b"MasterDecodeAddressKnown", 1)? == 1,
            "unknown Saturn master pipeline address"
        );
        let pipe = fields.scalar(b"SH2-M", b"Pipe_ID", 4)? as u32;
        let decoded = (pipe >> 24) & 0x7f;
        ensure!(
            decoded < 0x7e
                && (decoded != 0x78 || fields.scalar(b"EMUCAP-MSH2", b"sleep_phase", 1)? == 0),
            "no directly dispatchable saved Saturn master opcode"
        );
        let bios = fields.field(b"BIOS_HASH", b"sr_dig.data()")?;
        ensure!(bios.len() == 32, "invalid saved Saturn BIOS digest");
        let [sr, gbr, vbr] = fields.words(b"SH2-M", b"CtrlRegs")?;
        let [mach, macl, pr] = fields.words(b"SH2-M", b"SysRegs")?;
        let result = Self {
            cpu: "sh2_master".into(),
            save_sha256: hex::encode(Sha256::digest(bytes)),
            save_bytes: bytes.len() as u64,
            disc_game_md5: origin.content_md5,
            media_graph_sha256: origin.content_sha256,
            bios_sha256: hex::encode(bios),
            source_frame: origin.frame,
            source_clock_tick: origin.tick,
            clock_delta: 0,
            pc: fields.scalar(b"SH2-M", b"PC_ID", 4)? as u32,
            opcode: pipe as u16,
            delay_slot: pipe >> 31 != 0,
            r: fields.words(b"SH2-M", b"R")?,
            sr,
            gbr,
            vbr,
            mach,
            macl,
            pr,
        };
        result.validate(0, result.save_bytes, &result.save_sha256)?;
        Ok(result)
    }

    pub(super) fn validate(&self, frames: u64, bytes: u64, digest: &str) -> Result<()> {
        ensure!(
            self.cpu == "sh2_master"
                && frames == 0
                && self.source_frame > 0
                && self.clock_delta == 0
                && self.save_bytes == bytes
                && self.save_sha256 == digest
                && self.pc & 1 == 0
                && super::publish::valid_hex_digest(&self.disc_game_md5, 16)
                && super::publish::valid_hex_digest(&self.media_graph_sha256, 32)
                && super::publish::valid_hex_digest(&self.bios_sha256, 32),
            "invalid immediate Saturn master frame save declaration"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "saturn"
            && r.adapter_id == "mednafen"
            && r.content.sha256.as_deref() == Some(&self.media_graph_sha256)
    }
    pub(super) fn check_bytes(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            Self::from_save(bytes)? == *self,
            "Saturn master dispatch, disc graph, BIOS or frame differs from saved bytes"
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
                && tick == self.clock_delta
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["opcode"] == self.opcode
                && p["delay_slot"] == self.delay_slot
                && p["sr"] == self.sr
                && p["gbr"] == self.gbr
                && p["vbr"] == self.vbr
                && p["mach"] == self.mach
                && p["macl"] == self.macl
                && p["pr"] == self.pr
                && self
                    .r
                    .iter()
                    .enumerate()
                    .all(|(i, n)| p[format!("r{i}")] == *n),
            "first actual Saturn master dispatch differs from native save alignment"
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
            && open.clock.tick == 0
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
            alignment: InstructionBoundary::Saturn(Box::new(a)),
        },
    })
}

#[cfg(test)]
#[path = "saturn_save_boundary_tests.rs"]
mod tests;
