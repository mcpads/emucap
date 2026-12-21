//! Attribute ARM and Thumb executions to the commits visible to the pipeline
//! at code-read time. A later store can precede execution of the old opcode.
use super::recording_manifest::RecordingOrigin;
use super::wram_archive::{self, ExamplePage, Position, RamWriterQuery, WramLedger};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::VecDeque, path::Path};

const RAM_SIZE: usize = 256 * 1024;
const SLOTS: usize = 3;
const MAX_EXAMPLES: usize = 128;

fn ewram(address: u32) -> bool {
    address >> 24 == 2
}

fn offset(address: u32) -> usize {
    address as usize & (RAM_SIZE - 1)
}

fn fits(value: u64, width: u8) -> bool {
    matches!(width, 1 | 2 | 4) && value < 1u64 << (8 * width)
}

#[derive(Clone, Copy)]
struct Row {
    sequence: u64,
    cpu: u64,
    tick: u64,
    link: u64,
    address: u32,
    value: u32,
    source: u32,
    kind: u8,
    width: u8,
    aux: u8,
}

impl Row {
    fn parse(data: &[u8; 48]) -> Result<Self> {
        let row = Self {
            sequence: u64::from_le_bytes(data[..8].try_into()?),
            cpu: u64::from_le_bytes(data[8..16].try_into()?),
            tick: u64::from_le_bytes(data[16..24].try_into()?),
            link: u64::from_le_bytes(data[24..32].try_into()?),
            address: u32::from_le_bytes(data[32..36].try_into()?),
            value: u32::from_le_bytes(data[36..40].try_into()?),
            source: u32::from_le_bytes(data[40..44].try_into()?),
            kind: data[44],
            width: data[45],
            aux: data[46],
        };
        ensure!(
            data[47] == 0 && fits(u64::from(row.value), row.width),
            "invalid GBA row width, value or padding"
        );
        Ok(row)
    }

    fn code(self) -> Result<()> {
        ensure!(
            self.source == 0 && self.aux == 0 && self.width != 1 && self.address & 1 == 0,
            "invalid GBA code read or dispatch"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Serialize)]
struct Dispatch {
    ordinal: u64,
    tick: u64,
    pc: u32,
    opcode: u32,
    width: u8,
}

#[derive(Clone, Copy, Serialize)]
struct Dma {
    channel: u8,
    source_tick: u64,
    source_kind: &'static str,
    source: Option<u32>,
}

#[derive(Clone, Copy, Serialize)]
struct Commit {
    index: u64,
    sequence: u64,
    tick: u64,
    address: u32,
    width: u8,
    value: u32,
    actor: &'static str,
    dispatch: Option<Dispatch>,
    #[serde(flatten)]
    dma: Option<Dma>,
}

#[derive(Clone, Copy, Serialize)]
struct Byte {
    offset: usize,
    value: u8,
    writer: Option<Commit>,
}

#[derive(Serialize)]
struct Service {
    tag: u64,
    next_cpu: u64,
    index: u64,
    sequence: u64,
    tick: u64,
    address: u32,
    width: u8,
    opcode: u32,
    bytes: Vec<Byte>,
}

#[derive(Default)]
struct Ledger {
    page: ExamplePage,
    cpu: u64,
    tick: u64,
    writes: u64,
    services: u64,
    start: Option<Position>,
    last_executed_tag: u64,
    owner: Option<Dispatch>,
    // Validate all observed code reads. Only the selected word needs full
    // commit provenance, and only three prefetched opcodes can still execute.
    memory: Vec<Option<u8>>,
    writers: [Option<Commit>; 4],
    pipeline: VecDeque<Service>,
    verified: u64,
    index: u64,
    cpu_writes: u64,
    dma_writes: u64,
    reads: u64,
    executed: u64,
    inherited: u64,
    known_bytes: u64,
    unknown_bytes: u64,
    examples: Vec<Value>,
}

impl Ledger {
    fn commit(&mut self, row: Row, selected: bool) -> Result<()> {
        let width = usize::from(row.width);
        let addr = offset(row.address);
        ensure!(
            ewram(row.address) && addr.is_multiple_of(width),
            "invalid GBA EWRAM committed span"
        );
        let (actor, dispatch, dma) = match row.kind {
            1 => {
                ensure!(
                    self.cpu > 0
                        && row.source & 1 == 0
                        && matches!(row.aux, 2 | 4)
                        && fits(row.link, row.aux)
                        && self.owner.is_none_or(|op| op.ordinal == self.cpu - 1
                            && op.pc == row.source
                            && u64::from(op.opcode) == row.link
                            && op.width == row.aux),
                    "GBA EWRAM writer differs from the preceding dispatch"
                );
                ("cpu_instruction", self.owner, None)
            }
            2 if row.link == 0 && row.source == 0 && row.aux == 0 => ("cpu_other", None, None),
            3 => {
                ensure!(
                    row.aux <= 3 && width != 1 && row.link <= row.tick && row.source >= 0x0200_0000,
                    "invalid GBA DMA source, tick, width or channel"
                );
                let source = (row.source != u32::MAX).then_some(row.source);
                let dma = Dma {
                    channel: row.aux,
                    source_tick: row.link,
                    source,
                    source_kind: if source.is_some() {
                        "memory_read"
                    } else {
                        "retained_latch"
                    },
                };
                ("dma", None, Some(dma))
            }
            _ => anyhow::bail!("invalid GBA EWRAM writer"),
        };
        self.writes = self
            .writes
            .checked_add(1)
            .context("GBA write ordinal overflow")?;
        for (slot, byte) in self.memory[addr..addr + width]
            .iter_mut()
            .zip(row.value.to_le_bytes())
        {
            *slot = Some(byte);
        }
        if selected {
            if dma.is_some() {
                self.dma_writes += 1;
            } else {
                self.cpu_writes += 1;
            }
            let writer = Commit {
                index: self.index,
                sequence: row.sequence,
                tick: row.tick,
                address: row.address,
                width: row.width,
                value: row.value,
                actor,
                dispatch,
                dma,
            };
            let lane = addr & 3;
            self.writers[lane..lane + width].fill(Some(writer));
        }
        Ok(())
    }

