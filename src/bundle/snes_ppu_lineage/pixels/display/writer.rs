//! Bind each display bus write to its instruction or to a DMA service.
//! An enable instruction starts a channel. It need not supply the data.
use super::super::super::{
    ledger::{Gap, Origin},
    report,
};
use super::super::{Cell, History, Kind, Memory, Row};
use super::Event;
use crate::bundle::snes_wram::direct_offset;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::BTreeMap, rc::Rc};

pub(super) fn port(p: u32) -> bool {
    (0x2100..=0x2133).contains(&p) && !matches!(p, 0x2118 | 0x2119 | 0x2122)
}

#[derive(Default)]
pub(super) struct Versions {
    // A native row cut includes just the writes at or before that cut.
    // At the first subsequent overwrite, the saved old byte is the one read.
    overwritten: BTreeMap<(u8, u32, u32), Option<Cell>>,
    begins: Vec<Row>,
}
impl Versions {
    pub fn before_write(&mut self, r: Row, before: Option<Cell>) {
        let region = if r.kind == Kind::WramWrite { 2 } else { 3 };
        self.overwritten
            .insert((region, r.offset, r.ordinal), before);
    }
    pub fn observe(&mut self, row: Row) {
        if row.kind == Kind::AluBegin {
            self.begins.push(row);
        }
    }
    pub fn clear(&mut self) {
        self.overwritten.clear();
        // A dispatch can issue its final store in the next frame or window.
        if let Some(last) = self.begins.pop() {
            self.begins.clear();
            self.begins.push(last);
        }
    }
    fn check_begin(&self, cpu: &Cpu) -> Result<()> {
        let d = cpu.write.when;
        if d.startup {
            return Ok(());
        }
        let begin = self
            .begins
            .binary_search_by_key(&d.cpu, |r| r.cpu)
            .ok()
            .map(|i| self.begins[i]);
        if let Some(r) = begin {
            ensure!(
                r.master == cpu.fetch
                    && r.owner == cpu.pc
                    && r.opcode == cpu.write.aux
                    && r.value == cpu.a
                    && r.offset == u32::from(cpu.p) | (u32::from(cpu.e) << 8)
                    && r.ordinal <= d.ordinal,
                "display writer disagrees with native dispatch"
            );
        } else {
            ensure!(
                !sta(cpu.write.aux),
                "missing STA dispatch for display writer"
            );
        }
        Ok(())
    }

    fn source(&self, read: Event, m: &Memory<'_>) -> Result<Option<Cell>> {
        let kind = read.aux;
        let offset = read.c;
        check_byte(m, kind, read.a, offset, read.value)?;
        if kind == 1 {
            return Ok(Some(Cell::new(read.value, Origin::Direct(offset))));
        }
        if kind == 0 {
            return Ok(None);
        }
        let (ram, gap) = if kind == 2 {
            (m.wram, Gap::WramBeforeWindow)
        } else {
            (m.sram, Gap::SramBeforeWindow)
        };
        let current = ram
            .get(offset as usize)
            .context("display DMA source outside RAM")?;
        let n = read.when.ordinal;
        let earlier = if n == u32::MAX {
            None
        } else {
            self.overwritten
                .range((kind, offset, n + 1)..=(kind, offset, u32::MAX))
                .next()
                .map(|(_, v)| v)
        };
        let cell = earlier
            .unwrap_or(current)
            .unwrap_or_else(|| Cell::new(read.value, Origin::Unknown(gap)));
        ensure!(
            cell.value == read.value,
            "display DMA source differs from RAM at the read cut"
        );
        Ok(Some(cell))
    }
}

