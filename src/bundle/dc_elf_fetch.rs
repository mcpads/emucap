//! Compare SH-4 interpreter fetches with Reios's initial standalone ELF load image.
use super::{
    dispatch_samples::Samples,
    instruction_block::{self, Schema},
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

const ROW: &str = "dreamcast_sh4_instruction";
const BLOCK: &str = "dreamcast_sh4_instruction_block";
const RAM: u32 = 16 << 20;

fn half(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn loader_ram(addr: u32, size: u32) -> Option<u32> {
    let offset = addr & (RAM - 1);
    (addr >> 29 != 7 && (addr >> 26) & 7 == 3 && size <= RAM - offset).then_some(offset)
}
fn direct_fetch(pc: u32) -> Option<u32> {
    if matches!(pc >> 29, 4 | 5) {
        loader_ram(pc, 2)
    } else {
        None
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Byte {
    Unresolved,
    Outside,
    File { segment: u16, offset: u64 },
    ZeroFill { segment: u16 },
}
#[derive(Serialize)]
pub(super) struct Coordinate {
    ram_offset: Option<u32>,
    bytes: [Byte; 2],
    pub(super) load_opcode: Option<u16>,
    candidate_segments: [u32; 2],
    elf_entry: u32,
    reios_boot_pc: u32,
}
impl Coordinate {
    pub(super) fn parse(elf: &[u8], pc: u32) -> Result<Self> {
        ensure!(
            elf.len() >= 52
                && elf.starts_with(b"\x7fELF\x01\x01\x01")
                && half(elf, 16) == 2
                && half(elf, 18) == 42
                && word(elf, 20) == 1
                && half(elf, 40) == 52
                && half(elf, 42) == 32,
            "expected little-endian SH ELF32 ET_EXEC"
        );
        let table = word(elf, 28) as usize;
        let count = half(elf, 44);
        let end = table
            .checked_add(usize::from(count) * 32)
            .context("ELF program table overflow")?;
        let table = elf
            .get(table..end)
            .context("truncated ELF program headers")?;
        let ram_offset = direct_fetch(pc);
        let mut bytes = [if ram_offset.is_some() {
            Byte::Outside
        } else {
            Byte::Unresolved
        }; 2];
        let mut candidates = [0; 2];
        let mut loads = 0;
        for (index, ph) in table.as_chunks::<32>().0.iter().enumerate() {
            if word(ph, 0) != 1 {
                continue;
            }
            let (file, vaddr, filesz, memsz) =
                (word(ph, 4), word(ph, 8), word(ph, 16), word(ph, 20));
            ensure!(
                filesz <= memsz && u64::from(file) + u64::from(filesz) <= elf.len() as u64,
                "invalid SH ELF file range"
            );
            if memsz == 0 {
                continue;
            }
            let start = loader_ram(vaddr, memsz)
                .context("SH ELF segment cannot be loaded entirely into Dreamcast RAM")?;
            loads += 1;
            if let Some(base) = ram_offset {
                for (i, b) in bytes.iter_mut().enumerate() {
                    let Some(delta) = (base + i as u32).checked_sub(start).filter(|&v| v < memsz)
                    else {
                        continue;
                    };
                    candidates[i] += 1;
                    *b = if delta < filesz {
                        Byte::File {
                            segment: index as u16,
                            offset: u64::from(file) + u64::from(delta),
                        }
                    } else {
                        Byte::ZeroFill {
                            segment: index as u16,
                        }
                    };
                }
            }
        }
        ensure!(loads > 0, "SH ELF contains no loadable RAM segments");
        let value = |b: Byte| match b {
            Byte::File { offset, .. } => Some(elf[offset as usize]),
            Byte::ZeroFill { .. } => Some(0),
            _ => None,
        };
        let load_opcode = value(bytes[0])
            .zip(value(bytes[1]))
            .map(|(lo, hi)| u16::from_le_bytes([lo, hi]));
        Ok(Self {
            ram_offset,
            bytes,
            load_opcode,
            candidate_segments: candidates,
            elf_entry: word(elf, 24),
            reios_boot_pc: 0x8c010000,
        })
    }
}
pub(crate) fn launch_fence(
    manifest: &super::recording_manifest::RecordingManifest,
) -> Result<&'static str> {
    use super::{dc_maple, flycast_save_boundary};
    let r = &manifest.request;
    let id = &manifest.runtime;
    let cpu_classes = [
        "frame_boundary",
        "frame_completed",
        flycast_save_boundary::CPU,
        dc_maple::ELF_FENCE,
    ];
    let cpu_only = r.event_classes.len() == cpu_classes.len()
        && cpu_classes
            .iter()
            .all(|wanted| r.event_classes.iter().any(|class| class.id == *wanted));
    ensure!(
        manifest.scope.f_start == 0
            && id.content.sha256.is_some()
            && id.firmware_manifest_sha256.is_some()
            && !id.emulator_build.is_empty()
            && !id.emulator_patchset_sha256.is_empty()
            && id
                .content
                .path_hint
                .as_deref()
                .and_then(|name| Path::new(name).extension())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("elf"))
            && id.execution_profile.as_ref()
                == Some(&crate::launch::flycast::instruction_recording_profile()),
        "SH-4 launch requires identified standalone ELF, firmware and managed interpreter"
    );
    ensure!(
        r.save_start.is_none()
            && r.initial_state.is_none()
            && r.input_movie.is_none()
            && r.warmup_frames == 0
            && r.event_filters.is_empty()
            && r.event_arming.is_empty()
            && r.start_on.is_none()
            && r.stop_on.is_none()
            && r.poll_replay.is_none()
            && (cpu_only || dc_maple::valid_scope(r, manifest.scope.origin)),
        "invalid standalone SH-4 ELF launch request"
    );
    Ok(dc_maple::ELF_FENCE)
}

/// The supported cold entry has an unambiguous two-byte backing in the staged ELF.
pub(crate) fn launch_opcode(path: &Path) -> Result<u16> {
    let elf = path_safety::read_bounded_regular_file_no_follow(path, 16 << 20)?;
    entry_opcode(&elf)
}

fn entry_opcode(elf: &[u8]) -> Result<u16> {
    let source = Coordinate::parse(elf, 0x8c010000)?;
    ensure!(
        source.elf_entry == source.reios_boot_pc
            && source.candidate_segments == [1, 1]
            && source
                .bytes
                .iter()
                .all(|byte| matches!(byte, Byte::File { .. })),
        "expected a unique file-backed SH-4 title entry at the Reios boot PC"
    );
    source.load_opcode.context("missing ELF entry opcode")
}

#[derive(Serialize)]
struct Hits {
    slot_kind: u8,
    load_matches: Option<bool>,
    samples: Samples,
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    pc: u32,
    instruction_records: u64,
    hits: u64,
    initial_load: Coordinate,
    native_last_writer_observed: bool,
    observations: Vec<Hits>,
}
#[derive(Clone, Copy, Serialize)]
pub(super) struct Dispatch {
    pub ordinal: u64,
    pub tick: u64,
    pub pc: u32,
    pub opcode: u16,
    pub slot: u8,
    pub fetch_sr: u32,
    pub sr: u32,
    pub ssr: u32,
    pub fpscr: u32,
}
pub(super) fn load_media(
    checked: &super::publish::VerifiedPublishedRecording,
    media: &Path,
) -> Result<(Vec<u8>, String)> {
    let m = &checked.manifest;
    let input_is_elf = m
        .runtime
        .content
        .path_hint
        .as_deref()
        .and_then(|s| Path::new(s).extension())
        .is_some_and(|e| e.eq_ignore_ascii_case("elf"));
    ensure!(
        matches!(m.runtime.system.as_str(), "dc" | "dreamcast")
            && m.runtime.adapter_id == "flycast-native"
            && input_is_elf
            && m.request
                .event_classes
                .iter()
                .any(|c| matches!(c.id.as_str(), ROW | BLOCK)),
        "expected a managed standalone Flycast ELF dispatch interval"
    );
    let elf = path_safety::read_bounded_regular_file_no_follow(media, 16 << 20)?;
    let sha = hex::encode(Sha256::digest(&elf));
    ensure!(
        elf.len() as u64 == m.runtime.content.bytes
            && m.runtime.content.sha256.as_deref() == Some(sha.as_str()),
        "SH ELF differs from managed content"
    );
    Ok((elf, sha))
}
pub(super) fn visit(
    checked: super::publish::VerifiedPublishedRecording,
    digest: &str,
    registry: &EventContractRegistry,
    mut visitor: impl FnMut(Dispatch) -> Result<()>,
) -> Result<u64> {
    let mut records = 0;
    let mut observe = |row: Dispatch| {
        ensure!(
            row.slot <= 2 && row.pc.is_multiple_of(2),
            "invalid native SH-4 PC or slot"
        );
        records += 1;
        visitor(row)
    };
    let trace = verify_checked_window_observing(checked, digest, registry, None, |e| {
        if e.class == ROW {
            observe(Dispatch {
                ordinal: number(e, "ordinal")?,
                tick: e.clock.tick,
                pc: number(e, "pc")?.try_into()?,
                opcode: number(e, "opcode")?.try_into()?,
                slot: number(e, "slot_kind")?.try_into()?,
                fetch_sr: number(e, "fetch_sr")?.try_into()?,
                sr: number(e, "sr")?.try_into()?,
                ssr: number(e, "ssr")?.try_into()?,
                fpscr: number(e, "fpscr")?.try_into()?,
            })
        } else {
            let encoded = e.payload["block_hex"]
                .as_str()
                .context("missing SH-4 instruction block")?;
            ensure!(
                encoded.len() <= 2 * instruction_block::MAX_BYTES,
                "oversized SH-4 block"
            );
            let bytes = hex::decode(encoded)?;
            instruction_block::decode(Schema::Sh4, &bytes, |ordinal, tick, pc, cells| {
                observe(Dispatch {
                    ordinal,
                    tick,
                    pc,
                    opcode: word(cells, 4).try_into()?,
                    slot: word(cells, 8).try_into()?,
                    fetch_sr: word(cells, 12),
                    sr: word(cells, 16),
                    ssr: word(cells, 36),
                    fpscr: word(cells, 20),
                })
            })?;
            Ok(())
        }
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified() && trace.instruction_records == records,
        "expected complete SH-4 native coverage"
    );
    Ok(records)
}
pub fn lookup(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    ensure!(pc.is_multiple_of(2), "expected an even SH-4 address");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest),
        "manifest digest mismatch"
    );
    let manifest_sha256 = checked.manifest_sha256.clone();
    let (elf, sha) = load_media(&checked, media)?;
    let initial = Coordinate::parse(&elf, pc)?;
    let mut by_slot = BTreeMap::new();
    let mut hits = 0u64;
    let records = visit(checked, digest, &registry, |row| {
        let Dispatch {
            ordinal,
            tick,
            pc: address,
            opcode,
            slot,
            ..
        } = row;
        let opcode = u32::from(opcode);
        if address != pc {
            return Ok(());
        }
        hits += 1;
        let matched = initial.load_opcode.map(|v| u32::from(v) == opcode);
        by_slot
            .entry((slot, matched))
            .or_insert_with(|| Hits {
                slot_kind: slot,
                load_matches: matched,
                samples: Samples::default(),
            })
            .samples
            .record(ordinal, tick, opcode);
        Ok(())
    })?;
    Ok(Receipt {
        manifest_sha256,
        media_sha256: sha,
        pc,
        instruction_records: records,
        hits,
        initial_load: initial,
        native_last_writer_observed: false,
        observations: by_slot.into_values().collect(),
    })
}

#[cfg(test)]
#[path = "dc_elf_fetch_tests.rs"]
mod tests;
