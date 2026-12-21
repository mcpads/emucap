//! Replay only contiguous, measured 65C816 data dependencies. A supported
//! instruction can prove a value without proving why a branch was taken.
use super::ledger::{Cell, Kind, Origin, Row};
use crate::bundle::snes_wram::port;
use anyhow::{ensure, Context, Result};
mod proof;
use proof::Calculation;
pub(super) use proof::{History, Proof};

fn immediate(op: u8) -> bool {
    matches!(op, 0x09 | 0x29 | 0x69)
}

fn rmw(op: u8) -> bool {
    matches!(op, 0x2e | 0xce | 0xee | 0x3e | 0xde | 0xfe)
}

fn absolute(op: u8) -> bool {
    matches!(op, 0x0d | 0x1d) || rmw(op)
}

fn arithmetic(op: u8) -> bool {
    immediate(op) || absolute(op) || matches!(op, 0x0a | 0x2a | 0x1a | 0x3a | 0xeb | 0x18)
}

fn bridge(row: Row) -> bool {
    row.load()
        || row.store_opcode()
        || matches!(
            row.opcode,
            0xc8 | 0x88
                | 0xe8
                | 0xca
                | 0x8b
                | 0x40
                | 0xfa
                | 0x7a
                | 0xab
                | 0x2b
                | 0xc2
                | 0xe2
                | 0xea
                | 0xda
                | 0xbb
                | 0x30
                | 0x4c
                | 0xd0
                | 0xf0
                | 0xc9
                | 0x80
        )
}

fn width(r: Row) -> usize {
    if r.offset & 0x20 != 0 {
        1
    } else {
        2
    }
}

fn index(lane: u8) -> usize {
    usize::from(lane == 3)
}

fn lane(r: Row, n: usize) -> u8 {
    if width(r) == 1 {
        1
    } else {
        2 + n as u8
    }
}

fn marker(r: Row) -> Result<()> {
    ensure!(
        r.actor == 0
            && r.cpu > 0
            && r.owner <= 0xffffff
            && r.offset < 512
            && (r.offset & 0x100 == 0 || r.offset & 0x30 == 0x30),
        "invalid arithmetic processor state"
    );
    Ok(())
}

#[derive(Default)]
pub(super) struct State {
    current: Option<Row>,
    retired_flags: Option<u32>,
    a: [Option<Cell>; 2],
    carry: Option<Cell>,
    cleared: bool,
    data: [Option<Cell>; 2],
    bus: Option<u32>,
    reads: usize,
    result: [Option<Cell>; 2],
    next_write: usize,
    wrote_result: bool,
    required_writes: u8,
}

impl State {
    pub fn retained(&mut self, mut visit: impl FnMut(&mut Cell)) {
        for cell in self
            .a
            .iter_mut()
            .chain(std::iter::once(&mut self.carry))
            .chain(&mut self.data)
            .chain(&mut self.result)
            .flatten()
        {
            visit(cell);
        }
    }

    // Missing dispatches break the register proof even if A still has the same bits.
    pub fn advance(&mut self, cpu: u64) -> Result<()> {
        if let Some(prev) = self.current.filter(|prev| prev.cpu < cpu) {
            ensure!(
                !arithmetic(prev.opcode) || self.retired_flags.is_some(),
                "arithmetic dispatch lacks retirement"
            );
            ensure!(
                !prev.load() || self.reads == width(prev),
                "load dispatch lacks serviced bytes"
            );
        }
        Ok(())
    }