    fn service(&mut self, row: Row, selected: bool) -> Result<()> {
        row.code()?;
        self.services = self
            .services
            .checked_add(1)
            .context("GBA service tag overflow")?;
        ensure!(
            ewram(row.address) && row.link == self.services,
            "GBA EWRAM service tag or address differs"
        );
        let width = usize::from(row.width);
        // Mesen's instruction reads use NoRotate. Keep the requested PC, but
        // validate each serviced byte at the naturally aligned bus address.
        let addr = offset(row.address) & !(width - 1);
        let mut bytes = Vec::new();
        for (j, value) in row.value.to_le_bytes().into_iter().take(width).enumerate() {
            let offset = addr + j;
            ensure!(
                self.memory[offset].is_none_or(|v| v == value),
                "serviced GBA EWRAM byte differs from last commit"
            );
            if selected {
                bytes.push(Byte {
                    offset,
                    value,
                    writer: self.writers[offset & 3],
                });
            }
        }
        self.reads += u64::from(selected);
        if self.pipeline.len() == SLOTS {
            self.pipeline.pop_front();
        }
        self.pipeline.push_back(Service {
            tag: self.services,
            next_cpu: row.cpu,
            index: self.index,
            sequence: row.sequence,
            tick: row.tick,
            address: row.address,
            width: row.width,
            opcode: row.value,
            bytes,
        });
        Ok(())
    }

