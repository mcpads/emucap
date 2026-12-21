//! Decode the fixed-width native rows and enforce the selected profile.
use super::report::Reader;
use super::{
    observes_alu, observes_indexed_alu, Position, CPU_BLOCK, IMMEDIATE_BLOCK, INDEX_BLOCK,
    SRAM_BLOCK, STACK_BLOCK, WIDTH,
};
use crate::bundle::snes_wram::{direct_offset, port};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Rom,
    Wram,
    Sram,
    Other,
    WramWrite,
    SramWrite,
    VramWrite,
    CgramLatch,
    CgramWrite,
    PreserveA,
    AluBegin,
    AluEnd,
    AluRom,
    AluWram,
    AluOther,
    AluSram,
    Use(Reader),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Row {
    pub ordinal: u32, // One-based, unlike the half-open fence and block positions.
    pub frame: u64,
    pub master: u64,
    pub cpu: u64,
    pub bus: u32,
    pub actor: u8,
    pub offset: u32,
    pub owner: u32,
    pub value: u16,
    pub kind: Kind,
    pub opcode: u8,
}

impl Row {
    pub fn decode(raw: &[u8; WIDTH], frame: u64, pos: &mut Position) -> Result<Self> {
        let q = |i| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
        let d = |i| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
        let (master, cpu, owner) = (q(0), q(8), d(24));
        ensure!(
            master >= pos.master && cpu >= pos.cpu && master < 1 << 53 && cpu < 1 << 53,
            "lineage clock or dispatch regressed"
        );
        pos.master = master;
        pos.cpu = cpu;
        pos.ordinal = pos
            .ordinal
            .checked_add(1)
            .context("lineage ordinal overflow")?;
        let kind = match raw[30] {
            1 => Kind::Rom,
            2 => Kind::Wram,
            3 => Kind::Other,
            4 => Kind::WramWrite,
            5 => Kind::VramWrite,
            6 => Kind::CgramLatch,
            7 => Kind::CgramWrite,
            8 => Kind::Use(Reader::BgChr),
            9 => Kind::Use(Reader::ObjChr),
            10 => Kind::Use(Reader::BgMap),
            11 => Kind::Use(Reader::Palette),
            12 => Kind::Use(Reader::Mode7Map),
            13 => Kind::Use(Reader::Mode7Chr),
            14 => Kind::Use(Reader::BgHOffset),
            15 => Kind::Use(Reader::BgVOffset),
            16 => Kind::PreserveA,
            17 => Kind::Sram,
            18 => Kind::SramWrite,
            19 => Kind::AluBegin,
            20 => Kind::AluEnd,
            21 => Kind::AluRom,
            22 => Kind::AluWram,
            23 => Kind::AluOther,
            24 => Kind::AluSram,
            _ => bail!("unknown lineage kind"),
        };
        match kind {
            Kind::AluBegin
            | Kind::AluEnd
            | Kind::AluRom
            | Kind::AluWram
            | Kind::AluOther
            | Kind::AluSram => {
                let count = match kind {
                    Kind::AluBegin => &mut pos.alu_begins,
                    Kind::AluEnd => &mut pos.alu_ends,
                    _ => &mut pos.alu_reads,
                }
                .as_mut()
                .context("arithmetic evidence lacks its native counter")?;
                *count = count
                    .checked_add(1)
                    .context("arithmetic counter overflow")?;
            }
            Kind::WramWrite => pos.writes += 1,
            Kind::Sram | Kind::SramWrite => {
                let count = if kind == Kind::Sram {
                    &mut pos.sram_reads
                } else {
                    &mut pos.sram_writes
                };
                let count = count
                    .as_mut()
                    .context("SRAM access lacks its native counter")?;
                *count = count.checked_add(1).context("SRAM counter overflow")?;
            }
            Kind::VramWrite | Kind::CgramWrite => pos.commits += 1,
            Kind::Use(_) => pos.samples += u64::from(owner),
            _ => {}
        }
        Ok(Self {
            ordinal: pos.ordinal,
            frame,
            master,
            cpu,
            bus: d(16) & 0xffffff,
            actor: raw[19],
            offset: d(20),
            owner,
            value: u16::from_le_bytes([raw[28], raw[29]]),
            kind,
            opcode: raw[31],
        })
    }

    pub fn dma(self) -> bool {
        matches!(self.actor, 0x80..=0x87 | 0xc0..=0xc7)
    }

