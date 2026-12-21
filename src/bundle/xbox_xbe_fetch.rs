//! Nominal default.xbe section coordinates and actual x86 decoder/execute-TLB observations.
use super::{
    instruction_block::{self, Schema},
    instruction_trace::verify_checked_window_observing,
    publish::verify_published_recording,
    xbox_xiso_image::{word, Image},
};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Source {
    Header,
    File { section: u32, executable: bool },
    VirtualTail { section: u32, executable: bool },
}
#[derive(Clone, Serialize)]
struct Candidate {
    #[serde(flatten)]
    source: Source,
    xbe_offset: Option<u32>,
    disc_offset: Option<u64>,
    byte: Option<u8>,
}
struct Section {
    address: u32,
    virtual_size: u32,
    raw: u32,
    raw_size: u32,
    executable: bool,
}
struct Layout {
    base: u32,
    headers: u32,
    sections: Vec<Section>,
}
impl Layout {
    fn parse(x: &[u8]) -> Result<Self> {
        ensure!(x.len() >= 0x128 && &x[..4] == b"XBEH", "invalid XBE header");
        let (base, headers) = (word(x, 0x104), word(x, 0x108));
        let start = word(x, 0x120)
            .checked_sub(base)
            .context("section table below XBE base")? as usize;
        let count = word(x, 0x11c) as usize;
        ensure!(
            (1..=4096).contains(&count)
                && (headers as usize) <= x.len()
                && start >= 0x128
                && start + count * 56 <= headers as usize,
            "invalid XBE section table"
        );
        let mut sections = Vec::with_capacity(count);
        for h in x[start..start + count * 56].as_chunks::<56>().0 {
            let (address, virtual_size, raw, raw_size) =
                (word(h, 4), word(h, 8), word(h, 12), word(h, 16));
            ensure!(
                u64::from(raw) + u64::from(raw_size) <= x.len() as u64
                    && u64::from(address) + u64::from(virtual_size) <= 1 << 32,
                "invalid XBE section extent"
            );
            sections.push(Section {
                address,
                virtual_size,
                raw,
                raw_size,
                executable: word(h, 0) & 4 != 0,
            });
        }
        Ok(Self {
            base,
            headers,
            sections,
        })
    }
    fn candidates(&self, image: &Image, va: u32) -> Vec<Candidate> {
        let coordinate = |source, offset: Option<u32>| Candidate {
            source,
            xbe_offset: offset,
            disc_offset: offset.map(|n| image.disc_offset + u64::from(n)),
            byte: offset.map(|n| image.xbe[n as usize]),
        };
        let mut list = Vec::new();
        if let Some(delta) = va.checked_sub(self.base).filter(|&n| n < self.headers) {
            list.push(coordinate(Source::Header, Some(delta)));
        }
        for (i, s) in self.sections.iter().enumerate() {
            if let Some(delta) = va.checked_sub(s.address).filter(|&n| n < s.virtual_size) {
                let section = i as u32;
                let executable = s.executable;
                if delta < s.raw_size {
                    list.push(coordinate(
                        Source::File {
                            section,
                            executable,
                        },
                        Some(s.raw + delta),
                    ));
                } else {
                    list.push(coordinate(
                        Source::VirtualTail {
                            section,
                            executable,
                        },
                        None,
                    ));
                }
            }
        }
        list
    }
}
#[derive(Clone, Serialize)]
struct Sample {
    ordinal: u64,
    tick: u64,
    eip: u32,
    cs_base: u32,
    physical_first: u64,
    physical_last: u64,
    opcode_hex: String,
}
#[derive(Serialize)]
struct Hits {
    width: usize,
    crosses_linear_page: bool,
    nominal_bytes_equal: Option<bool>,
    count: u64,
    first: Sample,
    last: Sample,
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    disc_sha256: String,
    xbe_sha256: String,
    xbe_disc_offset: u64,
    xbe_bytes: usize,
    pc: u32,
    instruction_records: u64,
    hits: u64,
    byte_candidates: Vec<Vec<Candidate>>,
    observations: Vec<Hits>,
    native_last_writer_observed: bool,
}

