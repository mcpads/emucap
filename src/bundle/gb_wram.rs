//! Track the most recent observed commit to a physical SM83 WRAM byte.
use super::recording_manifest::RecordingOrigin;
use super::wram_archive::{
    campaign, ExamplePage, Position, RamWriterQuery, WramLedger, GB_BLOCK, GB_FENCE,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

#[derive(Clone, Copy, Serialize)]
struct Fetch {
    ordinal: u64,
    tick: u64,
    pc: u16,
    bus_address: u16,
    opcode: u8,
}
#[derive(Clone, Copy, Serialize)]
struct Write {
    sequence: u64,
    tick: u64,
    address: u16,
    value: u8,
    actor: &'static str,
    dispatch: Option<Fetch>,
}
#[derive(Default)]
struct Ledger {
    page: ExamplePage,
    cpu: u64,
    writes: u64,
    tick: u64,
    model: u8,
    owner: Option<Fetch>,
    bytes: HashMap<u16, Write>,
    known: u64,
    unknown: u64,
    fetches: u64,
    matches: Vec<Value>,
}
fn mapped(bus: u16, offset: u16, model: u8) -> bool {
    match bus {
        0xc000..=0xcfff | 0xe000..=0xefff => offset == bus & 0xfff,
        0xd000..=0xdfff | 0xf000..=0xfdff => {
            offset >= 0x1000
                && offset < if model == 1 { 0x8000 } else { 0x2000 }
                && offset & 0xfff == bus & 0xfff
        }
        _ => offset == 0xffff,
    }
}
impl Ledger {
    fn row(&mut self, r: &[u8; 32], address: u32) -> Result<()> {
        let q = |i| u64::from_le_bytes(r[i..i + 8].try_into().unwrap());
        let w = |i| u16::from_le_bytes(r[i..i + 2].try_into().unwrap());
        let (seq, next, tick, requested, bus, offset, kind, value) =
            (q(0), q(8), q(16), w(24), w(26), w(28), r[30], r[31]);
        ensure!(
            self.cpu.checked_add(self.writes) == Some(seq) && next == self.cpu && tick >= self.tick,
            "GB WRAM native sequence, CPU frontier or clock differs"
        );
        ensure!(
            mapped(bus, offset, self.model),
            "GB WRAM physical byte differs from serviced bus"
        );
        self.tick = tick;
        if kind == 0 {
            let fetch = Fetch {
                ordinal: next,
                tick,
                pc: requested,
                bus_address: bus,
                opcode: value,
            };
            self.owner = Some(fetch);
            self.cpu = self.cpu.checked_add(1).context("CPU ordinal overflow")?;
            if offset != 0xffff {
                self.fetches += 1;
                let last = self.bytes.get(&offset);
                ensure!(
                    last.is_none_or(|w| w.value == value),
                    "GB WRAM M1 differs from last committed byte"
                );
                if u32::from(requested) == address {
                    if last.is_some() {
                        self.known += 1
                    } else {
                        self.unknown += 1
                    }
                    if self.page.include(next, self.matches.len() < 512) {
                        self.matches
                            .push(json!({"fetch":fetch,"offset":offset,"last_write":last}));
                    }
                }
            }
        } else {
            ensure!(
                requested == bus && offset != 0xffff && (1..=3).contains(&kind),
                "invalid GB WRAM committed writer"
            );
            self.writes = self
                .writes
                .checked_add(1)
                .context("write ordinal overflow")?;
            let actor = match kind {
                1 => "cpu_instruction",
                2 => "cpu_other",
                _ => "dma",
            };
            self.bytes.insert(
                offset,
                Write {
                    sequence: seq,
                    tick,
                    address: bus,
                    value,
                    actor,
                    dispatch: if kind == 1 { self.owner } else { None },
                },
            );
        }
        Ok(())
    }
}
impl WramLedger for Ledger {
    const REGION: &'static str = "GB WRAM";
    const BLOCK: &'static str = GB_BLOCK;
    const GUARDED: &'static str = GB_FENCE;
    const CLOCK: &'static str = "mesen.gb_wram_order";
    const SIZE: usize = 32;
    const FIRST: RecordingOrigin = RecordingOrigin::LaunchFirstInstruction;
    const CHAIN: &'static [u8] = b"emucap-gb-wram-campaign-v1\0";
    const FORMAT: &'static str = "emucap-gb-wram-writer-campaign-1";
    fn system(s: &str) -> bool {
        matches!(s, "gb" | "gbc")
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
        self.model = p.model.unwrap();
    }
    fn rows(&mut self, data: &[u8], address: u32) -> Result<()> {
        for r in data.as_chunks::<32>().0 {
            self.row(r, address)?;
        }
        Ok(())
    }
    fn summary(self, address: u32, first: Position, last: Position) -> Value {
        json!({"opening":first,"closing":last,"bus_address":address,"known":self.known,"unknown":self.unknown,
               "verified_wram_fetches":self.fetches,"omitted":self.known+self.unknown-self.matches.len() as u64,"matches":self.matches})
    }
}
fn check(address: u32) -> Result<()> {
    ensure!(
        (0xc000..0xfe00).contains(&address),
        "expected SM83 WRAM execution address"
    );
    Ok(())
}
pub fn lookup(path: &Path, digest: &str, query: impl Into<RamWriterQuery>) -> Result<Value> {
    let query = query.into();
    check(query.address)?;
    super::wram_archive::lookup::<Ledger>(path, digest, query)
}
pub fn lookup_campaign(index: &Path, query: impl Into<RamWriterQuery>) -> Result<Value> {
    let query = query.into();
    check(query.address)?;
    campaign::<Ledger>(index, query)
}

#[cfg(test)]
#[path = "gb_wram_tests.rs"]
mod tests;
