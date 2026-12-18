//! Nominal raw DS header load coordinates compared with actual joint interpreter dispatches.
use super::instruction_trace::{number, verify_checked_window_observing};
use super::publish::verify_published_recording;
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read, path::Path};

#[path = "nds_typed_dispatch.rs"]
mod typed;

const CPU: [&str; 2] = ["arm9", "arm7"];
#[derive(Serialize)]
struct Segment {
    cpu: &'static str,
    file_start: u32,
    load_address: u32,
    bytes: u32,
}
impl Segment {
    fn parse(header: &[u8; 64], cpu: usize, size: u64) -> Result<Self> {
        let start = 0x20 + 16 * cpu;
        let word = |delta| {
            u32::from_le_bytes(header[start + delta..start + delta + 4].try_into().unwrap())
        };
        let seg = Self {
            cpu: CPU[cpu],
            file_start: word(0),
            load_address: word(8),
            bytes: word(12),
        };
        ensure!(
            u64::from(seg.file_start) + u64::from(seg.bytes) <= size
                && u64::from(seg.load_address) + u64::from(seg.bytes) <= 1u64 << 32,
            "DS header load range exceeds the image or address space"
        );
        Ok(seg)
    }
    fn offset(&self, addr: u32) -> Option<u64> {
        let delta = addr.checked_sub(self.load_address)?;
        (delta < self.bytes).then(|| u64::from(self.file_start) + u64::from(delta))
    }
}
#[derive(Clone, Copy, Serialize)]
struct Sample {
    global_ordinal: u64,
    local_ordinal: u64,
    cpu_tick: u64,
    opcode: u32,
}
#[derive(Serialize)]
struct Observations {
    count: u64,
    first: Sample,
    last: Sample,
}
#[derive(Serialize)]
struct Candidate {
    header_cpu: &'static str,
    file_byte_offsets: Vec<Option<u64>>,
    raw_opcode: Option<u32>,
    in_arm9_secure_area_file_range: bool,
}
#[derive(Serialize)]
struct Group {
    cpu: &'static str,
    width: u8,
    header_candidates: Vec<Candidate>,
    observations: BTreeMap<&'static str, Observations>,
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    address: u32,
    instruction_records: u64,
    hits: u64,
    segments: [Segment; 2],
    native_last_writer_observed: bool,
    groups: Vec<Group>,
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_dispatch: Option<typed::Decoded>,
}

struct Image {
    segments: [Segment; 2],
    offsets: [[Option<u64>; 4]; 2],
    raw: [[u8; 4]; 2],
    sha: String,
}
impl Image {
    fn read(path: &Path, address: u32, size: u64, expected: Option<&str>) -> Result<Self> {
        let mut file = path_safety::open_regular_file_no_follow(path)?;
        ensure!(
            file.metadata()?.len() == size,
            "NDS cartridge size differs from launch"
        );
        let mut header = [0; 64];
        file.read_exact(&mut header)?;
        let segments = [
            Segment::parse(&header, 0, size)?,
            Segment::parse(&header, 1, size)?,
        ];
        let offsets = std::array::from_fn(|cpu| {
            std::array::from_fn(|i| {
                address
                    .checked_add(i as u32)
                    .and_then(|a| segments[cpu].offset(a))
            })
        });
        let mut raw = [[0; 4]; 2];
        let mut hash = Sha256::new();
        let mut pos = 0u64;
        let mut stream = header.as_slice().chain(file.take(size));
        let mut buf = [0; 65536];
        loop {
            let n = stream.read(&mut buf)?;
            if n == 0 {
                break;
            }
            ensure!(n as u64 <= size - pos, "NDS cartridge grew while reading");
            hash.update(&buf[..n]);
            for (addresses, data) in offsets.iter().zip(&mut raw) {
                for (&offset, value) in addresses.iter().zip(data) {
                    if let Some(i) = offset
                        .and_then(|v| v.checked_sub(pos))
                        .filter(|&i| i < n as u64)
                    {
                        *value = buf[i as usize];
                    }
                }
            }
            pos += n as u64;
        }
        let sha = hex::encode(hash.finalize());
        ensure!(
            pos == size && expected == Some(sha.as_str()),
            "NDS cartridge SHA-256 differs from launch"
        );
        Ok(Self {
            segments,
            offsets,
            raw,
            sha,
        })
    }
    fn group(&self, executing: usize, address: u32, width: u8) -> Group {
        let mut candidates = Vec::new();
        for (lane, seg) in self.segments.iter().enumerate() {
            let offsets: Vec<_> = self.offsets[lane][..width as usize]
                .iter()
                .enumerate()
                .map(|(i, &o)| {
                    let shared = address
                        .checked_add(i as u32)
                        .is_some_and(|a| (0x0200_0000..0x0240_0000).contains(&a));
                    if executing == lane || shared {
                        o
                    } else {
                        None
                    }
                })
                .collect();
            if offsets.iter().all(Option::is_none) {
                continue;
            }
            let raw_opcode = offsets.iter().all(Option::is_some).then(|| {
                let mut word = [0u8; 4];
                word[..width as usize].copy_from_slice(&self.raw[lane][..width as usize]);
                u32::from_le_bytes(word)
            });
            let in_arm9_secure_area_file_range = lane == 0
                && offsets
                    .iter()
                    .flatten()
                    .any(|p| (0x4000..0x8000).contains(p));
            candidates.push(Candidate {
                header_cpu: seg.cpu,
                file_byte_offsets: offsets,
                raw_opcode,
                in_arm9_secure_area_file_range,
            });
        }
        Group {
            cpu: CPU[executing],
            width,
            header_candidates: candidates,
            observations: BTreeMap::new(),
        }
    }
}

