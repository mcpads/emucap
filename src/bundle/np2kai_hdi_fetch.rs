//! Compare decoder-consumed IA-32 bytes with the source HDI's first 1 KiB.
use super::{
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::{
    event_contracts::EventContractRegistry, launch::np2kai::parse_hdi_geometry, path_safety,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{BufReader, Read},
    path::Path,
};

const START: u32 = 0x1fc00;
const SIZE: usize = 0x400;

fn disk(path: &Path, len: u64, sha: &str) -> Result<(u32, [u8; SIZE])> {
    ensure!(
        path.extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("hdi")),
        "expected HDI disk image"
    );
    let mut f = BufReader::new(path_safety::open_regular_file_no_follow(path)?);
    ensure!(
        f.get_ref().metadata()?.len() == len,
        "HDI length differs from launch"
    );
    let mut header = [0; 32];
    f.read_exact(&mut header)?;
    let geom = parse_hdi_geometry(&header, len).context("invalid HDI header or geometry")?;
    ensure!(
        geom.disk_size >= SIZE as u32 && [256, 512, 1024].contains(&geom.sector_size),
        "unsupported HDI sector layout"
    );
    let mut hash = Sha256::new();
    hash.update(header);
    super::media_hash::update_exact(&mut f, &mut hash, u64::from(geom.header_size) - 32)?;
    let mut boot = [0; SIZE];
    f.read_exact(&mut boot)?;
    hash.update(boot);
    super::media_hash::update_exact(&mut f, &mut hash, u64::from(geom.disk_size) - SIZE as u64)?;
    ensure!(
        f.read(&mut [0; 1])? == 0 && hex::encode(hash.finalize()) == sha,
        "HDI bytes differ from original launch media"
    );
    Ok((geom.header_size, boot))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Class {
    MatchingAllBytes,
    MatchingObservedBytes,
    DifferingObservedBytes,
    OutsideBootImage,
    CrossesBoundary,
    AddressTranslationUnknown,
}

struct Instruction {
    pc: u32,
    base: u32,
    eip: u32,
    cr0: u32,
    width: u32,
    bytes: Vec<u8>,
    mask: u32,
}
impl Instruction {
    fn location<'a>(&self, boot: &'a [u8; SIZE]) -> (Class, Option<(usize, &'a [u8])>) {
        if self.cr0 >> 31 != 0 || self.base.checked_add(self.eip) != Some(self.pc) {
            return (Class::AddressTranslationUnknown, None);
        }
        let last = self.bytes.len() as u32 - 1;
        let Some(end) = self.pc.checked_add(last) else {
            return (Class::AddressTranslationUnknown, None);
        };
        if self.width == 16 && self.eip.checked_add(last).is_none_or(|ip| ip > 0xffff) {
            return (Class::AddressTranslationUnknown, None);
        }
        let range = START..START + SIZE as u32;
        if end < range.start || self.pc >= range.end {
            // This archive omits the A20 gate. High linear addresses may alias the boot RAM.
            return if (self.pc..=end).any(|byte| range.contains(&(byte & 0xfffff))) {
                (Class::AddressTranslationUnknown, None)
            } else {
                (Class::OutsideBootImage, None)
            };
        }
        let Some(offset) = self.pc.checked_sub(START) else {
            return (Class::CrossesBoundary, None);
        };
        let n = offset as usize;
        let Some(raw) = boot.get(n..n + self.bytes.len()) else {
            return (Class::CrossesBoundary, None);
        };
        let class = if self
            .bytes
            .iter()
            .zip(raw)
            .enumerate()
            .any(|(i, (a, b))| self.mask & (1 << i) != 0 && a != b)
        {
            Class::DifferingObservedBytes
        } else if self.mask == (1 << self.bytes.len()) - 1 {
            Class::MatchingAllBytes
        } else {
            Class::MatchingObservedBytes
        };
        (class, Some((n, raw)))
    }
}
#[derive(Serialize)]
struct Sample {
    ordinal: u64,
    tick: u64,
    eip: u32,
    cs_base: u32,
    fetched_mask: u32,
    instruction_bytes: String,
    original_bytes: Option<String>,
    file_offset: Option<u64>,
}
#[derive(Default, Serialize)]
struct Hits {
    count: u64,
    first: Option<Sample>,
    last: Option<Sample>,
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    header_bytes: u32,
    load_address: u32,
    boot_bytes: usize,
    pc: u32,
    instruction_records: u64,
    counts: BTreeMap<Class, u64>,
    locations: BTreeMap<Class, Hits>,
}
pub fn lookup(dir: &Path, digest: &str, hdi: &Path, address: u64) -> Result<Receipt> {
    let pc = address.try_into()?;
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let m = &checked.manifest;
    ensure!(
        m.runtime.system == "pc98"
            && m.runtime.adapter_id == "np2kai-libretro"
            && m.runtime.emulator_upstream_revision == super::np2kai_launch::UPSTREAM
            && matches!(
                m.runtime.emulator_patchset_sha256.as_str(),
                "9f24abdc6ca3fdfc43a46b63162c2bbf288c44649967d8d19042091204118a47"
                    | super::np2kai_launch::PATCHSET_0019
                    | super::np2kai_reset_stream::PATCHSET
            )
            && m.request
                .event_classes
                .iter()
                .any(|c| c.id == "pc98_np2kai_ia32_instruction"),
        "expected a supported, fenced PC-98 NP2kai IA-32 archive"
    );
    let sha = m
        .runtime
        .content
        .sha256
        .clone()
        .context("missing original HDI digest")?;
    let (header, boot) = disk(hdi, m.runtime.content.bytes, &sha)?;
    let mut counts = BTreeMap::new();
    let mut hits = BTreeMap::<Class, Hits>::new();
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let field = |key| -> Result<u32> { Ok(number(e, key)?.try_into()?) };
        let raw = e.payload["instruction_bytes"]
            .as_str()
            .context("missing native x86 bytes")?;
        let row = Instruction {
            pc: field("pc")?,
            base: field("cs_base")?,
            eip: field("eip")?,
            cr0: field("cr0")?,
            width: field("default_operand_width")?,
            bytes: hex::decode(raw)?,
            mask: field("fetched_mask")?,
        };
        ensure!(
            (1..=24).contains(&row.bytes.len())
                && row.bytes.len() as u64 == number(e, "byte_count")?
                && row.mask & 1 == 1
                && row.mask >> row.bytes.len() == 0,
            "invalid native x86 byte mask"
        );
        let (class, source) = row.location(&boot);
        *counts.entry(class).or_insert(0) += 1;
        if row.pc == pc {
            let ordinal = number(e, "ordinal")?;
            let sample = || Sample {
                ordinal,
                tick: e.clock.tick,
                eip: row.eip,
                cs_base: row.base,
                fetched_mask: row.mask,
                instruction_bytes: raw.into(),
                original_bytes: source.map(|(_, b)| hex::encode(b)),
                file_offset: source.map(|(n, _)| u64::from(header) + n as u64),
            };
            let hit = hits.entry(class).or_default();
            hit.count += 1;
            if hit.first.is_none() {
                hit.first = Some(sample())
            };
            hit.last = Some(sample());
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified()
            && counts.values().sum::<u64>() == trace.instruction_records,
        "incomplete PC-98 dispatch count"
    );
    Ok(Receipt {
        manifest_sha256: trace.manifest_sha256,
        media_sha256: sha,
        header_bytes: header,
        load_address: START,
        boot_bytes: SIZE,
        pc,
        instruction_records: trace.instruction_records,
        counts,
        locations: hits,
    })
}

#[cfg(test)]
#[path = "np2kai_hdi_fetch_tests.rs"]
mod tests;
