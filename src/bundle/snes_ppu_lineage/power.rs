//! A terminal snapshot can confirm a value, but cannot identify its producer.
//! Only a continuous run from the first reset may use the native power-on
//! receipts. Later standalone intervals still verify the receipts and counters.
use super::ledger::{Cell, Origin};
use super::{Position, RecordingOrigin};
use crate::bundle::recording_manifest::RuntimeIdentity;
use crate::launch::mesen;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const VRAM: usize = 0x10000;
const CGRAM: usize = 0x200;

pub(super) fn qualify(
    runtime: &RuntimeIdentity,
    origin: RecordingOrigin,
    first: u64,
) -> Result<()> {
    ensure!(
        runtime
            .execution_profile
            .as_ref()
            .is_some_and(|p| p.id == mesen::REPEATABLE_PROFILE_ID
                && p.conditions_sha256 == mesen::REPEATABLE_CONDITIONS_SHA256)
            && runtime.server_build == runtime.adapter_build,
        "power-on observation requires the repeatable SNES launch and matching adapter"
    );
    ensure!(
        origin != RecordingOrigin::ResetRelease || first == 1,
        "power-on reset must begin at frame 1"
    );
    Ok(())
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Fills {
    power_seed: u32,
    power_draw_start: u32,
    power_draw_vram_end: u32,
    power_draw_cgram_end: u32,
    power_vram_sha256: String,
    power_cgram_raw_sha256: String,
    power_cgram_sha256: String,
}

#[derive(Default)]
pub(super) struct Power {
    from_reset: bool,
    image: Option<Image>,
}

impl Power {
    pub fn start(&mut self, origin: RecordingOrigin) {
        self.from_reset = origin == RecordingOrigin::ResetRelease;
    }

    pub fn check(&mut self, p: &Value, pos: Position, sram: usize) -> Result<()> {
        ensure!(
            pos.epoch == 2
                && p["power_resets"] == 1
                && p["power_host_writes"] == 0
                && pos.host_write_generation == 0
                && p["power_commits"] == pos.commits,
            "power-on history interrupted by reset, host edit or unrecorded PPU write"
        );
        let fills = Fills::deserialize(p).context("missing PPU power-on evidence")?;
        if let Some(image) = &self.image {
            ensure!(image.fills == fills, "PPU power-on evidence changed");
        } else {
            // The reset action completes a startup frame. The CPU and WRAM
            // counters need not start at zero. Every PPU commit must do so.
            ensure!(
                !self.from_reset
                    || (pos.ordinal == 0
                        && pos.commits == 0
                        && pos.samples == 0
                        && pos.alu_begins == Some(0)
                        && pos.alu_ends == Some(0)
                        && pos.alu_reads == Some(0)),
                "power-on reset follows an earlier recording or PPU write"
            );
            self.image = Some(Image::checked(fills, sram)?);
        }
        Ok(())
    }

    pub fn attached(&self) -> Option<&Image> {
        self.image.as_ref().filter(|_| self.from_reset)
    }
}

pub(super) struct Image {
    fills: Fills,
    // Keep the bytes before the CGRAM mask so an example can show both.
    raw: Vec<u8>,
    first_draw_high: bool,
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

impl Image {
    fn checked(fills: Fills, sram: usize) -> Result<Self> {
        // The physical save RAM size was independently verified from the header
        // and the native page map. All four random fills are multiples of 8.
        ensure!(
            sram <= 0x40000 && sram.is_multiple_of(8),
            "invalid power-on SRAM size"
        );
        let start = (sram + 0x10000 + 128 + 0x20000) / 4;
        ensure!(
            fills.power_seed == mesen::REPEATABLE_SEED.parse::<u32>()?
                && fills.power_draw_start as usize == start
                && fills.power_draw_vram_end as usize == start + VRAM / 4
                && fills.power_draw_cgram_end as usize == start + (VRAM + CGRAM) / 4,
            "power-on seed or MT19937 draw interval differs"
        );
        let mut random = Mt19937::new(fills.power_seed);
        for _ in 0..start {
            random.draw();
        }
        // Mesen stores each u64 little-endian. Libraries can combine the two
        // engine calls in either order. Require one order for both entire fills.
        let mut raw = Vec::with_capacity(VRAM + CGRAM);
        for _ in 0..(VRAM + CGRAM) / 4 {
            raw.extend_from_slice(&random.draw().to_le_bytes());
        }
        let low = digest(&raw[..VRAM]) == fills.power_vram_sha256;
        for pair in raw.as_chunks_mut::<8>().0 {
            pair.rotate_left(4);
        }
        let high = digest(&raw[..VRAM]) == fills.power_vram_sha256;
        ensure!(
            low != high,
            "power-on VRAM digest does not select a unique MT19937 order"
        );
        if low {
            for pair in raw.as_chunks_mut::<8>().0 {
                pair.rotate_left(4);
            }
        }
        ensure!(
            digest(&raw[VRAM..]) == fills.power_cgram_raw_sha256,
            "power-on raw CGRAM digest differs"
        );
        let mut masked = raw[VRAM..].to_vec();
        for high in masked.iter_mut().skip(1).step_by(2) {
            *high &= 0x7f;
        }
        ensure!(
            digest(&masked) == fills.power_cgram_sha256,
            "power-on masked CGRAM digest differs"
        );
        Ok(Self {
            fills,
            raw,
            first_draw_high: high,
        })
    }

    /// OAM is the next unmasked fill. Reuse the library word order
    /// established from VRAM, rather than accepting either order again.
    pub fn oam(&self) -> [u8; 544] {
        let mut random = Mt19937::new(self.fills.power_seed);
        for _ in 0..self.fills.power_draw_cgram_end {
            random.draw();
        }
        let mut bytes = [0; 544];
        for pair in bytes.as_chunks_mut::<8>().0 {
            pair[..4].copy_from_slice(&random.draw().to_le_bytes());
            pair[4..].copy_from_slice(&random.draw().to_le_bytes());
            if self.first_draw_high {
                pair.rotate_left(4);
            }
        }
        bytes
    }

    pub fn oam_draw(&self, offset: usize) -> u32 {
        self.fills.power_draw_cgram_end + ((offset as u32 / 4) ^ u32::from(self.first_draw_high))
    }

    // The address spaces are disjoint even where offsets and values coincide.
    pub fn cell(&self, palette: bool, offset: usize) -> Cell {
        let index = if palette { VRAM + offset } else { offset };
        let value = self.raw[index] & mask(index);
        Cell::new(value, Origin::PowerOn(index as u32))
    }

    pub fn describe(&self) -> Value {
        let mut value = json!(self.fills);
        value["first_draw_half"] = json!(if self.first_draw_high { "high" } else { "low" });
        value
    }

    pub fn source(&self, index: u32) -> Value {
        let draw = self.fills.power_draw_start + ((index / 4) ^ u32::from(self.first_draw_high));
        let index = index as usize;
        let (name, offset) = if index < VRAM {
            ("snesVideoRam", index)
        } else {
            ("snesCgRam", index - VRAM)
        };
        json!({"memory_type":name, "byte_offset":offset, "draw_index":draw,
            "byte_in_draw":index % 4, "raw_byte":self.raw[index], "mask":mask(index)})
    }
}

fn mask(index: usize) -> u8 {
    if index >= VRAM && index % 2 == 1 {
        0x7f
    } else {
        0xff
    }
}

// Single-integer std::mt19937 seeding, with the recurrence advanced one
// word at a time. No platform PRNG or serialized host state is imported.
struct Mt19937 {
    words: [u32; 624],
    cursor: usize,
}

impl Mt19937 {
    fn new(seed: u32) -> Self {
        let mut words = [0u32; 624];
        words[0] = seed;
        for i in 1..words.len() {
            let prev = words[i - 1];
            words[i] = (prev ^ (prev >> 30))
                .wrapping_mul(1812433253)
                .wrapping_add(i as u32);
        }
        Self { words, cursor: 0 }
    }

    fn draw(&mut self) -> u32 {
        let i = self.cursor;
        self.cursor = (i + 1) % 624;
        let x = (self.words[i] & 0x8000_0000) | (self.words[self.cursor] & 0x7fff_ffff);
        let mut y = self.words[(i + 397) % 624] ^ (x >> 1);
        if x & 1 != 0 {
            y ^= 0x9908_b0df;
        }
        self.words[i] = y;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }
}
