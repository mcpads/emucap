//! Nominal PT_LOAD virtual bytes compared to native EE interpreter dispatches.
use super::{
    dispatch_samples::Samples,
    instruction_block::{self, Schema},
    instruction_trace::{number, verify_checked_window_observing},
    mips_decode,
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Serialize)]
struct LoadWord {
    original_opcode: Option<u32>,
    byte_offsets: [Option<u32>; 4],
    byte_sources: [&'static str; 4],
}

fn le32(raw: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(raw[at..at + 4].try_into().unwrap())
}

fn load_word(raw: &[u8], pc: u32) -> Result<LoadWord> {
    ensure!(
        raw.len() >= 52
            && raw.starts_with(b"\x7fELF\x01\x01\x01")
            && raw[16..24] == [2, 0, 8, 0, 1, 0, 0, 0]
            && raw[42..44] == [32, 0],
        "expected a fixed-address little-endian MIPS ELF32 executable"
    );
    let start = le32(raw, 28) as usize;
    let count = u16::from_le_bytes(raw[44..46].try_into()?) as usize;
    ensure!(
        count > 0 && start >= 52 && start as u64 + 32 * count as u64 <= raw.len() as u64,
        "invalid ELF program table"
    );
    let mut sources = ["outside_load_segments"; 4];
    let mut offsets = [None; 4];
    let mut data = [0u8; 4];
    let mut has_load = false;
    for entry in raw[start..start + count * 32].as_chunks::<32>().0 {
        if le32(entry, 0) != 1 {
            continue;
        }
        has_load = true;
        let (offset, base, filesz, memsz) = (
            le32(entry, 4),
            le32(entry, 8),
            le32(entry, 16),
            le32(entry, 20),
        );
        ensure!(
            filesz <= memsz
                && u64::from(offset) + u64::from(filesz) <= raw.len() as u64
                && u64::from(base) + u64::from(memsz) <= 1u64 << 32,
            "invalid MIPS PT_LOAD extent"
        );
        for i in 0..4 {
            let Some(delta) = (pc + i as u32).checked_sub(base).filter(|&d| d < memsz) else {
                continue;
            };
            if sources[i] != "outside_load_segments" {
                sources[i] = "overlapping_load_segments";
                offsets[i] = None;
            } else if delta < filesz {
                let off = offset + delta;
                offsets[i] = Some(off);
                data[i] = raw[off as usize];
                sources[i] = "file";
            } else {
                sources[i] = "zero_fill";
            }
        }
    }
    ensure!(has_load, "MIPS ELF has no loadable program segment");
    Ok(LoadWord {
        original_opcode: sources
            .iter()
            .all(|s| matches!(*s, "file" | "zero_fill"))
            .then(|| u32::from_le_bytes(data)),
        byte_offsets: offsets,
        byte_sources: sources,
    })
}

/// Resolve a standalone MIPS executable's entry instruction to its PT_LOAD file bytes.
pub fn direct_entry(raw: &[u8]) -> Result<(u32, u32)> {
    ensure!(raw.len() >= 52, "truncated EE ELF header");
    let pc = le32(raw, 24);
    ensure!(pc.is_multiple_of(4), "unaligned EE ELF entry");
    let word = load_word(raw, pc)?;
    ensure!(
        word.byte_sources == ["file"; 4],
        "EE ELF entry lacks an unambiguous file-backed instruction"
    );
    Ok((
        pc,
        word.original_opcode
            .context("missing EE ELF entry instruction")?,
    ))
}

#[derive(Serialize)]
pub struct Receipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_dispatch: Option<mips_decode::Dispatch>,
    manifest_sha256: String,
    elf_sha256: String,
    virtual_pc: u32,
    nominal_load: LoadWord,
    instruction_records: u64,
    selected_delay_slots: u64,
    matched: Samples,
    differed: Samples,
    unresolved: Samples,
}

pub fn lookup(dir: &Path, digest: &str, elf: &Path, address: u64) -> Result<Receipt> {
    lookup_dispatch(dir, digest, elf, address, None)
}