    fn execution(&mut self, row: Row, selected: bool) -> Result<()> {
        row.code()?;
        self.owner = Some(Dispatch {
            ordinal: row.cpu,
            tick: row.tick,
            pc: row.address,
            opcode: row.value,
            width: row.width,
        });
        self.cpu = self
            .cpu
            .checked_add(1)
            .context("GBA CPU ordinal overflow")?;
        if !ewram(row.address) {
            ensure!(row.link == 0, "non-EWRAM dispatch has a RAM service tag");
            return Ok(());
        }
        self.verified += 1;
        let start = self.start.context("missing GBA EWRAM opening")?;
        let tag = row.link;
        let prior_services = start.services.context("missing GBA service counter")?;
        ensure!(
            tag <= self.services
                && self.services - tag < SLOTS as u64
                && (tag > self.last_executed_tag
                    || (tag == 0 && self.last_executed_tag == 0 && row.cpu < SLOTS as u64)),
            "GBA EWRAM service tag is stale, repeated or in the future"
        );
        self.last_executed_tag = tag;
        let service = if tag <= prior_services {
            ensure!(
                row.cpu - start.cpu < SLOTS as u64,
                "inherited GBA pipeline slot expired"
            );
            None
        } else {
            let read = self
                .pipeline
                .iter()
                .find(|r| r.tag == tag)
                .context("missing GBA EWRAM service")?;
            ensure!(
                row.cpu - read.next_cpu < SLOTS as u64,
                "GBA pipeline slot expired before execution"
            );
            ensure!(
                read.address == row.address && read.width == row.width && read.opcode == row.value,
                "GBA execute slot differs from serviced code"
            );
            Some(read)
        };
        if selected {
            self.executed += 1;
            self.inherited += u64::from(service.is_none());
            let known =
                service.map_or(0, |s| s.bytes.iter().filter(|b| b.writer.is_some()).count()) as u64;
            self.known_bytes += known;
            self.unknown_bytes += u64::from(row.width) - known;
            if self
                .page
                .include(row.cpu, self.examples.len() < MAX_EXAMPLES)
            {
                self.examples.push(json!({
                    "ordinal":row.cpu,"sequence":row.sequence,"tick":row.tick,
                    "address":row.address,"width":row.width,"opcode":row.value,
                    "service":service,"fetched_before_interval":service.is_none(),
                }));
            }
        }
        Ok(())
    }

    fn row(&mut self, bytes: &[u8; 48], word: usize) -> Result<()> {
        let row = Row::parse(bytes)?;
        ensure!(
            self.order() == Some(row.sequence) && self.cpu == row.cpu && row.tick >= self.tick,
            "GBA EWRAM native row order or tick differs"
        );
        self.tick = row.tick;
        let selected = ewram(row.address) && offset(row.address) & !3 == word;
        self.index += u64::from(selected);
        match row.kind {
            0 => self.execution(row, selected),
            4 => self.service(row, selected),
            _ => self.commit(row, selected),
        }
    }
}

impl WramLedger for Ledger {
    const REGION: &'static str = "GBA EWRAM";
    const BLOCK: &'static str = "gba_ewram_bus_block";
    const GUARDED: &'static str = "gba_ewram_writer_fence";
    const CLOCK: &'static str = "mesen.gba_ewram_order";
    const SIZE: usize = 48;
    const MAX_ROWS: u64 = 400_000;
    const FIRST: RecordingOrigin = RecordingOrigin::LaunchFirstInstruction;
    const CHAIN: &'static [u8] = b"emucap-gba-ewram-campaign-v1\0";
    const FORMAT: &'static str = "emucap-gba-ewram-writer-campaign-1";
    fn system(system: &str) -> bool {
        system == "gba"
    }
    fn page(&mut self) -> &mut ExamplePage {
        &mut self.page
    }
    fn frontier(&self) -> (u64, u64, u64) {
        (self.cpu, self.writes, self.tick)
    }
    fn services(&self) -> Option<u64> {
        Some(self.services)
    }
    fn open(&mut self, pos: Position) {
        if self.start.is_none() {
            self.start = Some(pos);
            self.memory.resize(RAM_SIZE, None);
        }
        self.cpu = pos.cpu;
        self.writes = pos.writes;
        self.tick = pos.master;
        self.services = pos.services.expect("required GBA fence field");
    }
    fn rows(&mut self, data: &[u8], address: u32) -> Result<()> {
        for row in data.as_chunks::<48>().0 {
            self.row(row, offset(address))?;
        }
        Ok(())
    }
    fn summary(self, address: u32, first: Position, last: Position) -> Value {
        json!({
            "opening":first,"closing":last,"bus_address":address,"offset":offset(address),
            "verified_ewram_executions":self.verified,
            "cpu_writes":self.cpu_writes,"dma_writes":self.dma_writes,"services":self.reads,
            "execution_count":self.executed,"fetched_before_interval":self.inherited,
            "known_bytes":self.known_bytes,"unknown_bytes":self.unknown_bytes,
            "omitted":self.executed-self.examples.len() as u64,"executions":self.examples
        })
    }
}

fn check(address: u32) -> Result<()> {
    ensure!(
        ewram(address) && address & 3 == 0,
        "expected an aligned GBA EWRAM word address"
    );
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
#[path = "gba_ewram_tests.rs"]
mod tests;