pub fn lookup(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    lookup_with_typed(bundle, digest, media, address, None)
}

pub fn lookup_with_typed(
    bundle: &Path,
    digest: &str,
    media: &Path,
    address: u64,
    typed_ordinal: Option<u64>,
) -> Result<Receipt> {
    let address = u32::try_from(address)?;
    ensure!(
        address.is_multiple_of(2),
        "expected an even NDS instruction address"
    );
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest),
        "manifest digest mismatch"
    );
    ensure!(
        m.runtime.system == "nds"
            && m.runtime.adapter_id == "desmume-nds-rust-gdb"
            && m.request
                .event_classes
                .iter()
                .any(|c| c.id == "nds_scheduler_instruction"),
        "expected a joint ARM9 and ARM7 interval"
    );
    let firmware = |fixed_rtc| -> Result<String> {
        let boot = crate::launch::desmume_nds::boot_manifest(&m.runtime.emulator_build, fixed_rtc);
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&boot)?)))
    };
    ensure!(
        [firmware(false)?, firmware(true)?]
            .iter()
            .any(|digest| Some(digest) == m.runtime.firmware_manifest_sha256.as_ref()),
        "expected the managed direct-cartridge boot profile"
    );
    let image = Image::read(
        media,
        address,
        m.runtime.content.bytes,
        m.runtime.content.sha256.as_deref(),
    )?;
    let mut groups = BTreeMap::new();
    let mut hits = 0u64;
    let mut selection = typed::Selection::default();
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        if let Some(wanted) = typed_ordinal {
            selection.observe(e, wanted, address)?;
        }
        if number(e, "pc")? != u64::from(address) {
            return Ok(());
        }
        let cpu = usize::try_from(number(e, "cpu_id")?)?;
        let width = u8::try_from(number(e, "width")?)?;
        ensure!(
            cpu < 2 && matches!(width, 2 | 4) && address.is_multiple_of(width.into()),
            "invalid NDS CPU, width or PC"
        );
        let group = groups
            .entry((cpu, width))
            .or_insert_with(|| image.group(cpu, address, width));
        let sample = Sample {
            global_ordinal: number(e, "ordinal")?,
            local_ordinal: number(e, "local_ordinal")?,
            cpu_tick: number(e, "cpu_tick")?,
            opcode: number(e, "opcode")?.try_into()?,
        };
        let mut mask = 0;
        for candidate in &group.header_candidates {
            if candidate.raw_opcode == Some(sample.opcode) {
                mask |= if candidate.header_cpu == "arm9" { 1 } else { 2 };
            }
        }
        let class = ["no_full_raw_match", "arm9", "arm7", "arm9_and_arm7"][mask];
        let v = group.observations.entry(class).or_insert(Observations {
            count: 0,
            first: sample,
            last: sample,
        });
        v.last = sample;
        v.count += 1;
        hits += 1;
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified(),
        "expected complete native joint CPU coverage"
    );
    let typed_dispatch = typed_ordinal
        .map(|_| selection.finish(&image))
        .transpose()?;
    Ok(Receipt {
        manifest_sha256: trace.manifest_sha256,
        media_sha256: image.sha,
        address,
        instruction_records: trace.instruction_records,
        hits,
        segments: image.segments,
        native_last_writer_observed: false,
        groups: groups.into_values().collect(),
        typed_dispatch,
    })
}

#[cfg(test)]
#[path = "nds_executable_fetch_tests.rs"]
mod tests;
