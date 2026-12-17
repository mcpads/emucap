//! Compare native Gekko/Broadway translated fetches with direct boot DOL load ranges.
use super::{
    dispatch_samples::Samples,
    instruction_block::{self, Schema},
    instruction_trace::verify_checked_window_observing,
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

#[path = "dolphin_dol_decode.rs"]
mod decode;

const HEADER: usize = 0x100;
const SECTION_COUNT: usize = 18;
const MB: u32 = 1 << 20;

struct Section {
    index: usize,
    physical: u32,
    file: usize,
    declared: u32,
    loaded: u32,
}

fn be32(raw: &[u8], pos: usize) -> u32 {
    u32::from_be_bytes(raw[pos..pos + 4].try_into().unwrap())
}

fn sections(raw: &[u8], wii: bool) -> Result<Vec<Section>> {
    ensure!(raw.len() >= HEADER, "missing DOL header");
    let mut result = Vec::new();
    for i in 0..SECTION_COUNT {
        let declared = be32(raw, 0x90 + 4 * i);
        if declared == 0 {
            continue;
        }
        let address = be32(raw, 0x48 + 4 * i);
        let file = be32(raw, 4 * i) as usize;
        let physical = address & 0x3fff_ffff; // MemoryManager::GetSpanForAddress
        let loaded = declared
            .checked_add(31)
            .context("DOL section length overflow")?
            & !31;
        let end = physical
            .checked_add(loaded)
            .context("DOL physical range overflow")?;
        ensure!(
            file >= HEADER && file as u64 + u64::from(loaded) <= raw.len() as u64,
            "DOL section exceeds image"
        );
        ensure!(
            end <= 24 * MB || (wii && physical >= 0x10000000 && end <= 0x10000000 + 64 * MB),
            "DOL section outside standard MEM1/MEM2"
        );
        ensure!(
            i != 7 || address != 0x81330000 || be32(raw, file) != 0xefa282d9,
            "encrypted Ancast DOL requires transformed image tracking"
        );
        ensure!(
            result
                .iter()
                .all(|s: &Section| end <= s.physical || physical >= s.physical + s.loaded),
            "overlapping DOL load sections"
        );
        result.push(Section {
            index: i,
            physical,
            file,
            declared,
            loaded,
        });
    }
    ensure!(
        result.iter().any(|s| s.index < 7),
        "DOL lacks text sections"
    );
    Ok(result)
}

#[derive(Serialize)]
struct Hit {
    physical_address: u32,
    translation: &'static str,
    section_index: Option<usize>,
    file_offset: Option<usize>,
    includes_alignment_padding: bool,
    original_opcode: Option<u32>,
    matched: Samples,
    differed: Samples,
    outside: Samples,
}

impl Hit {
    fn new(raw: &[u8], sections: &[Section], physical: u32, translation: u32) -> Self {
        let section = sections.iter().find(|s| {
            physical >= s.physical && u64::from(physical) + 4 <= u64::from(s.physical + s.loaded)
        });
        let offset = section.map(|s| s.file + (physical - s.physical) as usize);
        Self {
            physical_address: physical,
            translation: ["real", "bat", "page_table"][translation as usize],
            section_index: section.map(|s| s.index),
            file_offset: offset,
            includes_alignment_padding: section
                .is_some_and(|s| physical - s.physical + 4 > s.declared),
            original_opcode: offset.map(|n| be32(raw, n)),
            matched: Samples::default(),
            differed: Samples::default(),
            outside: Samples::default(),
        }
    }
}

#[derive(Serialize)]
pub struct Receipt {
    system: String,
    manifest_sha256: String,
    dol_sha256: String,
    pc: u32,
    instruction_records: u64,
    selected_dispatches: u64,
    locations: Vec<Hit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_dispatch: Option<decode::Dispatch>,
}

pub fn lookup(dir: &Path, digest: &str, dol: &Path, address: u64) -> Result<Receipt> {
    lookup_selected(dir, digest, dol, address, None)
}

pub fn lookup_selected(
    dir: &Path,
    digest: &str,
    dol: &Path,
    address: u64,
    typed_ordinal: Option<u64>,
) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    ensure!(pc.is_multiple_of(4), "expected aligned PPC fetch PC");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let runtime = &checked.manifest.runtime;
    let system = runtime.system.clone();
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest)
            && runtime.adapter_id == "dolphin-native"
            && matches!(system.as_str(), "gamecube" | "wii")
            && checked
                .manifest
                .request
                .event_classes
                .iter()
                .any(|e| e.id == "dolphin_ppc_instruction_block")
            && runtime
                .content
                .path_hint
                .as_deref()
                .and_then(|name| Path::new(name).extension()?.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dol")),
        "expected a digest-bound Dolphin standalone DOL recording"
    );
    let raw = path_safety::read_bounded_regular_file_no_follow(dol, 128 * 1024 * 1024)?;
    let dol_sha256 = hex::encode(Sha256::digest(&raw));
    ensure!(
        runtime.content.bytes == raw.len() as u64
            && runtime.content.sha256.as_deref() == Some(&dol_sha256),
        "DOL differs from launch image"
    );
    let sections = sections(&raw, system == "wii")?;
    let mut locations = BTreeMap::new();
    let mut typed: Option<decode::Dispatch> = None;
    let mut rows = 0;
    let mut hits = 0;
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let encoded = e.payload["block_hex"]
            .as_str()
            .context("missing PPC instruction block")?;
        ensure!(
            encoded.len() <= 2 * instruction_block::MAX_BYTES,
            "oversized PPC instruction block"
        );
        instruction_block::decode(
            Schema::Dolphin,
            &hex::decode(encoded)?,
            |ordinal, tick, observed, state| {
                rows += 1;
                if let Some(row) = typed.as_mut() {
                    row.observe_successor(ordinal, tick, observed);
                }
                if observed == pc {
                    let cell =
                        |i: usize| u32::from_le_bytes(state[4 * i..4 * i + 4].try_into().unwrap());
                    let (physical, opcode, translation) = (cell(2), cell(1), cell(3));
                    let hit = locations
                        .entry((physical, translation))
                        .or_insert_with(|| Hit::new(&raw, &sections, physical, translation));
                    if typed_ordinal == Some(ordinal) {
                        typed = Some(decode::interpret(&system, ordinal, tick, pc, state, hit)?);
                    }
                    let samples = match hit.original_opcode {
                        Some(v) if v == opcode => &mut hit.matched,
                        Some(_) => &mut hit.differed,
                        None => &mut hit.outside,
                    };
                    samples.record(ordinal, tick, opcode);
                    hits += 1;
                }
                Ok(())
            },
        )?;
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified() && trace.instruction_records == rows,
        "missing PPC native coverage"
    );
    ensure!(
        typed_ordinal.is_none() || typed.is_some(),
        "no PPC dispatch at requested ordinal and virtual PC"
    );
    Ok(Receipt {
        typed_dispatch: typed,
        system,
        manifest_sha256: trace.manifest_sha256,
        dol_sha256,
        pc,
        instruction_records: rows,
        selected_dispatches: hits,
        locations: locations.into_values().collect(),
    })
}

#[cfg(test)]
#[path = "dolphin_dol_tests.rs"]
mod tests;