fn check_byte(m: &Memory<'_>, kind: u8, bus: u32, offset: u32, value: u8) -> Result<()> {
    ensure!(bus <= 0xffffff, "display source bus outside 24 bits");
    let ram = direct_offset(bus);
    let save = m.map.and_then(|map| map.offset(bus));
    ensure!(
        ram == (kind == 2).then_some(offset) && save == (kind == 3).then_some(offset),
        "display source RAM mapping differs"
    );
    let prg = m.map.and_then(|map| map.linear_prg(bus, m.rom.len()));
    match kind {
        0 => ensure!(
            offset == u32::MAX && prg.is_none(),
            "invalid unmapped display source"
        ),
        1 => ensure!(
            (bus & 0x408000) != 0
                && (bus & 0x7fff) == (offset & 0x7fff)
                && prg.is_none_or(|n| n == offset)
                && m.rom.get(offset as usize) == Some(&value),
            "display cartridge mapping or byte differs from the pinned cartridge"
        ),
        2 | 3 => {}
        _ => bail!("unknown display source memory"),
    }
    Ok(())
}

fn region(k: u8) -> &'static str {
    ["unmapped", "snesPrgRom", "snesWorkRam", "snesSaveRam"][usize::from(k)]
}

fn sta(op: u8) -> bool {
    matches!(
        op,
        0x81 | 0x83
            | 0x85
            | 0x87
            | 0x8d
            | 0x8f
            | 0x91
            | 0x92
            | 0x93
            | 0x95
            | 0x97
            | 0x99
            | 0x9d
            | 0x9f
    )
}

#[derive(Clone, Copy, Debug)]
struct Cpu {
    write: Event,
    fetch: u64,
    memory: u8,
    offset: u32,
    pc: u32,
    a: u16,
    x: u16,
    y: u16,
    db: u8,
    p: u8,
    e: bool,
    lane: Option<u8>,
}
impl Cpu {
    fn checked(
        fetch: Event,
        regs: Event,
        w: Event,
        m: &Memory<'_>,
        versions: &Versions,
    ) -> Result<Self> {
        let start = u64::from(fetch.a) | u64::from(fetch.b) << 32;
        ensure!(
            w.when.cpu != 0
                && w.when.same_service(regs.when)
                && w.when.same_service(fetch.when)
                && w.a <= 0xffffff
                && w.a & 0x400000 == 0
                && w.b == regs.a
                && w.aux == regs.aux
                && regs.actor == 0
                && regs.value == 0
                && regs.c <= 0xffffff
                && fetch.aux <= 1
                && start < w.when.master
                && fetch.actor != 0,
            "display store lacks its CPU fetch and register witness"
        );
        check_byte(m, fetch.actor, w.b, fetch.c, w.aux)?;
        let mut cpu = Self {
            write: w,
            fetch: start,
            memory: fetch.actor,
            offset: fetch.c,
            pc: w.b,
            a: regs.b as u16,
            x: (regs.b >> 16) as u16,
            y: regs.c as u16,
            db: (regs.c >> 16) as u8,
            p: fetch.value,
            e: fetch.aux != 0,
            lane: None,
        };
        versions.check_begin(&cpu)?;
        cpu.check_store(m)?;
        Ok(cpu)
    }

    fn check_store(&mut self, m: &Memory<'_>) -> Result<()> {
        let op = self.write.aux;
        let (value, narrow) = match op {
            0x64 | 0x74 | 0x9c | 0x9e => (0, self.p & 0x20 != 0),
            0x86 | 0x8e | 0x96 => (self.x, self.p & 0x10 != 0),
            0x84 | 0x8c | 0x94 => (self.y, self.p & 0x10 != 0),
            op if sta(op) => (self.a, self.p & 0x20 != 0),
            _ => bail!("unsupported display store opcode {op:#04x}"),
        };
        let base = self.destination(m)?;
        let at = self.write.a;
        let v = self.write.value;
        let low = v == value as u8 && base.is_none_or(|a| at == a);
        let high =
            !narrow && v == (value >> 8) as u8 && base.is_none_or(|a| at == ((a + 1) & 0xffffff));
        ensure!(
            low || high,
            "display store destination or register byte differs"
        );
        self.lane = match (low, high) {
            (true, false) => Some(0),
            (false, true) => Some(1),
            _ => None,
        };
        Ok(())
    }

