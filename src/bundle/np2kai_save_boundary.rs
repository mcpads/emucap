//! Fixed-calendar NP2kai state and the first decoder row after a completed retro_run.
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES as LIMIT;
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const CPU: &str = "pc98_np2kai_ia32_instruction";
pub const NATIVE_PROFILE_FENCE: &str = "pc98_np2kai_ia32_save_fence";
pub const CLOCK: &str = "np2kai.ia32_work";
const PENDING: &[u8; 8] = b"NPIA3P01";
const CALIBRATED: &[u8; 8] = b"NPIA3S01";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub system: String,
    pub cpu: String,
    pub content_sha256: String,
    pub firmware_manifest_sha256: String,
    pub binary_sha256: String,
    pub patchset_sha256: String,
    pub source_launch_id: String,
    pub state_sha256: String,
    pub state_bytes: u64,
    pub saved_frame: u64,
    pub opening_tick: u64,
    pub parked_eip: u32,
    pub parked_cs_base: u32,
    pub first_row_le: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NativeFence {
    pub frame: u64,
    pub tick: u64,
    pub eip: u32,
    pub cs_base: u32,
}

// STATPATH stores MAX_PATH bytes and 16 bytes of drive metadata.
fn check_media(section: &[u8], path_record: usize) -> Result<()> {
    let drives = section.get(..12).context("missing SXSI device table")?;
    ensure!(
        drives[0] == 1 && drives[1..4].iter().all(|d| *d <= 2) && drives[4..] == [0; 8],
        "unsupported NP2kai marked drive topology"
    );
    let count = drives[..4].iter().filter(|d| **d != 0).count();
    ensure!(
        section.len() == 12 + count * path_record,
        "incorrect SXSI path count"
    );
    let records = &section[12..];
    let sentinel = b"@EMUCAP-HDI0@";
    ensure!(
        records.starts_with(sentinel) && records[sentinel.len()..].iter().all(|b| *b == 0),
        "expected only the managed HDI0 mount in marked state"
    );
    Ok(())
}

pub fn read_native(raw: &[u8]) -> Result<NativeFence> {
    let header = raw.get(..48).context("truncated NP2kai header")?;
    ensure!(
        raw.len() as u64 <= LIMIT
            && header[..16] == *b"Neko Project II\0"
            && header[16..44].starts_with(b"create by NP2.EXE")
            && header[33..44] == [0; 11]
            && header[44..48] == 10850u32.to_le_bytes(),
        "expected NP2kai state version 10850"
    );
    let mut remaining = &raw[48..];
    let mut seen = std::collections::HashSet::new();
    let mut fence = None;
    let mut path_record = None;
    let mut parked_cpu = None;
    loop {
        let h = remaining
            .get(..16)
            .context("truncated NP2kai section header")?;
        let name: &[u8; 10] = h[..10].try_into()?;
        ensure!(
            seen.len() < 512 && seen.insert(*name),
            "duplicate or excessive NP2kai sections"
        );
        let version = u16::from_le_bytes(h[10..12].try_into()?);
        let len = u32::from_le_bytes(h[12..].try_into()?) as usize;
        let padded = len.checked_add(15).context("overflow in NP2kai section")? & !15;
        let (body, next) = remaining[16..]
            .split_at_checked(padded)
            .context("truncated NP2kai section")?;
        ensure!(
            body[len..].iter().all(|b| *b == 0),
            "invalid NP2kai section padding"
        );
        let data = &body[..len];
        if seen.len() == 1 {
            ensure!(
                name == b"PCCORE\0\0\0\0" && version == 0 && !data.is_empty(),
                "missing initial PCCORE"
            );
        }
        match name {
            b"CPU286\0\0\0\0" => {
                // The pinned IA-32 I386STAT stores cpu_regs.eip at 48 and the CS
                // descriptor's segment base at 192. CPU_STATSAVE is the section body.
                ensure!(
                    version == 0 && len == 800,
                    "unsupported NP2kai IA-32 CPU state layout"
                );
                parked_cpu = Some((
                    u32::from_le_bytes(data[48..52].try_into()?),
                    u32::from_le_bytes(data[192..196].try_into()?),
                ));
            }
            b"MEMORY\0\0\0\0" => ensure!(
                version == 0 && len == 0x130000,
                "incomplete native IA-32 memory"
            ),
            b"FDD\0\0\0\0\0\0\0" => {
                ensure!(
                    version == 0 && matches!(len, 1104 | 16448) && data.iter().all(|b| *b == 0),
                    "expected empty NP2kai floppy drives"
                );
                path_record = Some(len / 4);
            }
            b"SXSI\0\0\0\0\0\0" => {
                ensure!(version == 0, "unrecognized SXSI version");
                check_media(
                    data,
                    path_record.context("missing FDD drive layout before SXSI")?,
                )?;
            }
            b"EMUCAPIA32" => {
                ensure!(
                    version == 1 && len == 32 && data.starts_with(b"NPIA32F1"),
                    "invalid native IA-32 fence"
                );
                let parsed = NativeFence {
                    frame: u64::from_le_bytes(data[8..16].try_into()?),
                    tick: u64::from_le_bytes(data[16..24].try_into()?),
                    eip: u32::from_le_bytes(data[24..28].try_into()?),
                    cs_base: u32::from_le_bytes(data[28..32].try_into()?),
                };
                ensure!(
                    parsed.frame < u64::MAX && parsed.tick < u64::MAX,
                    "exhausted IA-32 frame or clock"
                );
                ensure!(
                    parked_cpu == Some((parsed.eip, parsed.cs_base)),
                    "native IA-32 fence differs from serialized CPU registers"
                );
                fence = Some(parsed);
            }
            b"TERMINATE\0" => {
                ensure!(
                    version == 0
                        && len == 0
                        && next.is_empty()
                        && seen.contains(b"MEMORY\0\0\0\0")
                        && seen.contains(b"CALENDAR\0\0")
                        && seen.contains(b"uPD4990HRT")
                        && seen.contains(b"FDD\0\0\0\0\0\0\0")
                        && seen.contains(b"SXSI\0\0\0\0\0\0"),
                    "incomplete NP2kai state"
                );
                return fence.context("missing native IA-32 fence");
            }
            _ => {}
        }
        remaining = next;
    }
}

