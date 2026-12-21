//! Instruction paths that call Exception or complete the RFE status pop in the native interpreter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    Entry(u32),
    Address(u32, u32),
    Rfe,
}
pub(super) fn effect(op: u32, sr: u32, rs: u32, rt: u32) -> Option<Effect> {
    use Effect::*;
    let major = op >> 26;
    let sub = (op >> 21) & 31;
    let function = op & 63;
    let rd = (op >> 11) & 31;
    let immediate = op as i16 as i32 as u32;
    let address = rs.wrapping_add(immediate);
    let cop = major & 3;
    let disabled = sr & (1 << (28 + cop)) == 0;
    match major {
        0 => match function {
            12 => Some(Entry(8)),
            13 => Some(Entry(9)),
            32 if (rs as i32).checked_add(rt as i32).is_none() => Some(Entry(12)),
            34 if (rs as i32).checked_sub(rt as i32).is_none() => Some(Entry(12)),
            0 | 2..=4 | 6..=9 | 16..=19 | 24..=27 | 32..=39 | 42 | 43 => None,
            _ => Some(Entry(10)),
        },
        8 if (rs as i32).checked_add(immediate as i32).is_none() => Some(Entry(12)),
        16 => match sub {
            0 | 4 if matches!(rd, 0 | 1 | 2 | 4 | 10) => Some(Entry(10)),
            2 | 6 => Some(Entry(10)),
            16..=31 => match op & 31 {
                16 => Some(Rfe),
                1 | 2 | 6 | 8 => Some(Entry(10)),
                _ => None,
            },
            _ => None,
        },
        17..=19 | 48 | 49 | 51 | 56 | 57 | 59 if disabled => Some(Entry(11)),
        33 | 37 if address & 1 != 0 => Some(Address(4, address)),
        35 | 48..=51 if address & 3 != 0 => Some(Address(4, address)),
        41 if address & 1 != 0 => Some(Address(5, address)),
        43 | 56..=59 if address & 3 != 0 => Some(Address(5, address)),
        20..=31 | 39 | 44 | 45 | 47 | 52..=55 | 60..=63 => Some(Entry(10)),
        _ => None,
    }
}

/// PC, pending PC and BDBT resulting from the interpreter's DO_BRANCH or OpDone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Pipeline {
    pub pc: u32,
    pub next_pc: u32,
    pub delay: u32,
}

impl Pipeline {
    pub(super) fn sequential(pc: u32) -> Self {
        Self {
            pc,
            next_pc: pc.wrapping_add(4),
            delay: 0,
        }
    }

    pub(super) fn after(op: u32, pc: u32, rs: u32, rt: u32) -> Self {
        let target = pc.wrapping_add(((op as i16 as i32) << 2) as u32);
        let major = op >> 26;
        let (taken, target) = match major {
            0 if matches!(op & 63, 8 | 9) => (true, rs),
            1 => (((rs as i32) < 0) != (op & (1 << 16) != 0), target),
            2 | 3 => (true, (pc & 0xf0000000) | ((op & 0x03ffffff) << 2)),
            4 => (rs == rt, target),
            5 => (rs != rt, target),
            6 => ((rs as i32) <= 0, target),
            7 => ((rs as i32) > 0, target),
            16..=19 if matches!((op >> 21) & 31, 8 | 12) => (op & (1 << 16) == 0, target),
            _ => return Self::sequential(pc),
        };
        Self {
            pc,
            next_pc: if taken { target } else { pc.wrapping_add(4) },
            delay: if taken { 3 } else { 2 },
        }
    }
}