    // Resolve absolute, long and indexed destinations only when the complete
    // instruction lies on one immutable page. Other modes retain the bus
    // observation without guessing a pointer or a register lane.
    fn destination(&self, m: &Memory<'_>) -> Result<Option<u32>> {
        let op = self.write.aux;
        let index = match op {
            0x8c..=0x8f | 0x9c => 0,
            0x9d..=0x9f => u32::from(self.x),
            0x99 => u32::from(self.y),
            _ => return Ok(None),
        };
        let long = matches!(op, 0x8f | 0x9f);
        let len = if long { 4 } else { 3 };
        if self.memory != 1 || (self.pc & 0xfff) + len > 4096 {
            return Ok(None);
        }
        let i = self.offset as usize;
        let b = m
            .rom
            .get(i..i + len as usize)
            .context("truncated display instruction")?;
        let bank = if long { b[3] } else { self.db };
        Ok(Some(
            (u32::from_le_bytes([b[1], b[2], bank, 0]) + index) & 0xffffff,
        ))
    }

    fn describe(&self, prefix: usize) -> Value {
        let mut obj = json!({"kind":"cpu","pc":self.pc,"opcode":self.write.aux,
            "fetch_master":self.fetch,"dispatch_ordinal":self.write.when.cpu-1,
            "memory_type":region(self.memory),"offset":self.offset,"lane":self.lane,
            "a":self.a,"x":self.x,"y":self.y,"dbr":self.db,"ps":self.p,"emulation":self.e});
        if self.memory == 1 {
            obj["prg_offset"] = json!(self.offset);
            obj["file_offset"] = json!(self.offset as usize + prefix);
        }
        obj
    }
}

#[derive(Clone, Debug)]
struct Transfer {
    enable: Cpu,
    read: Event,
    cell: Option<Cell>,
}

#[derive(Clone, Debug)]
enum Originator {
    Direct(Cpu),
    Dma(Transfer),
}

#[derive(Clone, Debug)]
pub(super) struct Write {
    pub event: Event,
    by: Originator,
}

pub(super) type Owner = Option<Rc<Write>>;

pub(super) fn retain(owner: &mut Owner, visit: &mut impl FnMut(&mut Cell)) {
    if let Some(writer) = owner {
        if let Originator::Dma(d) = &mut Rc::make_mut(writer).by {
            if let Some(cell) = d.cell.as_mut() {
                visit(cell);
            }
        }
    }
}

fn sink(w: Event, mut description: Value) -> Value {
    description["service"] = w.when.describe();
    description["bus_address"] = json!(w.a);
    description["value"] = json!(w.value);
    description
}

impl Write {
    pub fn describe(&self, history: &History<'_>) -> Value {
        let desc = match &self.by {
            Originator::Direct(cpu) => cpu.describe(history.prefix),
            Originator::Dma(d) => {
                let r = d.read;
                let mut source = json!({"service":r.when.describe(),"bus_address":r.a,"value":r.value,
                    "memory_type":region(r.aux),"offset":(r.aux!=0).then_some(r.c)});
                if let Some(cell) = d.cell {
                    source["path"] = report::path(cell, history);
                }
                json!({"kind":if r.actor&0x40==0 {"dma"} else {"hdma"},"channel":r.actor&7,
                    "enable":sink(d.enable.write,d.enable.describe(history.prefix)),"source":source})
            }
        };
        sink(self.event, desc)
    }
}

