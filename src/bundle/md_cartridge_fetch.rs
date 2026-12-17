//! Attribute the actual first 68000 opcode word to the loaded raw MD cartridge.
use super::{
    event::EventEnvelope,
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

pub(super) const STREAM: &str = "md_stream_instruction";
pub(super) const STREAM_FENCE: &str = "md_stream_instruction_fence";
pub(super) const CLASS: &str = "md_cartridge_instruction";
pub(super) const FENCE: &str = "md_cartridge_instruction_fence";

#[derive(Debug)]
pub(super) struct Fetch {
    ordinal: u64,
    pc: u32,
    opcode: u16,
    source: u8,
    bus: u32,
    offset: u32,
    bank: u8,
}

impl Fetch {
    pub(super) fn parse(e: &EventEnvelope, size: u64) -> Result<Self> {
        let r = Self {
            ordinal: number(e, "ordinal")?,
            pc: number(e, "pc")?.try_into()?,
            opcode: number(e, "opcode")?.try_into()?,
            source: number(e, "fetch_source")?.try_into()?,
            bus: number(e, "bus_address")?.try_into()?,
            offset: number(e, "source_offset")?.try_into()?,
            bank: number(e, "bank")?.try_into()?,
        };
        r.validate(size)?;
        Ok(r)
    }

    fn validate(&self, size: u64) -> Result<()> {
        let r = self;
        ensure!(
            r.bus == r.pc & 0xfffffe,
            "MD fetch differs from 68000 bus address"
        );
        ensure!(r.source == 3 || r.bank == 0, "unexpected MD bank selector");
        let valid = match r.source {
            0 => r.offset == 0,
            1 | 2 => r.bus < 0x400000 && r.offset == r.bus,
            3 => {
                r.bus < 0x400000
                    && r.bank < 64
                    && r.offset == (u32::from(r.bank) << 19 | (r.bus & 0x7ffff))
                    && (r.bus >= 0x80000 || r.bank == 0)
            }
            4 => r.bus >= 0xe00000 && r.offset == r.bus & 0xffff,
            5 => r.bus < 0x800000 && r.offset <= r.bus,
            _ => false,
        };
        ensure!(valid, "invalid MD fetch source or address");
        if (1..=3).contains(&r.source) {
            ensure!(
                u64::from(r.offset) + 2 <= size,
                "MD opcode extends outside cartridge"
            );
        }
        Ok(())
    }

    pub(super) fn hash(&self, tick: u64, hash: &mut Sha256) {
        hash.update(self.ordinal.to_le_bytes());
        hash.update(tick.to_le_bytes());
        hash.update(self.pc.to_le_bytes());
        hash.update(self.opcode.to_le_bytes());
        hash.update(self.bus.to_le_bytes());
        hash.update([self.source]);
        hash.update(self.offset.to_le_bytes());
        hash.update([self.bank]);
    }
}

#[derive(Serialize)]
pub struct Location {
    source: &'static str,
    bank: Option<u8>,
    file_offset: Option<u32>,
    ram_offset: Option<u32>,
    opcode: u16,
    count: u64,
    first_ordinal: u64,
    last_ordinal: u64,
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    bus_address: u32,
    instruction_records: u64,
    verified_cartridge_fetches: u64,
    locations: Vec<Location>,
}

pub fn lookup(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    ensure!(
        address <= 0xffffff && address & 1 == 0,
        "expected an aligned 24-bit MD bus word address"
    );
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    ensure!(
        checked.manifest.runtime.system == "md"
            && checked.manifest.runtime.adapter_id == "mednafen"
            && checked
                .manifest
                .request
                .event_classes
                .iter()
                .any(|e| matches!(e.id.as_str(), CLASS | STREAM)),
        "expected an MD cartridge dispatch archive"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(media, 128 << 20)?;
    let sha = hex::encode(Sha256::digest(&image));
    let bytes = image.len() as u64;
    ensure!(
        checked.manifest.runtime.content.bytes == bytes
            && checked.manifest.runtime.content.sha256.as_ref() == Some(&sha),
        "raw MD cartridge differs from the managed primary content"
    );
    let mut locations = BTreeMap::new();
    let mut verified = 0;
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let r = Fetch::parse(e, bytes)?;
        let rom = (1..=3).contains(&r.source);
        if rom {
            let bytes = image
                .get(r.offset as usize..r.offset as usize + 2)
                .context("incomplete cartridge word")?;
            ensure!(
                bytes == r.opcode.to_be_bytes(),
                "MD opcode differs from cartridge at {:#x}",
                r.offset
            );
            verified += 1;
        }
        if u64::from(r.bus) == address {
            let entry = locations
                .entry((r.source, r.bank, r.offset, r.opcode))
                .or_insert_with(|| Location {
                    source: [
                        "unknown",
                        "linear_rom",
                        "sram_board_rom",
                        "ssf2_rom",
                        "work_ram",
                        "sram",
                    ][r.source as usize],
                    bank: (r.source == 3).then_some(r.bank),
                    file_offset: rom.then_some(r.offset),
                    ram_offset: (r.source >= 4).then_some(r.offset),
                    opcode: r.opcode,
                    count: 0,
                    first_ordinal: r.ordinal,
                    last_ordinal: r.ordinal,
                });
            entry.count += 1;
            entry.last_ordinal = r.ordinal;
        }
        Ok(())
    })?
    .receipt;
    Ok(Receipt {
        manifest_sha256: trace.manifest_sha256,
        media_sha256: sha,
        bus_address: address as u32,
        instruction_records: trace.instruction_records,
        verified_cartridge_fetches: verified,
        locations: locations.into_values().collect(),
    })
}