    pub fn begin(&mut self, r: Row) -> Result<()> {
        marker(r)?;
        ensure!(
            r.bus == r.owner && (arithmetic(r.opcode) || bridge(r)),
            "unsupported arithmetic dispatch"
        );
        ensure!(
            self.current.is_none_or(|prev| prev.cpu < r.cpu),
            "duplicate arithmetic dispatch"
        );
        self.advance(r.cpu)?;
        if let Some(prev) = self.current.filter(|prev| prev.cpu + 1 == r.cpu) {
            // An interrupt can set I and clear D between two dispatches.
            // Changes to M require a width instruction or restored status.
            ensure!(
                (prev.offset ^ r.offset) & 0x100 == 0
                    && (width(prev) == width(r)
                        || prev.opcode == 0x40
                        || prev.opcode == if width(r) == 1 { 0xe2 } else { 0xc2 }),
                "unobserved arithmetic width transition"
            );
            if let Some(ps) = self.retired_flags {
                ensure!(
                    (ps ^ r.offset) & !0x0c == 0,
                    "arithmetic flags changed after retirement"
                );
            }
        } else {
            self.a = [None; 2];
            self.carry = None;
            self.cleared = false;
        }
        for (cell, byte) in self.a.iter().zip(r.value.to_le_bytes()) {
            ensure!(
                cell.is_none_or(|c| c.value == byte),
                "arithmetic A differs from its producer"
            );
        }
        ensure!(
            self.carry
                .is_none_or(|c| u32::from(c.value) == r.offset & 1)
                && (!self.cleared || r.offset & 1 == 0),
            "arithmetic carry differs from its producer"
        );
        // Only adjacent, observed producers can supply carry. Do not assume
        // that saved flags, REP/SEP or comparisons left it intact.
        if !matches!(r.opcode, 0x2a | 0x2e | 0x3e | 0x69) {
            self.carry = None;
            self.cleared = false;
        }
        self.current = Some(r);
        self.retired_flags = None;
        self.bus = None;
        self.reads = 0;
        self.data = [None; 2];
        self.result = [None; 2];
        self.next_write = 0;
        self.wrote_result = false;
        self.required_writes = 0;
        Ok(())
    }

    pub fn opening_fragment(r: Row) -> Result<()> {
        ensure!(
            r.cpu > 0 && r.owner <= 0xffffff,
            "invalid leading arithmetic dispatch"
        );
        if r.kind == Kind::AluEnd {
            marker(r)?;
            ensure!(
                arithmetic(r.opcode) && (absolute(r.opcode) || r.bus == r.owner),
                "invalid leading retirement"
            );
        } else {
            ensure!(
                (immediate(r.opcode) || absolute(r.opcode)) && matches!(r.actor, 1..=3),
                "invalid leading arithmetic operand"
            );
        }
        Ok(())
    }

    pub fn check_terminal(&self) -> Result<()> {
        ensure!(
            self.retired_flags.is_some() || !self.wrote_result,
            "RMW result lacks retirement at the terminal fence"
        );
        Ok(())
    }

    pub fn check_dispatch(&self, r: Row) -> Result<()> {
        if arithmetic(r.opcode) || bridge(r) || self.current.is_some_and(|p| p.cpu == r.cpu) {
            let begin = self.owner(r)?;
            if r.kind == Kind::PreserveA {
                ensure!(
                    r.value == begin.value,
                    "copy and arithmetic A markers disagree"
                );
            }
        }
        Ok(())
    }

    pub fn register(&self, r: Row, i: usize) -> Option<Cell> {
        // Skip a lane that is about to be replaced. Include surviving B on
        // narrow operations and both sides of a byte exchange.
        if r.kind == Kind::AluBegin && r.load() && i < width(r) {
            return None;
        }
        self.a[i].filter(|cell| !matches!(cell.root, Origin::Unknown(_)))
    }

    pub fn set_register(&mut self, i: usize, cell: Cell) {
        self.a[i] = Some(cell);
    }

    fn owner(&self, r: Row) -> Result<Row> {
        let begin = self.current.context("missing arithmetic dispatch")?;
        ensure!(
            self.retired_flags.is_none()
                && begin.cpu == r.cpu
                && begin.owner == r.owner
                && begin.opcode == r.opcode
                && begin.master <= r.master,
            "arithmetic dispatch owner or order differs"
        );
        Ok(begin)
    }

    pub fn load(&mut self, r: Row, cell: Cell) -> Result<()> {
        let begin = self.owner(r)?;
        ensure!(
            self.reads < width(begin) && r.actor == lane(begin, self.reads),
            "load width differs from arithmetic dispatch"
        );
        self.a[self.reads] = Some(cell);
        self.reads += 1;
        Ok(())
    }