    // A marker must be part of the pinned block's instruction set. Older
    // recordings never establish a bridge merely by matching A's value.
    fn marker_allowed(self, block: &str) -> bool {
        match self.opcode {
            0xc8 | 0x88 | 0xe8 | 0xca => {
                matches!(block, INDEX_BLOCK | IMMEDIATE_BLOCK | SRAM_BLOCK)
            }
            0x8b | 0x40 => matches!(
                block,
                STACK_BLOCK | INDEX_BLOCK | IMMEDIATE_BLOCK | SRAM_BLOCK
            ),
            0xfa | 0x7a | 0xab | 0x2b | 0xc2 | 0xe2 | 0xea => {
                matches!(
                    block,
                    CPU_BLOCK | STACK_BLOCK | INDEX_BLOCK | IMMEDIATE_BLOCK | SRAM_BLOCK
                )
            }
            _ => false,
        }
    }

    pub(super) fn operand(self) -> bool {
        matches!(
            self.kind,
            Kind::AluRom | Kind::AluWram | Kind::AluOther | Kind::AluSram
        )
    }

    pub(super) fn indexed_alu(self) -> bool {
        matches!(self.opcode, 0x80 | 0x1d | 0x3e | 0xde | 0xfe)
    }

    pub fn check_profile(self, block: &str) -> Result<()> {
        if self.operand() || matches!(self.kind, Kind::AluBegin | Kind::AluEnd) {
            ensure!(
                observes_alu(block) && (observes_indexed_alu(block) || !self.indexed_alu()),
                "arithmetic evidence outside the selected profile"
            );
            return Ok(());
        }
        let block = if observes_alu(block) {
            SRAM_BLOCK
        } else {
            block
        };
        ensure!(
            block == SRAM_BLOCK || !matches!(self.kind, Kind::Sram | Kind::SramWrite),
            "SRAM access outside the selected profile"
        );
        if self.kind == Kind::PreserveA {
            ensure!(
                self.marker_allowed(block),
                "accumulator marker outside the selected profile"
            );
        } else if matches!(self.kind, Kind::Use(_)) || self.dma() || self.actor == 0x7f {
            return Ok(());
        } else if self.opcode == 0xa9 {
            // The PC advances in the program bank, even across $ffff.
            let delta = if self.actor == 3 { 2 } else { 1 };
            let operand = (self.owner & 0xff0000) | (self.owner.wrapping_add(delta) & 0xffff);
            ensure!(
                matches!(block, IMMEDIATE_BLOCK | SRAM_BLOCK)
                    && self.is_source()
                    && matches!(self.actor, 1..=3)
                    && self.bus == operand,
                "immediate LDA operand outside the selected profile or program counter"
            );
        } else if matches!(self.opcode, 0x48 | 0x68) {
            // Older profiles still report unclassified writes by PHA.
            ensure!(
                if matches!(
                    block,
                    STACK_BLOCK | INDEX_BLOCK | IMMEDIATE_BLOCK | SRAM_BLOCK
                ) {
                    self.bus <= 0xffff && self.actor != 0
                } else {
                    self.opcode == 0x48 && self.actor == 0
                },
                "stack lane outside bank zero or the selected profile"
            );
        }
        Ok(())
    }

    pub(super) fn block_move(self) -> bool {
        matches!(self.opcode, 0x44 | 0x54)
    }

    pub(super) fn load(self) -> bool {
        matches!(
            self.opcode,
            0x68 | 0xa1
                | 0xa3
                | 0xa5
                | 0xa7
                | 0xa9
                | 0xad
                | 0xaf
                | 0xb1
                | 0xb2
                | 0xb3
                | 0xb5
                | 0xb7
                | 0xb9
                | 0xbd
                | 0xbf
        )
    }

    pub(super) fn store(self) -> bool {
        self.store_opcode() && (self.opcode != 0x48 || self.actor > 0)
    }

    pub(super) fn store_opcode(self) -> bool {
        self.opcode == 0x48
            || matches!(
                self.opcode,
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

    pub(super) fn is_source(self) -> bool {
        matches!(self.kind, Kind::Rom | Kind::Wram | Kind::Sram | Kind::Other)
    }

    pub(super) fn carries_to(self, cpu: u64) -> bool {
        (self.load() || self.kind == Kind::PreserveA) && self.cpu.checked_add(1) == Some(cpu)
    }

    pub(super) fn wram_mapping(self) -> bool {
        self.offset < 0x20000 && (direct_offset(self.bus) == Some(self.offset) || port(self.bus))
    }
}
