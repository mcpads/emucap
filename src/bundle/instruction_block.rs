//! EIB1 native instruction blocks, independent of event or recording-window partitioning.
use anyhow::{ensure, Context, Result};

pub const MAX_ROWS: u64 = 4096;
pub const MAX_BYTES: usize = 24576;
pub const MAX_ROWS_PER_FRAME: u64 = 32_000_000;
pub const MAX_FRAMES: u64 = 16;
const MAX_CELLS: usize = 512;
pub(super) const HEADER_BYTES: usize = 24;

pub(super) fn saved_fence(
    manifest: &super::recording_manifest::RecordingManifest,
    class: &str,
) -> Option<&'static str> {
    use super::recording_manifest::RecordingOrigin;
    use super::save_start::InstructionBoundary;
    let save = manifest.request.save_start.as_ref()?;
    if manifest.scope.origin != RecordingOrigin::ExternalSaveAlignment
        || !save.matches_runtime(&manifest.runtime)
    {
        return None;
    }
    match (&save.alignment, class) {
        (InstructionBoundary::DolphinPpc(_), super::dolphin_save_boundary::CPU) => {
            Some(super::dolphin_save_boundary::FENCE)
        }
        (InstructionBoundary::Ps2Ee(_), super::ps2_save_boundary::CPU) => {
            Some(super::ps2_save_boundary::FENCE)
        }
        (InstructionBoundary::Xbox(_), super::xbox_save_boundary::CPU) => {
            Some(super::xbox_save_boundary::FENCE)
        }
        _ => None,
    }
}

#[derive(Copy, Clone, Debug)]
pub enum Schema {
    M68000,
    V810,
    Dolphin,
    EmotionEngine,
    Iop,
    Vu0,
    Vu1,
    R4300,
    Rsp,
    Xbox,
    Sh4,
}