    pub fn operand(&mut self, r: Row, cell: Cell, proofs: &mut Vec<Proof>) -> Result<()> {
        let begin = self.owner(r)?;
        let op = r.opcode;
        ensure!(
            (absolute(op) || immediate(op))
                && self.reads < width(begin)
                && r.actor == lane(begin, self.reads),
            "arithmetic operand opcode, width or order differs"
        );
        let addr = if immediate(op) {
            (begin.owner & 0xff0000) | ((begin.owner + 1 + self.reads as u32) & 0xffff)
        } else {
            (self.bus.unwrap_or(r.bus) + self.reads as u32) & 0xffffff
        };
        ensure!(r.bus == addr, "arithmetic operand address differs");
        self.bus.get_or_insert(r.bus);
        if rmw(op) && matches!(r.kind, Kind::AluWram | Kind::AluSram) && !port(r.bus) {
            self.required_writes |= 1 << self.reads;
        }
        self.data[self.reads] = Some(cell);
        self.reads += 1;
        if rmw(op) && self.reads == width(begin) {
            let calc = self.calculate(begin);
            self.next_write = width(begin) + usize::from(begin.offset & 0x100 != 0);
            self.derive(calc, proofs);
        }
        Ok(())
    }

    // Return a candidate only for the precise serviced lane. Unmapped writes
    // may have no commit. Never apply an RMW result to a port's side effect.
    pub fn writer(&mut self, r: Row, value: u8) -> Result<Option<Cell>> {
        if r.store_opcode() {
            let begin = self.owner(r)?;
            let i = index(r.actor);
            ensure!(
                i < width(begin) && r.actor == lane(begin, i),
                "arithmetic store width differs"
            );
            let mask = if r.kind == Kind::CgramWrite {
                0x7f
            } else {
                0xff
            };
            ensure!(
                begin.value.to_le_bytes()[i] & mask == value,
                "arithmetic store differs from A"
            );
            return Ok(self.a[i].filter(|cell| !matches!(cell.root, Origin::Unknown(_))));
        }
        if !rmw(r.opcode) {
            return Ok(None);
        }
        let begin = self.owner(r)?;
        ensure!(
            self.reads == width(begin),
            "RMW commit precedes its operands"
        );
        if !matches!(r.kind, Kind::WramWrite | Kind::SramWrite) || port(r.bus) {
            return Ok(None);
        }
        let address = self.bus.unwrap();
        let i = r.bus.wrapping_sub(address) & 0xffffff;
        ensure!(i < width(begin) as u32, "RMW write address differs");
        let i = i as usize;
        if self.next_write > width(begin) {
            ensure!(
                self.data[0].unwrap().value == value,
                "RMW dummy write differs"
            );
            self.next_write -= 1;
            return Ok(None);
        }
        ensure!(
            i < self.next_write && self.calculate(begin).result.to_le_bytes()[i] == value,
            "RMW result or high-to-low order differs"
        );
        self.next_write = i;
        ensure!(
            self.required_writes & (1 << i) != 0,
            "RMW write lacks a physical operand"
        );
        self.required_writes &= !(1 << i);
        self.wrote_result = true;
        Ok(self.result[i])
    }

    fn calculate(&self, r: Row) -> Calculation {
        let mask = if width(r) == 1 { 0xff } else { 0xffff };
        let operand = self.data[0]
            .map(|lo| u16::from_le_bytes([lo.value, self.data[1].map_or(0, |c| c.value)]));
        let a = r.value & mask;
        let data = operand.unwrap_or(0);
        let src = if rmw(r.opcode) { data } else { a };
        let mut carry_out = r.offset & 1 != 0;
        let result = match r.opcode {
            0x09 | 0x0d | 0x1d => a | data,
            0x29 => a & data,
            0x1a | 0xee | 0xfe => src.wrapping_add(1),
            0x3a | 0xce | 0xde => src.wrapping_sub(1),
            0x2a | 0x2e | 0x3e | 0x0a => {
                let carry_in = u16::from(carry_out && r.opcode != 0x0a);
                carry_out = src & (mask ^ (mask >> 1)) != 0;
                (src << 1) | carry_in
            }
            0x69 => {
                let sum = u32::from(a) + u32::from(data) + u32::from(carry_out);
                carry_out = sum > u32::from(mask);
                sum as u16
            }
            _ => unreachable!(),
        } & mask;
        Calculation {
            dispatch: r,
            operand,
            bus: self.bus,
            result,
            carry_out,
        }
    }

