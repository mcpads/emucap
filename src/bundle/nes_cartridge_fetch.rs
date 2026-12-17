//! Map serviced RP2A03 opcode reads to original iNES and NES 2.0 files.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::path::Path;
const BANK: u32 = 0x4000;

#[derive(Debug, PartialEq)]
pub(super) struct Image {
    mapper: u16,
    submapper: Option<u8>,
    prg_base: u32,
    prg_bytes: u32,
}

fn rom_size(lsb: u8, msb: u8, unit: u32) -> Result<u32> {
    if msb == 15 {
        (1u32
            .checked_shl(u32::from(lsb >> 2))
            .and_then(|n| n.checked_mul(u32::from((lsb & 3) * 2 + 1))))
        .context("NES 2.0 size overflow")
    } else {
        Ok(((u32::from(msb) << 8) | u32::from(lsb)) * unit)
    }
}

impl Image {
    pub(super) fn parse(raw: &[u8]) -> Result<Self> {
        ensure!(
            raw.len() >= 16 && raw.starts_with(b"NES\x1a") && raw[7] & 3 == 0,
            "expected raw standard NES image"
        );
        let nes2 = raw[7] & 12 == 8;
        ensure!(
            nes2 && raw[14] & 3 == 0 || raw[7] & 12 == 0 && raw[12..16] == [0; 4],
            "unsupported NES header"
        );
        let mapper = u16::from((raw[6] >> 4) | (raw[7] & 0xf0))
            | if nes2 { u16::from(raw[8] & 15) << 8 } else { 0 };
        let high = if nes2 { raw[9] } else { 0 };
        let prg_bytes = rom_size(raw[4], high & 15, BANK)?;
        let chr = rom_size(raw[5], high >> 4, BANK / 2)?;
        let prg_base = 16 + if raw[6] & 4 != 0 { 512 } else { 0 };
        ensure!(
            u64::from(prg_base) + u64::from(prg_bytes) + u64::from(chr) == raw.len() as u64
                && prg_bytes <= 0x400000
                && prg_bytes.is_multiple_of(BANK)
                && ((mapper == 0 && [BANK, 2 * BANK].contains(&prg_bytes))
                    || (mapper == 2 && prg_bytes >= 2 * BANK)),
            "unsupported NROM/UxROM mapper, bank size or container length"
        );
        Ok(Self {
            mapper,
            submapper: nes2.then_some(raw[8] >> 4),
            prg_bytes,
            prg_base,
        })
    }
}

impl Image {
    pub(super) fn bank_location(&self, offset: u32, addr: u16) -> Result<()> {
        let a = u32::from(addr);
        ensure!(
            a >= 0x8000
                && offset < self.prg_bytes
                && offset % BANK == a % BANK
                && (if self.mapper == 0 {
                    offset == (a - 0x8000) % self.prg_bytes
                } else {
                    a < 0xc000 || offset / BANK + 1 == self.prg_bytes / BANK
                }),
            "NES physical fetch offset contradicts NROM/UxROM CPU mapping"
        );
        Ok(())
    }
    pub(super) fn identity(&self) -> (u16, Option<u8>, u32, u32) {
        (self.mapper, self.submapper, self.prg_base, self.prg_bytes)
    }
}
pub fn lookup(dir: &Path, digest: &str, rom: &Path, pc: u16) -> Result<Value> {
    super::mesen_cartridge::lookup(dir, digest, rom, pc, false)
}
#[cfg(test)]
#[path = "nes_cartridge_fetch_tests.rs"]
mod tests;
