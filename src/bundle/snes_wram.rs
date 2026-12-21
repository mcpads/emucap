//! Resolve a 65816 decoder fetch to the most recent native commit at its physical WRAM byte.
use super::recording_manifest::RecordingOrigin;
use super::wram_archive::{ExamplePage, Position, RamWriterQuery, WramLedger};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

const BLOCK: &str = "snes_wram_bus_block";
pub(super) const FENCE: &str = "snes_wram_bus_fence";
pub(super) const WRITER_FENCE: &str = "snes_wram_writer_fence";
const MAX_EXAMPLES: usize = 512;

pub(super) fn direct_offset(bus: u32) -> Option<u32> {
    if bus > 0xffffff {
        return None;
    }
    match bus >> 16 {
        0x7e | 0x7f => Some(bus - 0x7e0000),
        0..=0x3f | 0x80..=0xbf if bus & 0xffff < 0x2000 => Some(bus & 0x1fff),
        _ => None,
    }
}
pub(super) fn port(bus: u32) -> bool {
    bus <= 0xffffff && (bus >> 16) & 0x40 == 0 && bus & 0xffff == 0x2180
}
#[derive(Clone, Copy, Serialize)]
struct Write {
    sequence: u64,
    master_clock: u64,
    cpu_cycle: u64,
    bus_address: u32,
    value: u8,
    actor: &'static str,
    writer_pc: Option<u32>,
    writer_opcode: Option<u8>,
    dispatch_ordinal: Option<u64>,
    dispatch_in_window: Option<bool>,
    channel: Option<u8>,
}
#[derive(Default)]
struct Ledger {
    page: ExamplePage,
    cpu: u64,
    writes: u64,
    tick: u64,
    cycle: u64,
    last_dispatch: Option<(u32, u8)>,
    bytes: HashMap<u32, Write>,
    fetches: u64,
    attributed: u64,
    unknown: u64,
    matches: Vec<Value>,
}
impl Ledger {
    fn row(&mut self, raw: &[u8; 48], address: u32) -> Result<()> {
        let q = |i| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
        let d = |i| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
        let (seq, next, tick, cycle, bus, offset, pc) =
            (q(0), q(8), q(16), q(24), d(32), d(36), d(40));
        let (actor, value, opcode, channel) = (raw[44], raw[45], raw[46], raw[47]);
        ensure!(
            self.cpu.checked_add(self.writes) == Some(seq)
                && next == self.cpu
                && tick >= self.tick
                && cycle >= self.cycle
                && bus <= 0xffffff,
            "SNES WRAM sequence, CPU frontier or clock differs"
        );
        self.tick = tick;
        self.cycle = cycle;
        if actor == 0 {
            ensure!(
                pc == bus
                    && value == opcode
                    && channel == 255
                    && direct_offset(bus).unwrap_or(u32::MAX) == offset,
                "SNES WRAM decoder fetch mapping or payload differs"
            );
            self.cpu = self.cpu.checked_add(1).context("CPU count overflow")?;
            self.last_dispatch = Some((pc, opcode));
            if offset != u32::MAX {
                self.fetches += 1;
                let last = self.bytes.get(&offset);
                ensure!(
                    last.is_none_or(|w| w.value == opcode),
                    "SNES WRAM fetched opcode differs from the most recent committed byte"
                );
                if bus == address {
                    if last.is_some() {
                        self.attributed += 1
                    } else {
                        self.unknown += 1
                    }
                    if self.page.include(next, self.matches.len() < MAX_EXAMPLES) {
                        self.matches.push(json!({"sequence":seq,"dispatch_ordinal":next,"master_clock":tick,"cpu_cycle":cycle,"bus_address":bus,"wram_offset":offset,"opcode":opcode,"last_write":last}));
                    }
                }
            }
        } else {
            ensure!(
                offset < 0x20000 && (direct_offset(bus) == Some(offset) || port(bus)),
                "invalid committed SNES WRAM bus address or physical offset"
            );
            let name = match actor {
                1 => {
                    ensure!(
                        pc <= 0xffffff
                            && channel == 255
                            && next > 0
                            && self.last_dispatch.is_none_or(|d| d == (pc, opcode)),
                        "SNES WRAM writer differs from actual preceding CPU dispatch"
                    );
                    "cpu_instruction"
                }
                2 if pc == u32::MAX && channel == 255 && opcode == 0 => "cpu_other",
                3 | 4 if pc == u32::MAX && channel <= 7 && opcode == 0 => {
                    if actor == 3 {
                        "dma"
                    } else {
                        "hdma"
                    }
                }
                _ => anyhow::bail!("invalid SNES WRAM committed writer"),
            };
            self.writes = self.writes.checked_add(1).context("write count overflow")?;
            self.bytes.insert(
                offset,
                Write {
                    sequence: seq,
                    master_clock: tick,
                    cpu_cycle: cycle,
                    bus_address: bus,
                    value,
                    actor: name,
                    writer_pc: (actor == 1).then_some(pc),
                    writer_opcode: (actor == 1).then_some(opcode),
                    dispatch_ordinal: if actor == 1 {
                        next.checked_sub(1)
                    } else {
                        None
                    },
                    dispatch_in_window: (actor == 1).then_some(self.last_dispatch.is_some()),
                    channel: (actor >= 3).then_some(channel),
                },
            );
        }
        Ok(())
    }
}
pub fn lookup(path: &Path, digest: &str, query: impl Into<RamWriterQuery>) -> Result<Value> {
    let query = query.into();
    ensure!(
        direct_offset(query.address).is_some(),
        "query requires a direct or mirrored 65816 WRAM execution address"
    );
    super::wram_archive::lookup::<Ledger>(path, digest, query)
}

