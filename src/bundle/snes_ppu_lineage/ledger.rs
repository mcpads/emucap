use super::report::{Query, Reader, Report};
pub(super) use super::row::{Kind, Row};
use super::{
    alu::{self, History, Proof},
    initial::InitialPpu,
    observes_alu, observes_indexed_alu, observes_power, output, pixels, power, sram, Position,
    IMMEDIATE_BLOCK, SRAM_BLOCK,
};
use crate::bundle::snes_wram::{direct_offset, port};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    PpuBeforeWindow,
    WramBeforeWindow,
    SramBeforeWindow,
    LatchBeforeWindow,
    OtherRead,
    UntrackedWriter,
    // The CPU produced a constant. This has no cartridge data offset.
    StoreZero,
    NoAdjacentLoad,
    UntrackedDmaSource,
}

impl std::str::FromStr for Gap {
    type Err = serde_json::Error;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        // Accept the same names that are used as unresolved_byte_reads keys.
        Self::deserialize(serde::de::value::StrDeserializer::new(name))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Origin {
    Direct(u32),
    PowerOn(u32),  // Index into the checked VRAM + CGRAM boot image.
    Computed(u32), // Index into the live proof arena, never a cartridge offset.
    Unknown(Gap),
}

// Arena links go strictly backwards. Replaying a long overlapping block move
// therefore needs neither recursion nor a copy of its entire history per byte.
#[derive(Clone, Copy, Debug)]
pub(super) struct Cell {
    pub value: u8,
    pub step: Option<u32>,
    pub first: Option<u32>,
    pub length: u64,
    pub root: Origin,
    pub copies: u32,
    pub sram_copies: u32,
}

impl Cell {
    fn unknown(value: u8, gap: Gap) -> Self {
        Self::new(value, Origin::Unknown(gap))
    }

    pub(super) fn new(value: u8, root: Origin) -> Self {
        Self {
            value,
            root,
            step: None,
            first: None,
            length: 0,
            copies: 0,
            sram_copies: 0,
        }
    }
}

pub(super) const TAIL: usize = 23;

pub(super) struct Step {
    pub row: Row,
    pub prior: Option<u32>,
}

pub(super) struct Ledger<'a> {
    block: &'static str,
    rom: &'a [u8],
    wram: Vec<Option<Cell>>,
    sram_map: Option<sram::Map>,
    sram: Vec<Option<Cell>>,
    vram: Vec<Option<Cell>>,
    cgram: Vec<Option<Cell>>,
    latch: Option<Cell>,
    loads: [Option<(Row, Cell)>; 3],
    low_width_change: bool,
    dma: Option<(Row, Cell)>,
    last_cpu: Option<Row>,
    first_cpu: Option<u64>,
    seen: Vec<u8>,
    steps: Vec<Step>,
    alu: alu::State,
    proofs: Vec<Proof>,
    pub initial: InitialPpu,
    pub power: power::Power,
    pub pixels: Option<Box<pixels::Replay>>,
    report: Report,
}

impl<'a> Ledger<'a> {
    pub fn new(rom: &'a [u8], query: Query, block: &'static str) -> Self {
        Self {
            block,
            rom,
            wram: vec![None; 0x20000],
            sram_map: None,
            sram: Vec::new(),
            vram: vec![None; 0x10000],
            cgram: vec![None; 512],
            latch: None,
            loads: [None; 3],
            low_width_change: false,
            dma: None,
            last_cpu: None,
            first_cpu: None,
            seen: vec![0; 0x8000 + 256],
            steps: Vec::new(),
            alu: alu::State::default(),
            proofs: Vec::new(),
            initial: InitialPpu::default(),
            power: power::Power::default(),
            pixels: output(block).map(|_| Box::new(pixels::Replay::new(&query, block))),
            report: Report::new(
                query,
                matches!(block, IMMEDIATE_BLOCK | SRAM_BLOCK) || observes_alu(block),
                block == SRAM_BLOCK || observes_alu(block),
                observes_alu(block),
            ),
        }
    }