pub fn lookup_dispatch(
    dir: &Path,
    digest: &str,
    elf: &Path,
    address: u64,
    typed_ordinal: Option<u64>,
) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    ensure!(pc.is_multiple_of(4), "expected an aligned EE virtual PC");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let m = &checked.manifest;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest)
            && m.runtime.system == "ps2"
            && m.runtime.adapter_id == "pcsx2-rust-pine"
            && m.request
                .event_classes
                .iter()
                .any(|e| e.id == "ps2_ee_instruction_block")
            && m.runtime
                .content
                .path_hint
                .as_deref()
                .and_then(|name| Path::new(name).extension()?.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("elf")),
        "expected a digest-bound PCSX2 standalone ELF recording"
    );
    let raw = path_safety::read_bounded_regular_file_no_follow(elf, 256 * 1024 * 1024)?;
    let elf_sha256 = hex::encode(Sha256::digest(&raw));
    ensure!(
        m.runtime.content.bytes == raw.len() as u64
            && m.runtime.content.sha256.as_deref() == Some(&elf_sha256),
        "EE ELF differs from launch image"
    );
    let mut expected_entry = m
        .request
        .event_classes
        .iter()
        .any(|c| c.id == super::ps2_elf_entry::FENCE)
        .then(|| direct_entry(&raw))
        .transpose()?;
    let mut selection = mips_decode::Selection::new(typed_ordinal, address);
    let mut r = Receipt {
        typed_dispatch: None,
        manifest_sha256: checked.manifest_sha256.clone(),
        elf_sha256,
        virtual_pc: pc,
        nominal_load: load_word(&raw, pc)?,
        instruction_records: 0,
        selected_delay_slots: 0,
        matched: Samples::default(),
        differed: Samples::default(),
        unresolved: Samples::default(),
    };
    let trace =
        verify_checked_window_observing(checked, digest, &registry, None, |e| {
            let epoch = number(e, "epoch")?;
            let encoded = e.payload["block_hex"]
                .as_str()
                .context("missing EE instruction block")?;
            ensure!(
                encoded.len() <= 2 * instruction_block::MAX_BYTES,
                "oversized EE instruction block"
            );
            instruction_block::decode(
                Schema::EmotionEngine,
                &hex::decode(encoded)?,
                |ordinal, tick, observed, state| {
                    if let Some((entry_pc, entry_opcode)) = expected_entry.take() {
                        ensure!(entry_pc == observed && le32(state, 8) == entry_opcode,
                        "first EE dispatch differs from the supplied ELF header and PT_LOAD bytes");
                    }
                    selection.observe_row(
                        ordinal,
                        observed,
                        || {
                            Ok(mips_decode::Point::ee(
                                ordinal, epoch, tick, observed, state,
                            ))
                        },
                        || {
                            let opcode = le32(state, 8);
                            let relation = match r.nominal_load.original_opcode {
                                Some(word) if word == opcode => "matches_load_image",
                                Some(_) => "differs_from_load_image",
                                None => "unresolved_load_image",
                            };
                            mips_decode::ee(observed, opcode, relation)
                        },
                    )?;
                    r.instruction_records += 1;
                    if pc == observed {
                        let opcode = le32(state, 8);
                        r.selected_delay_slots += u64::from(le32(state, 16));
                        let samples = match r.nominal_load.original_opcode {
                            Some(v) if v == opcode => &mut r.matched,
                            Some(_) => &mut r.differed,
                            None => &mut r.unresolved,
                        };
                        samples.record(ordinal, tick, opcode);
                    }
                    Ok(())
                },
            )?;
            Ok(())
        })?
        .receipt;
    ensure!(
        trace.producer_coverage.verified() && trace.instruction_records == r.instruction_records,
        "missing native EE coverage"
    );
    r.typed_dispatch = selection.finish()?;
    Ok(r)
}

#[cfg(test)]
#[path = "ps2_elf_fetch_tests.rs"]
mod tests;
