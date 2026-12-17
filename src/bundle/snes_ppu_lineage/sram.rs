//! Validate the pinned host's static save RAM map once, then resolve every
//! serviced bus address against it. A header alone cannot identify a custom board.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const UNMAPPED: u32 = u32::MAX;
const PAGE: usize = 0x1000;
const HEADERS: [usize; 4] = [0x7fb0, 0xffb0, 0x407fb0, 0x40ffb0];

pub(super) struct Map {
    header: usize,
    pub size: usize,
    pages: Vec<u32>,
    digest: String,
}

// BaseCartridge::GetHeaderScore on the already copier-stripped linear image.
// The host breaks ties in favor of the last viable header.
fn score(rom: &[u8], header: usize) -> Option<i32> {
    let h = rom.get(header..header + 0x50)?;
    let word = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
    let vector = word(0x4c).checked_sub(0x8000)?;
    let op = rom[header - 0x7fb0 + usize::from(vector)];
    let mut points = match op {
        0x18 | 0x78 | 0x4c | 0x5c | 0x20 | 0x22 | 0x9c => 8,
        0xc2 | 0xe2 | 0xa9 | 0xa2 | 0xa0 => 4,
        0x00 | 0xff | 0xcc => -8,
        _ => 0,
    };
    let mode = h[0x25] & !0x10;
    points += i32::from(if header & 0x8000 == 0 {
        matches!(mode, 0x20 | 0x22)
    } else {
        matches!(mode, 0x21 | 0x25)
    });
    points += i32::from(h[0x26] < 8) + i32::from(h[0x27] < 16) + i32::from(h[0x28] < 8);
    if word(0x2c) == !word(0x2e) && !matches!(word(0x2c), 0 | 0xffff) {
        points += 8;
    }
    Some(points.max(0))
}

fn page_starts(header: usize, length: usize, size: usize, strict: bool) -> Vec<u32> {
    let mut pages = vec![UNMAPPED; 0x1000000 / PAGE];
    if size == 0 {
        return pages;
    }
    // Each separately registered bank range starts at physical offset zero.
    let mut register = |banks: std::ops::RangeInclusive<usize>, start: usize, end: usize| {
        let mut offset = 0;
        for bank in banks {
            for addr in (start..end).step_by(PAGE) {
                pages[(bank * 0x10000 + addr) / PAGE] = offset as u32;
                offset = (offset + PAGE) % size;
            }
        }
    };
    if header & 0x8000 == 0 {
        let end = if length >= 0x200000 { 0x8000 } else { 0x10000 };
        register(0x70..=0x7d, 0, end);
        register(0xf0..=0xff, 0, end);
    } else if header == 0xffb0 {
        register(0x20..=0x3f, 0x6000, 0x8000);
        register(0xa0..=0xbf, 0x6000, 0x8000);
    } else {
        if !strict {
            register(0x20..=0x3f, 0x6000, 0x8000);
        }
        register(0x80..=0xbf, 0x6000, 0x8000);
    }
    pages
}

impl Map {
    pub fn checked(rom: &[u8], fence: &Value) -> Result<Self> {
        let (_, header) = HEADERS
            .into_iter()
            .filter_map(|h| score(rom, h).map(|points| (points, h)))
            .max()
            .context("missing usable SNES SRAM header")?;
        let shift = (rom[header + 0x28] & 15).min(8);
        let size = if shift == 0 { 0 } else { 1024 << shift };
        ensure!(
            fence["sram_header"] == header && fence["sram_size"] == size,
            "SRAM header or size differs from the pinned cartridge"
        );
        for strict in [false, true] {
            let pages = page_starts(header, rom.len(), size, strict);
            let mut hash = Sha256::new();
            for offset in &pages {
                hash.update(offset.to_le_bytes());
            }
            let digest = hex::encode(hash.finalize());
            if fence["sram_pages_sha256"] == digest {
                return Ok(Self {
                    header,
                    size,
                    pages,
                    digest,
                });
            }
            if header != 0x40ffb0 {
                break;
            }
        }
        anyhow::bail!("unsupported or mismatched SRAM page mapping")
    }

    pub fn verify(&self, fence: &Value) -> Result<()> {
        ensure!(
            fence["sram_header"] == self.header
                && fence["sram_size"] == self.size
                && fence["sram_pages_sha256"] == self.digest,
            "SRAM map changed within a recording or campaign"
        );
        Ok(())
    }

    pub fn offset(&self, bus: u32) -> Option<u32> {
        let base = *self.pages.get(bus as usize / PAGE)?;
        // A 2 KiB chip mirrors within a single 4 KiB handler.
        (base != UNMAPPED).then(|| (base + (bus & 0xfff)) & (self.size as u32 - 1))
    }

    // Linear power-of-two ROMs have no uneven tail mirror. SRAM and WRAM
    // mappings take precedence where they cover a ROM bank.
    pub fn linear_prg(&self, bus: u32, len: usize) -> Option<u32> {
        if !len.is_power_of_two()
            || len > 0x400000
            || self.offset(bus).is_some()
            || (0x7e0000..0x800000).contains(&bus)
        {
            return None;
        }
        let offset = match self.header {
            0x7fb0 if bus & 0x8000 != 0 => ((bus & 0x7f0000) >> 1) | (bus & 0x7fff),
            0xffb0 if bus & 0x408000 != 0 => bus & 0x3fffff,
            _ => return None,
        };
        Some(offset & (len as u32 - 1))
    }

    pub fn description(&self) -> Value {
        json!({"sram_header":self.header,"sram_size":self.size,"sram_pages_sha256":self.digest})
    }
}