    pub fn check_fence(&mut self, payload: &Value, pos: Position) -> Result<()> {
        let extended = self.block == SRAM_BLOCK || observes_alu(self.block);
        let arithmetic = observes_alu(self.block);
        ensure!(
            [pos.alu_reads, pos.alu_begins, pos.alu_ends]
                .iter()
                .all(|v| v.is_some() == arithmetic),
            "arithmetic counter profile differs"
        );
        if arithmetic {
            self.alu.advance(pos.cpu)?;
        }
        ensure!(
            pos.sram_reads.is_some() == extended && pos.sram_writes.is_some() == extended,
            "SRAM counter profile differs"
        );
        if extended {
            if let Some(map) = &self.sram_map {
                map.verify(payload)?;
            } else {
                let map = sram::Map::checked(self.rom, payload)?;
                self.sram.resize(map.size, None);
                self.sram_map = Some(map);
            }
            if observes_power(self.block) {
                self.power.check(payload, pos, self.sram.len())?;
                if let Some(display) = self.pixels.as_mut().and_then(|p| p.display.as_mut()) {
                    display.check_power(
                        payload,
                        self.power
                            .attached()
                            .context("missing display power history")?,
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn memory(&self, name: &str) -> Option<&[Option<Cell>]> {
        match name {
            "snesWorkRam" => Some(&self.wram),
            "snesSaveRam" if self.sram_map.is_some() => Some(&self.sram),
            "snesVideoRam" => Some(&self.vram),
            "snesCgRam" => Some(&self.cgram),
            _ => None,
        }
    }

    pub fn remember_initial(&mut self, name: &str, offset: usize, data: &[u8]) -> Result<()> {
        match name {
            "snesVideoRam" => self.initial.remember(false, &self.vram, offset, data),
            "snesCgRam" => self.initial.remember(true, &self.cgram, offset, data),
            _ => Ok(()),
        }
    }

    pub fn start_frame(&mut self, cpu: u64) {
        self.first_cpu.get_or_insert(cpu);
        self.seen.fill(0);
    }

    fn step(&mut self, row: Row, mut cell: Cell) -> Cell {
        let id = self.steps.len() as u32; // bounded by twice the recording's native row count
        self.steps.push(Step {
            row,
            prior: cell.step,
        });
        cell.first.get_or_insert(id);
        cell.length += 1;
        cell.step = Some(id);
        cell
    }

    fn retained(&mut self, mut visit: impl FnMut(&mut Cell)) {
        for cell in self
            .wram
            .iter_mut()
            .chain(&mut self.sram)
            .chain(&mut self.vram)
            .chain(&mut self.cgram)
            .chain(std::iter::once(&mut self.latch))
            .flatten()
        {
            visit(cell);
        }
        for (_, cell) in self
            .loads
            .iter_mut()
            .chain(std::iter::once(&mut self.dma))
            .flatten()
        {
            visit(cell);
        }
        if let Some(display) = self.pixels.as_mut().and_then(|p| p.display.as_mut()) {
            display.retained(&mut visit);
        }
        self.alu.retained(&mut visit);
        self.report.visit_examples(visit);
    }

    // Drop dead history at a window seam. Each byte retains the source and the
    // displayed tail, with exact path length, regardless of campaign duration.
    pub fn compact(&mut self) {
        let mut steps = std::mem::take(&mut self.steps);
        let proofs = std::mem::take(&mut self.proofs);
        let mut proof_links = vec![u32::MAX; proofs.len()];
        let mut live = Vec::new();
        let mut links = vec![0_u32; steps.len()];
        self.retained(|cell| {
            if let Origin::Computed(id) = &mut cell.root {
                let link = &mut proof_links[*id as usize];
                if *link == u32::MAX {
                    *link = live.len() as u32;
                    live.push(proofs[*id as usize]);
                }
                *id = *link;
            }
            let mut id = cell.step;
            for depth in (1..=TAIL as u32).rev() {
                let Some(i) = id.map(|n| n as usize) else {
                    break;
                };
                if links[i] >= depth {
                    break;
                }
                links[i] = depth;
                id = steps[i].prior;
            }
            if let Some(first) = cell.first {
                let mark = &mut links[first as usize];
                *mark = (*mark).max(1);
            }
        });
        // A calculation holds one representative service for each distinct
        // PRG input. These steps can outlive all copies of the input byte.
        for proof in &mut live {
            proof.services(|id| {
                let mark = &mut links[*id as usize];
                *mark = (*mark).max(1);
            });
        }
        let mut next = 0;
        for mark in &mut links {
            if *mark != 0 {
                next += 1;
                *mark = next;
            }
        }
        let remap = |id: u32| links[id as usize].checked_sub(1);
        let mut index = 0;
        steps.retain_mut(|step| {
            let keep = links[index] != 0;
            index += 1;
            if keep {
                step.prior = step.prior.and_then(remap);
            }
            keep
        });
        self.retained(|cell| {
            cell.step = cell.step.and_then(remap);
            cell.first = cell.first.and_then(remap);
        });
        for proof in &mut live {
            proof.services(|id| *id = remap(*id).unwrap());
        }
        self.steps = steps;
        self.proofs = live;
    }

    fn check_actor(&mut self, row: Row) -> Result<()> {
        if row.kind == Kind::PreserveA {
            ensure!(
                row.actor == 0 && row.owner == row.bus && row.offset == u32::MAX,
                "invalid accumulator-preserving dispatch"
            );
        }
        if row.dma() {
            ensure!(row.opcode == 0, "DMA row has a CPU opcode");
            return Ok(());
        }
        if row.actor == 0x7f {
            ensure!(
                !row.is_source() && row.owner == u32::MAX && row.opcode == 0,
                "invalid non-instruction commit"
            );
            return Ok(());
        }
        ensure!(
            row.cpu > 0 && row.owner <= 0xffffff && row.actor <= 3,
            "invalid CPU owner or byte lane"
        );
        if row.block_move() {
            ensure!(row.actor == 1, "block move requires a single byte");
        } else if row.is_source() {
            ensure!(
                row.load() && row.actor > 0,
                "CPU source lacks an LDA or PLA lane"
            );
        } else {
            ensure!(
                !row.load() && row.store() == (row.actor > 0),
                "CPU commit opcode and lane disagree"
            );
        }
        let prior = self.last_cpu.filter(|p| p.cpu == row.cpu);
        if let Some(p) = prior {
            ensure!(
                p.owner == row.owner && p.opcode == row.opcode && row.kind != Kind::PreserveA,
                "CPU dispatch owner differs"
            );
            ensure!(
                if row.opcode == 0x8b {
                    // PHB preserves A and writes the data bank to one stack byte.
                    p.kind == Kind::PreserveA && row.actor == 0 && row.bus <= 0xffff
                } else if p.kind == Kind::PreserveA {
                    false
                } else if row.block_move() {
                    p.is_source() && !row.is_source()
                } else if row.opcode == 0x48 {
                    // PushWord decrements SP after each byte. A legacy PHA
                    // has unclassified commits for both lanes.
                    (p.actor == 0 && row.actor == 0)
                        || (p.actor == 3
                            && row.actor == 2
                            && row.bus == (p.bus.wrapping_sub(1) & 0xffff))
                } else {
                    row.actor == 0 || (p.actor == 2 && row.actor == 3)
                },
                "duplicate or reordered CPU byte lane"
            );
        }
        if row.is_source() && row.actor == 3 && Some(row.cpu) != self.first_cpu {
            let low = prior.context("high load byte lacks a preceding low byte")?;
            ensure!(
                if row.opcode == 0xa9 {
                    row.bus == (low.bus & 0xff0000) | ((low.bus + 1) & 0xffff)
                } else {
                    row.bus == (low.bus + 1) & 0xffffff
                        || (low.bus & 0xffff == 0xffff && row.bus == 0)
                },
                "discontinuous load byte addresses"
            );
        }
        self.last_cpu = Some(row);
        Ok(())
    }

    fn read_cell(&mut self, row: Row) -> Result<Cell> {
        let value = u8::try_from(row.value)?;
        let offset = row.offset as usize;
        let cell = match row.kind {
            Kind::Rom | Kind::AluRom => {
                ensure!(
                    direct_offset(row.bus).is_none()
                        && (row.bus & 0x400000 != 0 || row.bus & 0x8000 != 0)
                        && (row.bus & 0x7fff) == (row.offset & 0x7fff)
                        && self.rom.get(offset) == Some(&value),
                    "ROM source mapping or byte differs from the pinned cartridge"
                );
                if !row.operand() {
                    self.report.rom_reads += 1;
                }
                if row.opcode == 0xa9 {
                    self.report.prg_operand_reads += 1;
                }
                Cell::new(value, Origin::Direct(row.offset))
            }
            Kind::Sram | Kind::AluSram => {
                if !row.operand() {
                    self.report.sram_reads += 1;
                }
                let cell =
                    *self.sram[offset].get_or_insert(Cell::unknown(value, Gap::SramBeforeWindow));
                ensure!(
                    cell.value == value,
                    "SRAM read differs from the latest physical byte"
                );
                cell
            }
            Kind::Wram | Kind::AluWram => {
                ensure!(
                    row.wram_mapping() && !(row.dma() && port(row.bus)),
                    "invalid WRAM source mapping"
                );
                if !row.operand() {
                    self.report.wram_reads += 1;
                }
                let cell =
                    *self.wram[offset].get_or_insert(Cell::unknown(value, Gap::WramBeforeWindow));
                ensure!(
                    cell.value == value,
                    "WRAM read differs from the latest physical byte"
                );
                cell
            }
            _ => {
                ensure!(
                    row.offset == u32::MAX && direct_offset(row.bus).is_none(),
                    "unmapped source claims physical memory"
                );
                Cell::unknown(value, Gap::OtherRead)
            }
        };
        Ok(cell)
    }

    fn source(&mut self, row: Row) -> Result<()> {
        let cell = self.read_cell(row)?;
        let cell = self.step(row, cell);
        if row.dma() {
            ensure!(
                matches!(row.owner, 0x2118 | 0x2119 | 0x2122 | 0x2180),
                "invalid DMA target port"
            );
            ensure!(
                row.owner != 0x2180 || row.kind != Kind::Wram,
                "invalid WRAM-to-WRAM DMA"
            );
            // A blocked VRAM write has no commit. A later transfer supersedes it.
            self.dma = Some((row, cell));
        } else {
            if observes_alu(self.block) && row.load() && self.inside(row) {
                self.alu.load(row, cell)?;
            }
            self.low_width_change = false;
            self.loads[usize::from(row.actor - 1)] = Some((row, cell));
        }
        Ok(())
    }

    // The native marker records A before an accumulator-preserving dispatch. A matching
    // register value alone never repairs a gap in the dispatch sequence.
    fn preserve_a(&mut self, row: Row) -> Result<()> {
        self.report.accumulator_dispatches += 1;
        for index in 0..self.loads.len() {
            let Some((prior, cell)) = self.loads[index] else {
                continue;
            };
            if !prior.carries_to(row.cpu) {
                continue;
            }
            // Lane 1 is a narrow load of A.low. Lanes 2 and 3 are the two
            // bytes of a wide load. An unobserved B register stays unknown.
            let expected = row.value.to_le_bytes()[usize::from(index == 2)];
            ensure!(
                cell.value == expected,
                "accumulator byte differs from its producer"
            );
            // The native store lane establishes the actual final width.
            // A widening needs REP and a narrowing SEP. RTI can restore either width.
            self.low_width_change |=
                matches!((index, row.opcode), (0, 0xc2) | (1, 0xe2) | (0 | 1, 0x40));
            self.loads[index] = Some((row, self.step(row, cell)));
        }
        Ok(())
    }

    fn writer(&mut self, row: Row, value: u8) -> Result<Cell> {
        let mut source = if row.dma() {
            if row.kind == Kind::SramWrite || (row.kind == Kind::WramWrite && !port(row.bus)) {
                ensure!(
                    row.owner == 0,
                    "reverse DMA cannot reference a forward read"
                );
                return Ok(Cell::unknown(value, Gap::UntrackedDmaSource));
            }
            let (read, cell) = self.dma.take().context("DMA commit lacks a source")?;
            ensure!(
                read.ordinal == row.owner
                    && read.actor == row.actor
                    && read.owner == row.bus
                    && read.cpu == row.cpu
                    && read.master < row.master,
                "DMA source ordinal, channel, dispatch, time or port differs"
            );
            cell
        } else if row.actor == 0 && matches!(row.opcode, 0x64 | 0x74 | 0x9c | 0x9e) {
            // STZ supplies zero for each committed lane. For the second
            // CGDATA write only the incoming high byte belongs to STZ.
            ensure!(value == 0, "STZ committed a nonzero byte");
            return Ok(Cell::unknown(0, Gap::StoreZero));
        } else if row.actor == 0 || row.actor == 0x7f {
            return Ok(Cell::unknown(value, Gap::UntrackedWriter));
        } else {
            let load = self.loads[usize::from(row.actor - 1)];
            if row.block_move() {
                let Some((read, cell)) = load.filter(|(r, _)| {
                    r.cpu == row.cpu && r.opcode == row.opcode && r.owner == row.owner
                }) else {
                    ensure!(
                        Some(row.cpu) == self.first_cpu,
                        "block move lacks its own source read"
                    );
                    return Ok(Cell::unknown(value, Gap::NoAdjacentLoad));
                };
                ensure!(read.actor == 1, "invalid block move lane");
                cell
            } else if let Some((_, cell)) = load.filter(|(r, _)| r.carries_to(row.cpu)) {
                cell
            } else if row.actor <= 2 && self.low_width_change {
                // A narrow and a wide access may share only the low byte,
                // and only through an observed accumulator-preserving chain.
                let other_low = self.loads[usize::from(2 - row.actor)];
                let Some((_, cell)) =
                    other_low.filter(|(r, _)| r.kind == Kind::PreserveA && r.carries_to(row.cpu))
                else {
                    return Ok(Cell::unknown(value, Gap::NoAdjacentLoad));
                };
                cell
            } else {
                return Ok(Cell::unknown(value, Gap::NoAdjacentLoad));
            }
        };
        // CGDATA masks the high bit before its 15-bit word becomes visible.
        if row.kind == Kind::CgramWrite {
            source.value &= 0x7f;
        }
        ensure!(
            source.value == value,
            "committed byte differs from its transfer source"
        );
        Ok(source)
    }

    fn commit(&mut self, row: Row) -> Result<()> {
        let offset = row.offset as usize;
        let value = if row.kind == Kind::CgramWrite {
            ensure!(row.value <= 0x7fff, "CGRAM word exceeds 15 bits");
            (row.value >> 8) as u8
        } else {
            u8::try_from(row.value)?
        };
        let mut cell = self.writer(row, value)?;
        if self.alu_dispatch(row) && self.inside(row) && !row.dma() && row.actor != 0x7f {
            if let Some(mut from_register) = self.alu.writer(row, value)? {
                if matches!(cell.root, Origin::Unknown(_)) {
                    from_register.value = value;
                    cell = from_register;
                }
            }
        }
        let mut cell = self.step(row, cell);
        match row.kind {
            Kind::SramWrite => {
                cell.sram_copies += 1;
                if let Some(display) = self.pixels.as_mut().and_then(|p| p.display.as_mut()) {
                    display.before_write(row, self.sram[offset]);
                }
                self.sram[offset] = Some(cell);
                self.report.sram_commits += 1;
            }
            Kind::WramWrite => {
                ensure!(row.wram_mapping(), "invalid WRAM commit mapping");
                cell.copies += 1;
                if let Some(display) = self.pixels.as_mut().and_then(|p| p.display.as_mut()) {
                    display.before_write(row, self.wram[offset]);
                }
                self.wram[offset] = Some(cell);
                self.report.wram_commits += 1;
            }
            Kind::VramWrite => {
                ensure!(
                    offset < 0x10000 && row.bus == 0x2118 + (row.offset & 1),
                    "invalid VRAM commit address or port"
                );
                self.vram[offset] = Some(cell);
                // A write to one Mode 7 lane leaves the other lane's version live.
                let untouched = if offset.is_multiple_of(2) {
                    Reader::Mode7Chr
                } else {
                    Reader::Mode7Map
                };
                self.seen[offset / 2] &= 1 << untouched as u8;
                self.report.vram_commits += 1;
            }
            Kind::CgramLatch => {
                ensure!(
                    row.bus == 0x2122 && row.offset == u32::MAX,
                    "invalid CGDATA latch"
                );
                self.latch = Some(cell);
            }
            Kind::CgramWrite => {
                ensure!(
                    row.bus == 0x2122 && offset < 512 && offset.is_multiple_of(2),
                    "invalid CGRAM commit"
                );
                let low = self
                    .latch
                    .unwrap_or(Cell::unknown(row.value as u8, Gap::LatchBeforeWindow));
                ensure!(
                    low.value == row.value as u8,
                    "CGRAM low byte differs from CGDATA latch"
                );
                let low = self.step(row, low);
                self.cgram[offset] = Some(low);
                self.cgram[offset + 1] = Some(cell);
                self.seen[0x8000 + offset / 2] = 0;
                self.report.cgram_commits += 1;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn consume(&mut self, row: Row, reader: Reader) -> Result<()> {
        let layer = (row.bus >> 16) & 15;
        let target = row.bus >> 20;
        ensure!(
            row.actor == 0
                && row.owner > 0
                && reader.valid_offset(row.offset)
                && (row.bus & 0xffff) <= 312
                && match reader {
                    Reader::Palette => layer <= 5 && target <= 2,
                    Reader::ObjChr => layer == 4 && target == 0 && row.opcode == 0,
                    Reader::BgChr | Reader::BgMap => layer <= 3 && target == 0 && row.opcode == 0,
                    Reader::Mode7Map | Reader::Mode7Chr =>
                        layer <= 1 && target == 0 && row.value <= 255,
                    Reader::BgHOffset | Reader::BgVOffset =>
                        layer == 2 && target == 0 && row.opcode == 0,
                },
            "invalid renderer read coordinates, offset or multiplicity"
        );
        let (memory, base) = if reader == Reader::Palette {
            (&mut self.cgram, 0x8000)
        } else {
            (&mut self.vram, 0)
        };
        let at = row.offset as usize;
        ensure!(at < memory.len(), "renderer read outside physical memory");
        let seen = &mut self.seen[base + at / 2];
        let mask = 1 << reader as u8;
        ensure!(
            *seen & mask == 0,
            "duplicate first use of the same renderer version"
        );
        *seen |= mask;
        let image = self.power.attached();
        let get = |slot: &mut Option<Cell>, offset, value| -> Result<Cell> {
            let byte = *slot.get_or_insert_with(|| {
                image.map_or_else(
                    || Cell::unknown(value, Gap::PpuBeforeWindow),
                    |boot| boot.cell(reader == Reader::Palette, offset),
                )
            });
            ensure!(
                byte.value == value,
                "renderer read differs from the latest physical byte"
            );
            Ok(byte)
        };
        let low = get(&mut memory[at], at, row.value as u8)?;
        let word;
        let bytes = if reader.byte() {
            std::slice::from_ref(&low)
        } else {
            word = [
                low,
                get(&mut memory[at + 1], at + 1, (row.value >> 8) as u8)?,
            ];
            &word[..]
        };
        self.initial.check(reader, row, bytes)?;
        if let Some(pixels) = &mut self.pixels {
            pixels.sample(row, reader, bytes, &self.proofs);
        }
        self.report
            .consume(row, reader, bytes, &self.steps, &self.proofs);
        Ok(())
    }

    // Copy-only profiles keep their original path. The additional register
    // history is used only where a legacy load/store link was unavailable.
    fn register_steps(&mut self, row: Row) {
        for i in 0..2 {
            if let Some(cell) = self.alu.register(row, i) {
                let next = self.step(row, cell);
                self.alu.set_register(i, next);
            }
        }
    }

    // An older block can contain a physical INC abs,X write without
    // corresponding arithmetic evidence. It must stay unclassified.
    fn alu_dispatch(&self, row: Row) -> bool {
        observes_alu(self.block) && (observes_indexed_alu(self.block) || !row.indexed_alu())
    }

    // A recording can open during an instruction. Its remaining rows may
    // establish physical bytes, but its unobserved inputs establish no ALU proof.
    fn inside(&self, row: Row) -> bool {
        Some(row.cpu) != self.first_cpu
    }

    pub fn observe(&mut self, row: Row) -> Result<()> {
        if let Some(pixels) = &mut self.pixels {
            pixels.observe(row);
        }
        if observes_alu(self.block) {
            self.alu.advance(row.cpu)?;
        }
        if let Kind::Use(reader) = row.kind {
            return self.consume(row, reader);
        }
        row.check_profile(self.block)?;
        if !self.inside(row) && (row.operand() || row.kind == Kind::AluEnd) {
            alu::State::opening_fragment(row)?;
        }
        if row.kind == Kind::AluBegin {
            ensure!(self.inside(row), "begin duplicates the opening dispatch");
            self.report.alu_begins += 1;
            self.alu.begin(row)?;
            self.register_steps(row);
            return Ok(());
        }
        if row.kind == Kind::AluEnd {
            self.report.alu_ends += 1;
            if self.inside(row) {
                self.alu.end(row, &mut self.proofs)?;
                self.register_steps(row);
            }
            return Ok(());
        }
        if (self.block == SRAM_BLOCK || observes_alu(self.block)) && row.kind != Kind::PreserveA {
            let map = self
                .sram_map
                .as_ref()
                .context("SRAM profile lacks an opening map")?;
            let claimed = matches!(row.kind, Kind::Sram | Kind::SramWrite | Kind::AluSram)
                .then_some(row.offset);
            ensure!(
                map.offset(row.bus) == claimed,
                "SRAM bus mapping or physical offset differs"
            );
        }
        if row.operand() {
            self.report.alu_reads += 1;
            let cell = self.read_cell(row)?;
            if self.inside(row) {
                let cell = self.step(row, cell);
                self.alu.operand(row, cell, &mut self.proofs)?;
            }
            return Ok(());
        }
        if self.alu_dispatch(row) && self.inside(row) && !row.dma() && row.actor != 0x7f {
            self.alu.check_dispatch(row)?;
        }
        self.check_actor(row)?;
        if row.kind == Kind::PreserveA {
            self.preserve_a(row)
        } else if row.is_source() {
            self.source(row)
        } else {
            self.commit(row)
        }
    }

    // Materialize requested byte histories while their window's arena is live.
    pub fn close_pixels(
        &mut self,
        p: &Value,
        frame: u64,
        opening: Position,
        closing: Position,
        prefix: usize,
    ) -> Result<()> {
        self.pixels
            .as_mut()
            .context("missing pixel profile")?
            .close(
                p,
                frame,
                opening,
                closing,
                &pixels::Memory {
                    rom: self.rom,
                    wram: &self.wram,
                    sram: &self.sram,
                    map: self.sram_map.as_ref(),
                },
                &History {
                    steps: &self.steps,
                    proofs: &self.proofs,
                    power: self.power.attached(),
                    prefix,
                },
            )
    }

    pub fn report(&self, prefix: usize) -> Result<Value> {
        self.alu.check_terminal()?;
        let mut report = self.report.finish(&History {
            steps: &self.steps,
            proofs: &self.proofs,
            power: self.power.attached(),
            prefix,
        })?;
        if let Some(pixels) = &self.pixels {
            report["pixels"] = pixels.report()?;
        }
        if let Some(map) = &self.sram_map {
            report["interval"]["sram_map"] = map.description();
        }
        Ok(report)
    }
}