#[cfg(test)]
#[path = "md_cartridge_fetch_tests.rs"]
mod tests;

pub(super) struct StreamWord {
    pub(super) tick: u64,
    discarded: bool,
    fetch: Fetch,
}

pub(super) fn stream(
    event: &EventEnvelope,
    size: u64,
    mut visit: impl FnMut(&StreamWord, &[u8]) -> Result<()>,
) -> Result<()> {
    let text = event.payload["stream_le"]
        .as_str()
        .context("missing MD stream bytes")?;
    ensure!(
        text.len() <= 16 * 42 && text.len().is_multiple_of(42),
        "invalid MD stream word extent"
    );
    let data = hex::decode(text)?;
    let mut previous = event.clock.tick;
    let mut pc = (number(event, "pc")? as u32).wrapping_add(2);
    for raw in data.as_chunks::<21>().0 {
        let role = raw[0];
        let tick = u64::from_le_bytes(raw[1..9].try_into()?);
        let address = u32::from_le_bytes(raw[9..13].try_into()?);
        ensure!(
            role <= 1 && tick >= previous && address <= 0xff_fffe && address & 1 == 0,
            "invalid returned MD instruction-stream word"
        );
        if role == 0 {
            ensure!(
                address == pc & 0xff_fffe,
                "MD extension word differs from sequential instruction PC"
            );
            pc = pc.wrapping_add(2);
        }
        let fetch = Fetch {
            ordinal: number(event, "ordinal")?,
            pc: address,
            bus: address,
            opcode: u16::from_le_bytes(raw[13..15].try_into()?),
            source: raw[15],
            bank: raw[16],
            offset: u32::from_le_bytes(raw[17..21].try_into()?),
        };
        fetch.validate(size)?;
        visit(
            &StreamWord {
                tick,
                discarded: role == 1,
                fetch,
            },
            raw,
        )?;
        previous = tick;
    }
    Ok(())
}

fn original_word(fetch: &Fetch, image: &[u8]) -> Result<Option<u16>> {
    if !(1..=3).contains(&fetch.source) {
        return Ok(None);
    }
    let offset = fetch.offset as usize;
    let bytes = image
        .get(offset..offset + 2)
        .context("MD stream extends outside cartridge")?;
    let word = u16::from_be_bytes(bytes.try_into()?);
    ensure!(
        word == fetch.opcode,
        "MD stream word differs from mapped cartridge bytes"
    );
    Ok(Some(word))
}

pub fn typed(
    bundle: &Path,
    digest: &str,
    media: &Path,
    address: u64,
    ordinal: u64,
) -> Result<serde_json::Value> {
    use serde_json::json;
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    ensure!(
        address <= 0xff_fffe && address & 1 == 0,
        "expected aligned MD bus PC"
    );
    ensure!(
        checked.manifest.runtime.system == "md"
            && checked.manifest.runtime.adapter_id == "mednafen"
            && checked
                .manifest
                .request
                .event_classes
                .iter()
                .any(|e| e.id == STREAM),
        "typed MD lookup requires a native instruction-stream archive"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(media, 128 << 20)?;
    let sha = hex::encode(Sha256::digest(&image));
    ensure!(
        Some(&sha) == checked.manifest.runtime.content.sha256.as_ref()
            && image.len() as u64 == checked.manifest.runtime.content.bytes,
        "raw MD cartridge differs from the managed primary content"
    );
    let mut selected = None;
    let mut successor = None;
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |event| {
        let current = number(event, "ordinal")?;
        if Some(current) == ordinal.checked_add(1) {
            successor = Some(
                json!({"ordinal":current,"pc":number(event,"pc")?,"tick":event.clock.tick,
                            "sr":number(event,"sr")?,"d0":number(event,"d0")?}),
            );
        }
        if current != ordinal {
            return Ok(());
        }
        let fetch = Fetch::parse(event, image.len() as u64)?;
        ensure!(
            u64::from(fetch.bus) == address,
            "MD ordinal has a different bus PC"
        );
        let original = original_word(&fetch, &image)?;
        let mut code = fetch.opcode.to_be_bytes().to_vec();
        let mut words = Vec::new();
        let mut all_rom = original.is_some();
        stream(event, image.len() as u64, |word, _| {
            let source = original_word(&word.fetch, &image)?;
            if !word.discarded {
                code.extend_from_slice(&word.fetch.opcode.to_be_bytes());
                all_rom &= source.is_some();
            }
            words.push(json!({"discarded":word.discarded,"tick":word.tick,"bus_address":word.fetch.bus,
                "returned_word":word.fetch.opcode,"fetch_source":word.fetch.source,"bank":word.fetch.bank,
                "source_offset":word.fetch.offset,"original_rom_word":source}));
            Ok(())
        })?;
        let sr = number(event, "sr")?.try_into()?;
        let typed = super::m68000_decode::decode(&code, fetch.pc, sr)?;
        selected = Some(
            json!({"pc":fetch.pc,"ordinal":current,"tick":event.clock.tick,"sr":sr,"opcode":fetch.opcode,
            "opcode_source":fetch.source,"opcode_offset":fetch.offset,"opcode_bank":fetch.bank,"original_opcode":original,
            "all_instruction_words_match_cartridge":all_rom,"stream_reads":words,"typed":typed}),
        );
        Ok(())
    })?;
    Ok(
        json!({"manifest_sha256":digest,"media_sha256":sha,"instruction":selected.context("MD ordinal is outside this archive")?,
              "instruction_records":trace.receipt.instruction_records,"observed_successor":successor}),
    )
}