    fn derive(&mut self, calc: Calculation, proofs: &mut Vec<Proof>) {
        let r = calc.dispatch;
        let bytes = calc.result.to_le_bytes();
        let src = if rmw(r.opcode) { self.data } else { self.a };
        let mut next_carry = None;
        for (i, &value) in bytes.iter().enumerate().take(width(r)) {
            let mut derive = |sources: &[_]| calc.derive(proofs, value, sources);
            self.result[i] = match r.opcode {
                // A zero byte of a verified mask dominates an unknown A byte.
                0x29 if self.data[i].is_some_and(|v| v.value == 0) => derive(&[self.data[i]]),
                0x29 | 0x09 | 0x0d | 0x1d => derive(&[self.a[i], self.data[i]]),
                0x2a | 0x2e | 0x3e if i == 0 && !self.cleared => derive(&[src[0], self.carry]),
                0x69 => {
                    let mut lanes = [self.a[0], self.data[0], self.a[1], self.data[1], self.carry];
                    let n = 2 * (i + 1);
                    if !self.cleared {
                        lanes[n] = self.carry;
                    }
                    derive(&lanes[..n + usize::from(!self.cleared)])
                }
                _ => derive(&src[..=i]),
            };
        }
        let high = width(r) - 1;
        if matches!(r.opcode, 0x0a | 0x2a | 0x2e | 0x3e) {
            next_carry = calc.derive(proofs, u8::from(calc.carry_out), &[src[high]]);
        } else if r.opcode == 0x69 {
            next_carry = self.result[high].map(|mut c| {
                c.value = u8::from(calc.carry_out);
                c
            });
        }
        self.carry = next_carry;
        self.cleared = false;
    }

    pub fn end(&mut self, r: Row, proofs: &mut Vec<Proof>) -> Result<()> {
        marker(r)?;
        let begin = self.owner(r)?;
        let op = r.opcode;
        ensure!(
            arithmetic(op) && (begin.offset ^ r.offset) & 0x100 == 0,
            "invalid arithmetic retirement"
        );
        ensure!(
            self.reads
                == if immediate(op) || absolute(op) {
                    width(begin)
                } else {
                    0
                },
            "arithmetic operand count differs"
        );
        ensure!(
            if absolute(op) {
                Some(r.bus) == self.bus
            } else {
                r.bus == r.owner
            },
            "arithmetic retirement address differs"
        );
        ensure!(
            self.required_writes == 0,
            "RMW retirement lacks a physical write"
        );
        self.retired_flags = Some(r.offset);
        let mut flags = begin.offset;
        let mut expected = begin.value;
        let mut sign = if width(begin) == 1 { 0x80 } else { 0x8000 };
        let nz = match op {
            0x18 => {
                self.cleared = true;
                flags &= !1;
                None
            }
            0xeb => {
                self.a.swap(0, 1);
                expected = expected.swap_bytes();
                sign = 0x80;
                Some(expected & 255)
            }
            0x69 if flags & 8 != 0 => {
                // Decimal adjustment is outside this profile. Invalidate all
                // affected lanes even when the new bits happen to be equal.
                self.a[..width(begin)].fill(None);
                self.carry = None;
                self.cleared = false;
                ensure!(
                    (flags ^ r.offset) & !0xc3 == 0
                        && (width(begin) == 2 || (expected ^ r.value) & 0xff00 == 0),
                    "decimal ADC changed unaffected state"
                );
                return Ok(());
            }
            _ => {
                let calc = self.calculate(begin);
                if !rmw(op) {
                    self.derive(calc, proofs);
                    self.a[..width(begin)].copy_from_slice(&self.result[..width(begin)]);
                    expected =
                        (expected & if width(begin) == 1 { 0xff00 } else { 0 }) | calc.result;
                }
                if op == 0x69 {
                    let overflow =
                        !(begin.value ^ calc.operand.unwrap()) & (begin.value ^ calc.result) & sign
                            != 0;
                    flags = (flags & !0x40) | (u32::from(overflow) << 6);
                }
                flags = (flags & !1) | u32::from(calc.carry_out);
                Some(calc.result)
            }
        };
        if let Some(value) = nz {
            flags = (flags & !0x82)
                | (u32::from(value == 0) << 1)
                | (u32::from(value & sign != 0) << 7);
        }
        ensure!(
            r.value == expected && r.offset == flags,
            "arithmetic result or flags differ at dispatch {} PC {:#x} opcode {:#x}",
            r.cpu,
            r.owner,
            op
        );
        Ok(())
    }
}
