//! Resolve the observed first TLCS-900H fetch against the pinned fixed cartridge map.
use super::instruction_trace::{number, verify_checked_window_observing};
use super::publish::verify_published_recording;
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

// This projection depends on this core's loadB, SetFRM and flash status implementation.
const PATCHSETS: &[&str] = &[
    "b553778ead99a91e3dca58b524447a187860432a0cbd6cf0d86762cefc5b2c77",
    "a76b79317dadda58e3f53feade4c0f401133f9a65de084c7ca8d4a92ce269161",
    "ae75f62245b1b266cae0ac058d3c168378ed5a277781c46200b00dc1be6672fd",
    "e11387aff1ab0e48efb88c8ee6b55e974117ecf38abd134ebcbd3332fb0e796b",
    "c6aac771aba1d6761103da249989dcc71ac815bbd12915ea9fe96393844e55b9",
    "2f3f958f561108443efbcd568347ab1ec55509583afbd1f0a33bf23eb3fa78d5",
    "f35ef8425fda86935f96722a76678fc2168391e39bb6d327cbf30f901cd3b750",
    "1cef9131b9ceb6904184fea63545d0e690c45297868b255e480428a6cefd91c7",
    "970038ac95a5a5febe02a2642aa2409fd26c3919c3ffa9bc56695d64f5f49aa4",
    "d271d89b124150c74703d55589dce9e428040e52c1cc8e9bd104f65b5be950fb",
    "47f273d6168e94519bfebd85293fabfb5b00fd008e17f051ecce6f6fdec6e1c6",
    "ff42fe46744b8e0595186c53c78c4aecbfc50a393d28a5eb3adb6a0eb39cfc19",
    "2a9185b338b7fdcb466ab814bfc9a8d8fd3fb4974bb669dbda4b90506155831d",
    "cdb873d0595bc8a142b27d51c6a17f5f084029aa514d77439dcd9a62c770f76e",
    "b84827726d7d6b70cdf94a17c14b5ad87f483e67b4338c3e3b20d1bda7be7ad5",
    "f642403fdd480ced3854b1fe451acb7a41b22c22d311b77c4d2993edf72f10ab",
    "4bba6ef7974559fcc2b2b007b3c28ede815d209171bc68bad31894185dad9399",
    "34b080a7c95baeb5766e4024394c575de3687747a2f3869720d7916daf6fa808",
    "74f976006c23e20e65a73ca90dca0405a0f7bc1b547945855c536ecb8dded8b7",
    "3e208bcee1eaf48ca66ed0283d8fc43d9350540acb94cf0122931ffc3bbc4030",
    "bc777687155f254c7610ffe07020cc04b76486bd4001117fd12e5b0dff16437f",
    "360b0e8e1a3890008341446119d76e48722d61af7b350d1478686adacb2b0d21",
    "ec4ce27f87873d5f8236c303e947b2f4b4a52ac740f9a1f5cb3bdf0a73a77825",
    "3c254209807fe3dcbb58aaa67e13c2a1a0fa5e234a7a83771f643c959825ebb7",
    "89155a5b670d64c9cbcd94b9080b817f8530611b8a90fb56123496912cd2ebc3",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    CartridgeMatching,
    CartridgeChanged,
    FlashStatusOrCartridge,
    WorkRam,
    HleBios,
    UnmappedOrDevice,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Location {
    source: Source,
    cartridge_offset: Option<u32>,
    raw_byte: Option<u8>,
    opcode: u8,
}

fn locate(image: &[u8], pc: u32, opcode: u8) -> Location {
    let offset = match pc {
        0x200000..=0x3fffff => Some(pc - 0x200000),
        0x800000..=0x9fffff => Some(0x200000 + (pc - 0x800000)),
        _ => None,
    };
    let raw = offset.and_then(|o| image.get(o as usize)).copied();
    let source = match (pc, raw) {
        (0x220000 | 0x230000, _) => Source::FlashStatusOrCartridge,
        (_, Some(byte)) if byte == opcode => Source::CartridgeMatching,
        (_, Some(_)) => Source::CartridgeChanged,
        (0x4000..=0x7fff, _) => Source::WorkRam,
        (0xff0000..=0xffffff, _) => Source::HleBios,
        _ => Source::UnmappedOrDevice,
    };
    let backed = matches!(source, Source::CartridgeMatching | Source::CartridgeChanged);
    Location {
        source,
        cartridge_offset: offset.filter(|_| backed),
        raw_byte: raw.filter(|_| backed),
        opcode,
    }
}

#[derive(Serialize)]
struct Hit {
    #[serde(flatten)]
    location: Location,
    count: u64,
    first_ordinal: u64,
    last_ordinal: u64,
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    address: u32,
    instruction_records: u64,
    counts: BTreeMap<Source, u64>,
    locations: Vec<Hit>,
}

pub fn lookup(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    ensure!(address <= 0xffffff, "expected 24-bit TLCS-900H PC");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let runtime = &checked.manifest.runtime;
    let selected = |id: &str| {
        checked
            .manifest
            .request
            .event_classes
            .iter()
            .any(|c| c.id == id)
    };
    ensure!(
        runtime.system == "ngp"
            && runtime.adapter_id == "mednafen"
            && runtime.emulator_upstream_revision
                == "1.32.1@sha256:de7eb94ab66212ae7758376524368a8ab208234b33796625ca630547dbc83832"
            && PATCHSETS.contains(&runtime.emulator_patchset_sha256.as_str())
            && selected("ngp_cpu_instruction")
            && (selected("ngp_instruction_fence") || selected(super::ngp_saved_state::FENCE)),
        "expected a supported, fenced Mednafen NGP TLCS-900H recording"
    );
    // Reject oversized images (the upstream loader tolerates up to 8 MiB of trailing garbage).
    let image = path_safety::read_bounded_regular_file_no_follow(media, 4 << 20)?;
    let media_sha256 = hex::encode(Sha256::digest(&image));
    ensure!(
        image.len() >= 0x30
            && runtime.content.bytes == image.len() as u64
            && runtime.content.sha256.as_ref() == Some(&media_sha256),
        "raw NGP cartridge differs from managed media"
    );
    let mut counts = BTreeMap::new();
    let mut hits = BTreeMap::new();
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let pc: u32 = number(e, "pc")?.try_into()?;
        ensure!(pc <= 0xffffff, "NGP PC exceeds bus width");
        let location = locate(&image, pc, number(e, "opcode")?.try_into()?);
        *counts.entry(location.source).or_insert(0) += 1;
        if u64::from(pc) == address {
            let ordinal = number(e, "ordinal")?;
            let hit = hits.entry(location).or_insert((0, ordinal, ordinal));
            hit.0 += 1;
            hit.2 = ordinal;
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        counts.values().sum::<u64>() == trace.instruction_records,
        "NGP classification count mismatch"
    );
    Ok(Receipt {
        manifest_sha256: trace.manifest_sha256,
        media_sha256,
        address: address as u32,
        instruction_records: trace.instruction_records,
        counts,
        locations: hits
            .into_iter()
            .map(|(location, (count, first_ordinal, last_ordinal))| Hit {
                location,
                count,
                first_ordinal,
                last_ordinal,
            })
            .collect(),
    })
}

#[cfg(test)]
#[path = "ngp_cartridge_fetch_tests.rs"]
mod tests;
