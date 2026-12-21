//! Compare the ARM7 execute-stage opcode with the original Mesen GBA cartridge image.
use super::{
    dispatch_samples::Samples,
    gba_save_boundary::INSTRUCTION,
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

#[path = "gba_gamepak_decode.rs"]
mod decode;

const MIB: usize = 1 << 20;

struct GamePak<'a> {
    raw: &'a [u8],
    loaded_len: usize,
}

#[derive(Serialize)]
struct Location {
    source: &'static str,
    file_offset: Option<usize>,
    original_opcode: Option<u32>,
}

impl Location {
    fn outside(source: &'static str) -> Self {
        Self {
            source,
            file_offset: None,
            original_opcode: None,
        }
    }
}

impl<'a> GamePak<'a> {
    fn new(raw: &'a [u8]) -> Result<Self> {
        ensure!(
            (0xc0..=32 * MIB).contains(&raw.len()),
            "expected a raw Game Pak image"
        );
        // GbaConsole duplicates Classic NES Series 1 MiB images twice at load time.
        let loaded_len = if raw.len() == MIB && raw[0xac] == b'F' {
            4 * MIB
        } else {
            raw.len()
        };
        Ok(Self { raw, loaded_len })
    }

    fn locate(&self, pc: u32, width: u32) -> Location {
        if !pc.is_multiple_of(width) {
            return Location::outside("unaligned");
        }
        if !(0x08000000..0x0e000000).contains(&pc) {
            return Location::outside("outside_game_pak_rom");
        }
        // The recording does not include GPIO readability or EEPROM configuration.
        if pc <= 0x080000c9 && pc + width > 0x080000c4 {
            return Location::outside("possible_gpio");
        }
        if pc >= 0x0dffff00 || (self.loaded_len <= 16 * MIB && pc >= 0x0d000000) {
            return Location::outside("possible_eeprom");
        }
        let bus_offset = (pc & 0x01ffffff) as usize;
        if bus_offset + width as usize > self.loaded_len {
            return Location::outside("outside_loaded_image");
        }
        let offset = bus_offset % self.raw.len();
        let bytes = &self.raw[offset..offset + width as usize];
        let mut word = [0; 4];
        word[..bytes.len()].copy_from_slice(bytes);
        Location {
            source: "game_pak_rom",
            file_offset: Some(offset),
            original_opcode: Some(u32::from_le_bytes(word)),
        }
    }
}

#[derive(Serialize)]
struct Mode {
    location: Location,
    matched: Samples,
    differed: Samples,
    unmapped: Samples,
}

impl Mode {
    fn new(location: Location) -> Self {
        Self {
            location,
            matched: Samples::default(),
            differed: Samples::default(),
            unmapped: Samples::default(),
        }
    }
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    rom_sha256: String,
    pc: u32,
    instruction_records: u64,
    matching_dispatches: u64,
    differing_dispatches: u64,
    unmapped_dispatches: u64,
    arm: Mode,
    thumb: Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    typed: Option<decode::Contexts>,
}

pub fn lookup(dir: &Path, digest: &str, rom: &Path, address: u64) -> Result<Receipt> {
    lookup_with_decode(dir, digest, rom, address, false)
}

pub fn lookup_with_decode(
    dir: &Path,
    digest: &str,
    rom: &Path,
    address: u64,
    typed: bool,
) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    ensure!(pc & 1 == 0, "expected a halfword-aligned GBA address");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let m = &checked.manifest;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest)
            && m.runtime.system == "gba"
            && m.runtime.adapter_id == "mesen2-live"
            && m.runtime
                .content
                .path_hint
                .as_deref()
                .and_then(|name| Path::new(name).extension()?.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gba"))
            && m.request.event_classes.iter().any(|c| c.id == INSTRUCTION),
        "expected a digest-bound Mesen GBA instruction window"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(rom, (32 * MIB) as u64)?;
    let rom_sha256 = hex::encode(Sha256::digest(&image));
    ensure!(
        m.runtime.content.bytes == image.len() as u64
            && m.runtime.content.sha256.as_deref() == Some(&rom_sha256),
        "Game Pak differs from the primary launch image"
    );
    let pak = GamePak::new(&image)?;
    let mut r = Receipt {
        manifest_sha256: checked.manifest_sha256.clone(),
        rom_sha256,
        pc,
        instruction_records: 0,
        matching_dispatches: 0,
        differing_dispatches: 0,
        unmapped_dispatches: 0,
        typed: typed.then(decode::Contexts::default),
        arm: Mode::new(pak.locate(pc, 4)),
        thumb: Mode::new(pak.locate(pc, 2)),
    };
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let observed = u32::try_from(number(e, "pc")?)?;
        let opcode = u32::try_from(number(e, "opcode")?)?;
        let cpsr = u32::try_from(number(e, "cpsr")?)?;
        let thumb = cpsr & 32 != 0;
        let width = if thumb { 2 } else { 4 };
        ensure!(
            number(e, "width")? == u64::from(width)
                && observed.is_multiple_of(width)
                && (!thumb || opcode <= 0xffff),
            "inconsistent ARM7 execute-stage coordinates"
        );
        let mode = if thumb { &mut r.thumb } else { &mut r.arm };
        let samples = match pak.locate(observed, width).original_opcode {
            Some(value) if value == opcode => {
                r.matching_dispatches += 1;
                if observed == pc {
                    if let Some(contexts) = &mut r.typed {
                        contexts.observe(pc, cpsr, opcode, number(e, "ordinal")?, e.clock.tick);
                    }
                }
                &mut mode.matched
            }
            Some(_) => {
                r.differing_dispatches += 1;
                &mut mode.differed
            }
            None => {
                r.unmapped_dispatches += 1;
                &mut mode.unmapped
            }
        };
        if pc == observed {
            samples.record(number(e, "ordinal")?, e.clock.tick, opcode);
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified()
            && trace.instruction_records
                == r.matching_dispatches + r.differing_dispatches + r.unmapped_dispatches,
        "expected all native ARM7 dispatches"
    );
    r.instruction_records = trace.instruction_records;
    Ok(r)
}

#[cfg(test)]
#[path = "gba_gamepak_tests.rs"]
mod tests;