fn lower_hex(s: &str, bytes: usize) -> bool {
    s.len() == bytes * 2
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Boundary {
    fn first(&self, epoch: u64) -> Result<(u64, Value)> {
        let hex = self
            .first_row_le
            .as_deref()
            .context("missing calibrated IA-32 row")?;
        ensure!(lower_hex(hex, 192), "invalid calibrated IA-32 row width");
        let mut row = [0u8; 200];
        hex::decode_to_slice(hex, &mut row[8..])?;
        let (tick, p) = crate::live::ia32_dispatch::decode(&row, epoch, 0, 3, true)?;
        let count = p["byte_count"].as_u64().context("missing fetched length")? as usize;
        ensure!(
            row[176 + count..].iter().all(|b| *b == 0) && tick >= self.opening_tick,
            "invalid first IA-32 fetched bytes or time"
        );
        Ok((tick, p))
    }
    fn validate_phase(&self, calibrated: bool) -> Result<()> {
        let id = self.source_launch_id.strip_prefix("launch-").unwrap_or("");
        ensure!(
            self.cpu == "ia32"
                && self.system == "pc98"
                && self.first_row_le.is_some() == calibrated
                && !id.is_empty()
                && id.len() <= 120
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && (48..LIMIT).contains(&self.state_bytes)
                && self.saved_frame < u64::MAX
                && self.opening_tick < u64::MAX,
            "invalid NP2kai boundary or calibration phase"
        );
        ensure!(
            [
                &self.content_sha256,
                &self.firmware_manifest_sha256,
                &self.binary_sha256,
                &self.patchset_sha256,
                &self.state_sha256
            ]
            .into_iter()
            .all(|s| lower_hex(s, 32)),
            "invalid NP2kai runtime identity digest"
        );
        if calibrated {
            self.first(1)?;
        }
        Ok(())
    }
    pub(crate) fn validate(&self, frames: u64) -> Result<()> {
        ensure!(frames == 0, "PC-98 requires immediate restore alignment");
        self.validate_phase(true)
    }
    fn check_raw(&self, raw: &[u8]) -> Result<()> {
        ensure!(
            raw.len() as u64 == self.state_bytes
                && self.state_sha256 == hex::encode(Sha256::digest(raw)),
            "NP2kai state hash or length differs"
        );
        let n = read_native(raw)?;
        ensure!(
            (n.frame, n.tick, n.eip, n.cs_base)
                == (
                    self.saved_frame,
                    self.opening_tick,
                    self.parked_eip,
                    self.parked_cs_base
                ),
            "declared IA-32 position differs from native fence"
        );
        Ok(())
    }
    pub(crate) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "pc98"
            && r.adapter_id == "np2kai-libretro"
            && r.content.sha256.as_ref() == Some(&self.content_sha256)
            && r.firmware_manifest_sha256.as_ref() == Some(&self.firmware_manifest_sha256)
            && r.emulator_build == self.binary_sha256
            && r.emulator_patchset_sha256 == self.patchset_sha256
    }
    pub(crate) fn matches_fences(
        &self,
        stream: &super::event::EventStreamReport,
        start: u64,
        end: u64,
        sha: &str,
    ) -> bool {
        let ([open, close], Some(first)) =
            (stream.save_fences.as_slice(), &stream.first_save_dispatch)
        else {
            return false;
        };
        let count = stream.class_counts.get(CPU).copied().unwrap_or_default();
        let epoch = first.payload["epoch"].as_u64();
        start == self.saved_frame
            && open.frame == start
            && open.sequence == 1
            && first.frame == start
            && open.sequence < first.sequence
            && first.sequence < close.sequence
            && open.clock.tick == self.opening_tick
            && open.clock.tick <= first.clock.tick
            && first.clock.tick <= close.clock.tick
            && close.sequence.checked_add(2) == Some(stream.records)
            && close.frame.checked_add(1) == Some(end)
            && stream.class_counts.get(NATIVE_PROFILE_FENCE) == Some(&2)
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == 0
            && count > 0
            && close.payload["ordinal"].as_u64() == Some(count)
            && epoch.is_some_and(|e| e > 0)
            && [open, close].iter().all(|event| {
                event.class == NATIVE_PROFILE_FENCE
                    && event.clock.domain == CLOCK
                    && event.payload["epoch"].as_u64() == epoch
                    && event.payload["save_sha256"] == sha
            })
    }
    pub(crate) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        let epoch = p["epoch"].as_u64().context("missing IA-32 epoch")?;
        let (expected_tick, expected) = self.first(epoch)?;
        ensure!(
            epoch > 0 && class == CPU && domain == CLOCK && tick == expected_tick && &expected == p,
            "first restored IA-32 dispatch differs from calibration"
        );
        Ok(())
    }
}