impl Schema {
    pub fn for_class(id: &str) -> Option<Self> {
        match id {
            "neogeo_m68k_instruction_block" => Some(Self::M68000),
            "pcfx_v810_instruction_block" => Some(Self::V810),
            "dolphin_ppc_instruction_block" => Some(Self::Dolphin),
            "n64_rsp_instruction_block" => Some(Self::Rsp),
            "n64_r4300_instruction_block" => Some(Self::R4300),
            "xbox_x86_instruction_block" => Some(Self::Xbox),
            "ps2_vu0_micro_block" => Some(Self::Vu0),
            "ps2_vu1_micro_block" => Some(Self::Vu1),
            "ps2_iop_instruction_block" => Some(Self::Iop),
            "ps2_ee_instruction_block" => Some(Self::EmotionEngine),
            "dreamcast_sh4_instruction_block" => Some(Self::Sh4),
            _ => None,
        }
    }
    pub fn cells(self) -> usize {
        match self {
            Self::M68000 => 21,
            Self::V810 => 45,
            Self::Dolphin => 237,
            Self::EmotionEngine => 292,
            Self::Iop => 133,
            Self::Vu0 => 191,
            Self::Vu1 => 203,
            Self::R4300 => 171,
            Self::Rsp => 178,
            Self::Xbox => 145,
            Self::Sh4 => 72,
        }
    }
    pub(super) fn validate(self, state: &[u8]) -> Result<u32> {
        let cell = |i: usize| u32::from_le_bytes(state[i * 4..i * 4 + 4].try_into().unwrap());
        let pc = cell(0);
        match self {
            Self::M68000 => ensure!(
                pc % 2 == 0
                    && cell(1) <= 0xffff
                    && cell(2) <= 0xffff
                    && cell(18) == cell(if cell(2) & 0x2000 != 0 { 20 } else { 19 }),
                "invalid M68000 opcode or active stack"
            ),
            Self::V810 => ensure!(
                pc % 2 == 0 && cell(1) <= 0xffff && cell(2) <= 1 && cell(3) == 0,
                "invalid V810 fetch, timing mode or zero register"
            ),
            Self::Dolphin => {
                let physical = cell(2);
                let translation = cell(3);
                ensure!(
                    pc % 4 == 0 && physical % 4 == 0 && cell(1) != 0,
                    "invalid PPC fetch"
                );
                ensure!(
                    translation <= 2
                        && (translation != 0) == (cell(4) & 0x20 != 0)
                        && (translation != 0 || physical == pc),
                    "invalid PPC instruction translation"
                );
                ensure!(
                    cell(202) <= 1 && (cell(202) != 0 || cell(203) == 0),
                    "invalid PPC reservation"
                );
            }
            Self::Xbox => {
                let len = cell(6) as usize;
                ensure!(
                    (1..=15).contains(&len) && state[7 * 4 + len..11 * 4].iter().all(|&b| b == 0),
                    "invalid x86 decoder byte length or padding"
                );
                ensure!(
                    cell(144) == 1
                        && pc == cell(1).wrapping_add(cell(32))
                        && (11..=13).all(|i| matches!(cell(i), 16 | 32))
                        && cell(14) <= 3
                        && cell(142) <= 3,
                    "invalid x86 instruction coordinate"
                );
                ensure!(
                    pc & 4095 == cell(2) & 4095
                        && pc.wrapping_add(len as u32 - 1) & 4095 == cell(4) & 4095,
                    "invalid x86 execute TLB mapping"
                );
            }
            Self::Rsp => ensure!(
                (0x04001000..=0x04001ffc).contains(&pc)
                    && pc.is_multiple_of(4)
                    && cell(2) <= 1
                    && cell(3) == 0
                    && cell(175) <= 0xffff
                    && cell(176) <= 0xffff
                    && cell(177) <= 0xff,
                "invalid RSP IMEM fetch, zero register or flags"
            ),
            Self::R4300 => {
                // PC, physical, opcode, slot, 34 full-width integer registers, CP0,
                // 32 full-width FPRs, FCR0/FCR31, LLbit; little-endian u32 cells.
                ensure!(
                    pc % 4 == 0
                        && cell(1) % 4 == 0
                        && cell(3) <= 1
                        && cell(4) == 0
                        && cell(5) == 0
                        && cell(170) <= 1,
                    "invalid R4300 fetch, zero register or latch"
                );
                if cell(72 + 12) & (1 << 26) == 0 {
                    ensure!(
                        (0..32).all(|i| cell(105 + 2 * i) == 0),
                        "wide R4300 FR=0 value"
                    );
                }
            }
            Self::Vu0 | Self::Vu1 => {
                let word = |i: usize| u64::from(cell(i)) | (u64::from(cell(i + 1)) << 32);
                let cost = word(6)
                    .checked_sub(word(4))
                    .context("VU0 raw pair clock reversed")?;
                let stalls = word(187)
                    .checked_add(word(189))
                    .context("VU0 stall overflow")?;
                let limit = if matches!(self, Self::Vu1) {
                    ensure!(
                        cell(191) <= 2
                            && cell(192) < 16384
                            && cell(192).is_multiple_of(8)
                            && (cell(191) == 0) == (word(8) == 0)
                            && (cell(191) == 0) == (word(193) == 0)
                            && word(193) <= word(201)
                            && word(195) <= word(201)
                            && word(198) <= word(201)
                            && (word(195) != 0 || cell(197) == 0)
                            && (word(198) != 0 || cell(200) == 0),
                        "invalid VU1 invocation or observed VIF1 publication"
                    );
                    16384
                } else {
                    4096
                };
                ensure!(
                    pc < limit
                        && pc.is_multiple_of(8)
                        && cell(3) <= 2
                        && (cell(1) >> 31 == 1) == (cell(3) == 1)
                        && cell(16) <= 1
                        && cell(17) <= 2
                        && cell(18) == 0
                        && cell(19) == 0
                        && cell(20) == 0
                        && cell(21) == 0x3f800000
                        && cell(146) == 0
                        && cell(146 + 26) == pc
                        && cost > stalls
                        && (cell(3) != 1 || word(189) == 0)
                        && (word(8) != 0 || word(10) == 0)
                        && word(4) >= word(10),
                    "invalid VU0 pair decode, cycle or register"
                );
            }
            Self::Iop => ensure!(
                cell(2) <= 1 && cell(3) == 0,
                "invalid IOP native delay flag or zero register"
            ),
            Self::EmotionEngine => {
                ensure!(
                    pc % 4 == 0 && cell(4) <= 1 && cell(1) == 0 && cell(3) == 0 && cell(5) == 0,
                    "invalid EE fetch or delay slot"
                );
                ensure!(
                    (71..=142).all(|i| cell(2 * i + 1) == 0),
                    "invalid EE narrow register"
                );
            }
            Self::Sh4 => {
                ensure!(
                    pc % 2 == 0
                        && cell(1) <= 0xffff
                        && cell(2) <= 2
                        && (cell(2) == 2 || cell(3) == cell(4)),
                    "invalid SH-4 fetch or slot state"
                );
            }
        }
        Ok(pc)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub rows: u64,
    pub ordinal: u64,
    pub tick: u64,
}

pub fn header(schema: Schema, bytes: &[u8]) -> Result<Header> {
    ensure!(
        bytes.len() >= HEADER_BYTES + 4 * schema.cells() && bytes.len() <= MAX_BYTES,
        "instruction block size outside bounds"
    );
    ensure!(
        bytes[..4] == *b"EIB1"
            && u16::from_le_bytes(bytes[4..6].try_into()?) as usize == schema.cells(),
        "instruction block format or width mismatch"
    );
    let h = Header {
        rows: u16::from_le_bytes(bytes[6..8].try_into()?).into(),
        ordinal: u64::from_le_bytes(bytes[8..16].try_into()?),
        tick: u64::from_le_bytes(bytes[16..24].try_into()?),
    };
    ensure!(
        (1..=MAX_ROWS).contains(&h.rows) && h.ordinal.checked_add(h.rows).is_some(),
        "instruction block count or ordinal overflow"
    );
    ensure!(
        bytes.len() >= HEADER_BYTES + 4 * schema.cells() + 2 * (h.rows as usize - 1),
        "impossible instruction block row count"
    );
    Ok(h)
}

fn varint(input: &mut &[u8]) -> Result<u64> {
    let mut val = 0;
    for i in 0..10 {
        let (&b, rest) = input
            .split_first()
            .context("truncated instruction block varint")?;
        *input = rest;
        ensure!(i != 9 || b <= 1, "instruction block varint overflow");
        val |= u64::from(b & 127) << (7 * i);
        if b < 128 {
            ensure!(i == 0 || b != 0, "noncanonical instruction block varint");
            return Ok(val);
        }
    }
    unreachable!()
}

/// Reconstruct full LE architectural cells and call the consumer exactly once per opcode.
/// No heap allocation or storage proportional to the declared instruction count.
pub fn decode(
    schema: Schema,
    bytes: &[u8],
    mut row: impl FnMut(u64, u64, u32, &[u8]) -> Result<()>,
) -> Result<Header> {
    let h = header(schema, bytes)?;
    let cells = schema.cells();
    let mut storage = [0u8; MAX_CELLS * 4];
    let state = &mut storage[..4 * cells];
    state.copy_from_slice(&bytes[HEADER_BYTES..HEADER_BYTES + 4 * cells]);
    let mut input = &bytes[HEADER_BYTES + 4 * cells..];
    let mut tick = h.tick;
    for i in 0..h.rows {
        if i != 0 {
            tick = tick
                .checked_add(varint(&mut input)?)
                .context("instruction block clock overflow")?;
            let changes = varint(&mut input)?;
            ensure!(
                changes <= cells as u64,
                "too many instruction block changes"
            );
            let mut next = 0;
            for _ in 0..changes {
                let gap = varint(&mut input)?;
                ensure!(
                    gap < (cells - next) as u64,
                    "instruction block change outside cell bank"
                );
                let index = next + gap as usize;
                let xor = u32::try_from(varint(&mut input)?)
                    .context("instruction block XOR exceeds u32")?;
                ensure!(xor != 0, "noncanonical unchanged instruction block cell");
                let start = index * 4;
                let old = u32::from_le_bytes(state[start..start + 4].try_into()?);
                state[start..start + 4].copy_from_slice(&(old ^ xor).to_le_bytes());
                next = index + 1;
            }
        }
        row(h.ordinal + i, tick, schema.validate(state)?, state)?;
    }
    ensure!(input.is_empty(), "trailing instruction block data");
    Ok(h)
}

pub(crate) fn cpu_for_system(class: &str, system: &str) -> Result<&'static str> {
    Ok(match (class, system) {
        ("pcfx_v810_instruction_block", "pcfx") => "v810",
        ("xbox_x86_instruction_block", "xbox") => "i386",
        ("dolphin_ppc_instruction_block", "gamecube") => "gekko",
        ("dolphin_ppc_instruction_block", "wii") => "broadway",
        ("ps2_vu0_micro_block", "ps2") => "vu0",
        ("ps2_vu1_micro_block", "ps2") => "vu1",
        ("ps2_iop_instruction_block", "ps2") => "iop",
        ("ps2_ee_instruction_block", "ps2") => "ee",
        ("dreamcast_sh4_instruction_block", "dc" | "dreamcast") => "sh4",
        _ => anyhow::bail!("instruction block CPU/system mismatch"),
    })
}

#[cfg(test)]
#[path = "instruction_block_tests.rs"]
mod tests;
