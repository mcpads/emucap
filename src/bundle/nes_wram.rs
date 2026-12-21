//! Reconstruct the writer of a serviced NROM opcode across the four CPU
//! aliases of the same internal RAM byte. OAM and DMC reads are not fetches.
use super::recording_manifest::RecordingOrigin;
use super::wram_archive::{self, ExamplePage, Position, RamWriterQuery, WramLedger};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

const RAM_MASK: u16 = 0x07ff;
const MAX_MATCHES: usize = 512;

#[derive(Clone, Copy, Serialize)]
struct Fetch {
    ordinal: u64,
    tick: u64,
    pc: u16,
    opcode: u8,
}

#[derive(Clone, Copy, Serialize)]
struct Commit {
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
    owner: Option<Fetch>,
    memory: HashMap<u16, Commit>,
    fetches: u64,
    selected_writes: u64,
    known: u64,
    unknown: u64,
    matches: Vec<Value>,
}

impl Ledger {
    fn row(&mut self, row: &[u8; 32], selected: u16) -> Result<()> {
        let seq = u64::from_le_bytes(row[..8].try_into()?);
        let cpu = u64::from_le_bytes(row[8..16].try_into()?);
        let tick = u64::from_le_bytes(row[16..24].try_into()?);
        let address = u16::from_le_bytes(row[24..26].try_into()?);
        let pc = u16::from_le_bytes(row[26..28].try_into()?);
        let (kind, value, opcode) = (row[28], row[29], row[30]);
        ensure!(
            self.order() == Some(seq) && self.cpu == cpu && tick >= self.tick && row[31] == 0,
            "NES RAM row order, tick or padding differs"
        );
        self.tick = tick;
        let offset = address & RAM_MASK;
        if kind == 0 {
            ensure!(
                pc == address && value == opcode,
                "NES opcode identity differs"
            );
            let fetch = Fetch {
                ordinal: cpu,
                tick,
                pc,
                opcode,
            };
            self.cpu = cpu.checked_add(1).context("NES CPU ordinal overflow")?;
            self.owner = Some(fetch);
            if address >= 0x2000 {
                return Ok(());
            }
            self.fetches += 1;
            let last = self.memory.get(&offset);
            ensure!(
                last.is_none_or(|w| w.value == value),
                "NES opcode differs from last RAM commit"
            );
            if offset == selected {
                if last.is_some() {
                    self.known += 1;
                } else {
                    self.unknown += 1;
                }
                if self.page.include(cpu, self.matches.len() < MAX_MATCHES) {
                    self.matches.push(json!({"fetch":fetch, "last_write":last}));
                }
            }
            return Ok(());
        }
        ensure!(address < 0x2000, "NES commit outside internal RAM");
        let (actor, dispatch) = match kind {
            1 => {
                // A field may begin partway through an instruction. Its PC
                // alone cannot prove an opcode fetch outside this index.
                ensure!(
                    cpu != 0
                        && self.owner.is_none_or(|f| f.ordinal == cpu - 1
                            && f.pc == pc
                            && f.opcode == opcode),
                    "NES RAM writer differs from the preceding fetch"
                );
                ("cpu_instruction", self.owner)
            }
            2 if pc == 0 && opcode == 0 => ("cpu_other", None),
            _ => anyhow::bail!("invalid NES RAM writer"),
        };
        self.writes = self
            .writes
            .checked_add(1)
            .context("NES write ordinal overflow")?;
        self.selected_writes += u64::from(offset == selected);
        self.memory.insert(
            offset,
            Commit {
                sequence: seq,
                tick,
                address,
                value,
                actor,
                dispatch,
            },
        );
        Ok(())
    }
}

impl WramLedger for Ledger {
    const REGION: &'static str = "NES RAM";
    const BLOCK: &'static str = "nes_wram_bus_block";
    const GUARDED: &'static str = "nes_wram_writer_fence";
    const CLOCK: &'static str = "mesen.nes_wram_order";
    const SIZE: usize = 32;
    const FIRST: RecordingOrigin = RecordingOrigin::LaunchFirstInstruction;
    const CHAIN: &'static [u8] = b"emucap-nes-wram-campaign-v1\0";
    const FORMAT: &'static str = "emucap-nes-wram-writer-campaign-1";

    fn system(s: &str) -> bool {
        s == "nes"
    }
    fn page(&mut self) -> &mut ExamplePage {
        &mut self.page
    }
    fn frontier(&self) -> (u64, u64, u64) {
        (self.cpu, self.writes, self.tick)
    }
    fn open(&mut self, pos: Position) {
        self.cpu = pos.cpu;
        self.writes = pos.writes;
        self.tick = pos.master;
    }
    fn rows(&mut self, bytes: &[u8], address: u32) -> Result<()> {
        let selected = u16::try_from(address)? & RAM_MASK;
        for row in bytes.as_chunks::<32>().0 {
            self.row(row, selected)?;
        }
        Ok(())
    }
    fn summary(self, address: u32, first: Position, last: Position) -> Value {
        json!({
            "opening":first,"closing":last,"bus_address":address,"offset":address & u32::from(RAM_MASK),
            "verified_wram_fetches":self.fetches,"writes":self.selected_writes,
            "known":self.known,"unknown":self.unknown,
            "omitted":self.known+self.unknown-self.matches.len() as u64,"matches":self.matches
        })
    }
}

fn check(address: u32) -> Result<()> {
    ensure!(address < 0x2000, "expected an NES internal RAM bus address");
    Ok(())
}

pub fn lookup(path: &Path, digest: &str, query: impl Into<RamWriterQuery>) -> Result<Value> {
    let query = query.into();
    check(query.address)?;
    wram_archive::lookup::<Ledger>(path, digest, query)
}

pub fn lookup_campaign(index: &Path, query: impl Into<RamWriterQuery>) -> Result<Value> {
    let query = query.into();
    check(query.address)?;
    wram_archive::campaign::<Ledger>(index, query)
}

#[cfg(test)]
#[path = "nes_wram_tests.rs"]
mod tests;