impl WramLedger for Ledger {
    const REGION: &'static str = "SNES WRAM";
    const BLOCK: &'static str = BLOCK;
    const GUARDED: &'static str = WRITER_FENCE;
    const CLOCK: &'static str = "mesen.snes_wram_order";
    const SIZE: usize = 48;
    const FIRST: RecordingOrigin = RecordingOrigin::ResetRelease;
    const CHAIN: &'static [u8] = b"emucap-snes-wram-campaign-v1\0";
    const FORMAT: &'static str = "emucap-snes-wram-writer-campaign-1";
    fn system(s: &str) -> bool {
        s == "snes"
    }
    fn page(&mut self) -> &mut ExamplePage {
        &mut self.page
    }
    fn frontier(&self) -> (u64, u64, u64) {
        (self.cpu, self.writes, self.tick)
    }
    fn open(&mut self, p: Position) {
        self.cpu = p.cpu;
        self.writes = p.writes;
        self.tick = p.master;
    }
    fn rows(&mut self, data: &[u8], address: u32) -> Result<()> {
        for row in data.as_chunks::<48>().0 {
            self.row(row, address)?;
        }
        Ok(())
    }
    fn summary(self, address: u32, first: Position, last: Position) -> Value {
        json!({
            "opening": first,
            "closing": last,
            "bus_address": address,
            "wram_offset": direct_offset(address),
            "verified_wram_fetches": self.fetches,
            "matches_with_writer": self.attributed,
            "matches_without_observed_writer": self.unknown,
            "omitted_examples": self.attributed + self.unknown - self.matches.len() as u64,
            "matches": self.matches,
        })
    }
}

pub fn lookup_campaign(index: &Path, query: impl Into<RamWriterQuery>) -> Result<Value> {
    let query = query.into();
    ensure!(
        direct_offset(query.address).is_some(),
        "query requires a direct or mirrored 65816 WRAM execution address"
    );
    super::wram_archive::campaign::<Ledger>(index, query)
}
#[cfg(test)]
#[path = "snes_wram_tests.rs"]
mod tests;