#[derive(Default)]
pub(super) struct Bus {
    enable: [[Option<Cpu>; 8]; 2],
    pending: Option<Transfer>,
    fetch: Option<Event>,
    regs: Option<Event>,
    last: Option<Cpu>,
    pub counts: [u64; 3],
    pub versions: Versions,
}
impl Bus {
    pub fn reset(&mut self) -> Result<()> {
        ensure!(
            self.pending.is_none(),
            "startup reset splits a display DMA service"
        );
        self.enable = Default::default();
        self.last = None;
        Ok(())
    }
    pub fn retained(&mut self, visit: &mut impl FnMut(&mut Cell)) {
        if let Some(cell) = self.pending.as_mut().and_then(|t| t.cell.as_mut()) {
            visit(cell);
        }
    }
    pub fn complete(&self) -> Result<()> {
        ensure!(
            self.fetch.is_none() && self.regs.is_none(),
            "dangling display CPU witness"
        );
        Ok(())
    }
    pub fn event(&mut self, r: Event, m: &Memory<'_>) -> Result<Owner> {
        if self.fetch.is_some() {
            ensure!(
                r.kind == if self.regs.is_some() { 1 } else { 7 },
                "noncontiguous display CPU witness"
            );
        }
        match r.kind {
            6 => self.fetch = Some(r),
            7 => {
                ensure!(self.fetch.is_some(), "display registers without a fetch");
                self.regs = Some(r);
            }
            2 => {
                ensure!(
                    self.pending.is_none()
                        && matches!(r.actor,0x80..=0x87|0xc0..=0xc7)
                        && port(r.b),
                    "unpaired display DMA read"
                );
                let hdma = usize::from(r.actor & 0x40 != 0);
                let enable = self.enable[hdma][usize::from(r.actor & 7)]
                    .context("display DMA channel has no CPU enable")?;
                let cell = self.versions.source(r, m)?;
                self.pending = Some(Transfer {
                    enable,
                    read: r,
                    cell,
                });
            }
            1 => {
                let p = r.a & 0xffff;
                ensure!(
                    port(p) || matches!(p, 0x420b | 0x420c),
                    "unsupported display write port"
                );
                let by = if r.actor == 0 {
                    ensure!(
                        self.pending.is_none(),
                        "CPU interrupted display DMA service"
                    );
                    let cpu = Cpu::checked(
                        self.fetch.take().context("unwitnessed display CPU write")?,
                        self.regs.take().context("missing display registers")?,
                        r,
                        m,
                        &self.versions,
                    )?;
                    if let Some(last) = self.last {
                        if last.write.when.cpu == r.when.cpu {
                            ensure!(
                                last.fetch == cpu.fetch
                                    && last.pc == cpu.pc
                                    && last.a == cpu.a
                                    && last.x == cpu.x
                                    && last.y == cpu.y
                                    && last.db == cpu.db
                                    && last.p == cpu.p
                                    && last.e == cpu.e
                                    && last.write.aux == r.aux
                                    && last.lane != Some(1)
                                    && cpu.lane != Some(0)
                                    && last.write.a + 1 == r.a,
                                "inconsistent display word store"
                            );
                        } else {
                            ensure!(
                                cpu.fetch >= last.write.when.master,
                                "display CPU fetch order regressed"
                            );
                        }
                    }
                    self.last = Some(cpu);
                    if matches!(p, 0x420b | 0x420c) {
                        for (i, target) in self.enable[(p - 0x420b) as usize].iter_mut().enumerate()
                        {
                            *target = (r.value & (1 << i) != 0).then_some(cpu);
                        }
                    }
                    self.counts[0] += 1;
                    Originator::Direct(cpu)
                } else {
                    self.complete()?;
                    let d = self
                        .pending
                        .take()
                        .context("display DMA write without a source read")?;
                    let read = d.read;
                    ensure!(
                        r.a == read.b
                            && r.b == 0
                            && r.value == read.value
                            && r.actor == read.actor
                            && r.aux == 0
                            && r.when.cpu == read.when.cpu
                            && r.when.master == read.when.master + 4,
                        "display DMA source and sink differ"
                    );
                    self.counts[1 + usize::from(r.actor & 0x40 != 0)] += 1;
                    Originator::Dma(d)
                };
                return Ok(Some(Rc::new(Write { event: r, by })));
            }
            _ => {}
        }
        Ok(None)
    }
}