pub fn lookup(bundle: &Path, digest: &str, disc: &Path, address: u64) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest),
        "manifest digest mismatch"
    );
    let m = &checked.manifest;
    ensure!(
        m.runtime.system == "xbox"
            && m.runtime.adapter_id == "xemu-rust-qmp-gdb"
            && m.request
                .event_classes
                .iter()
                .any(|c| c.id == "xbox_x86_instruction_block"),
        "expected an Xbox native x86 dispatch interval"
    );
    let disc_sha256 = m
        .runtime
        .content
        .sha256
        .clone()
        .context("missing original disc SHA-256")?;
    let image = Image::read(disc, m.runtime.content.bytes, &disc_sha256)?;
    let xbe_sha256 = hex::encode(Sha256::digest(&image.xbe));
    let layout = Layout::parse(&image.xbe)?;
    let mut byte_candidates: Vec<_> = (0..15)
        .map(|i| layout.candidates(&image, pc.wrapping_add(i)))
        .collect();
    let mut groups = BTreeMap::<(usize, Option<bool>), Hits>::new();
    let mut records = 0;
    let mut hits = 0;
    let mut widest = 1;
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        ensure!(
            e.class == "xbox_x86_instruction_block",
            "expected Xbox dispatch block"
        );
        let raw = e.payload["block_hex"]
            .as_str()
            .context("missing Xbox instruction block")?;
        ensure!(
            raw.len() <= 2 * instruction_block::MAX_BYTES,
            "oversized Xbox block"
        );
        instruction_block::decode(
            Schema::Xbox,
            &hex::decode(raw)?,
            |ordinal, tick, actual, cells| {
                records += 1;
                if actual != pc {
                    return Ok(());
                }
                let width = word(cells, 24) as usize;
                let opcode = &cells[28..28 + width];
                let expected: Option<Vec<u8>> = byte_candidates[..width]
                    .iter()
                    .map(|c| match &c[..] {
                        [one] => one.byte,
                        _ => None,
                    })
                    .collect();
                let equal = expected.as_deref().map(|v| v == opcode);
                let sample = Sample {
                    ordinal,
                    tick,
                    eip: word(cells, 4),
                    cs_base: word(cells, 32 * 4),
                    physical_first: u64::from_le_bytes(cells[8..16].try_into()?),
                    physical_last: u64::from_le_bytes(cells[16..24].try_into()?),
                    opcode_hex: hex::encode(opcode),
                };
                let crosses_linear_page = (pc & 4095) + width as u32 > 4096;
                if !crosses_linear_page {
                    ensure!(
                        sample.physical_first.checked_add(width as u64 - 1)
                            == Some(sample.physical_last),
                        "inconsistent same-page x86 fetch endpoints"
                    );
                }
                let group = groups.entry((width, equal)).or_insert_with(|| Hits {
                    width,
                    crosses_linear_page,
                    nominal_bytes_equal: equal,
                    count: 0,
                    first: sample.clone(),
                    last: sample.clone(),
                });
                group.count += 1;
                group.last = sample;
                hits += 1;
                widest = widest.max(width);
                Ok(())
            },
        )?;
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified() && records == trace.instruction_records,
        "incomplete native x86 dispatch coverage"
    );
    byte_candidates.truncate(widest);
    Ok(Receipt {
        manifest_sha256: trace.manifest_sha256,
        disc_sha256,
        xbe_sha256,
        xbe_disc_offset: image.disc_offset,
        xbe_bytes: image.xbe.len(),
        pc,
        instruction_records: records,
        hits,
        byte_candidates,
        observations: groups.into_values().collect(),
        native_last_writer_observed: false,
    })
}

#[cfg(test)]
#[path = "xbox_xbe_fetch_tests.rs"]
mod tests;