pub fn profile(classes: &[EventClassIdentity]) -> bool {
    classes.len() == 4
        && [
            CPU,
            NATIVE_PROFILE_FENCE,
            "frame_boundary",
            "frame_completed",
        ]
        .iter()
        .all(|id| classes.iter().any(|c| c.id == *id))
}

pub(super) fn trace_profile(
    manifest: &super::recording_manifest::RecordingManifest,
) -> Result<super::instruction_trace::InstructionProfile> {
    use super::recording_manifest::RecordingOrigin;
    use super::save_start::InstructionBoundary;
    let fence = match manifest.scope.origin {
        RecordingOrigin::NextFrameBoundary => "pc98_np2kai_ia32_instruction_fence",
        RecordingOrigin::ExternalSaveAlignment => {
            let marker = manifest.request.save_start.as_ref().map(|s| &s.alignment);
            ensure!(
                super::np2kai_opna::saved_profile(
                    &manifest.request.event_classes,
                    manifest.request.poll_replay.as_ref()
                ) && matches!(marker, Some(InstructionBoundary::Np2kaiIa32(b)) if b.matches_runtime(&manifest.runtime)),
                "PC-98 external trace requires its qualified NP2kai frame save"
            );
            NATIVE_PROFILE_FENCE
        }
        _ => anyhow::bail!("unsupported NP2kai trace origin"),
    };
    Ok(super::instruction_trace::InstructionProfile {
        cpu: "i386",
        class: CPU,
        fence: Some(fence),
    })
}

pub fn pack(marker: &Boundary, raw: &[u8]) -> Result<Vec<u8>> {
    let calibrated = marker.first_row_le.is_some();
    marker.validate_phase(calibrated)?;
    marker.check_raw(raw)?;
    let json = serde_json::to_vec(marker)?;
    ensure!(
        json.len() <= 8192 && (12 + json.len() + raw.len()) as u64 <= LIMIT,
        "oversized NP2kai envelope"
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
        "unexpected NP2kai calibration phase"
    );
    let n = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(n <= 8192, "oversized NP2kai marker");
    let (header, raw) = bytes[12..]
        .split_at_checked(n)
        .context("truncated NP2kai marker")?;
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

#[cfg(test)]
#[path = "np2kai_save_boundary_tests.rs"]
mod tests;
