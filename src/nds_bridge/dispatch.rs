//! Native DeSmuME NDT1 positions and little-endian interpreter records.
use crate::live::dispatch_recording::{self as archive, Fence};
use serde_json::{json, Value};

pub(super) const ROW_BYTES: usize = 220;
pub(super) type Row = [u8; ROW_BYTES];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum View {
    Arm9,
    Arm7,
    Joint,
}
impl View {
    pub fn mask(self) -> u8 {
        match self {
            Self::Arm9 => 1,
            Self::Arm7 => 2,
            Self::Joint => 3,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Position {
    pub frame: u64,
    pub epoch: u64,
    pub global: u64,
    pub ordinal: [u64; 2],
    pub tick: [u64; 2],
}
impl Position {
    pub fn parse(raw: &str, finished: bool) -> archive::Result<(Self, u64)> {
        let fields = raw
            .split_ascii_whitespace()
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(archive::protocol)?;
        if fields.len() != 7 + usize::from(finished) {
            return Err(archive::protocol("invalid NDT1 frame fence length"));
        }
        Ok((
            Self::from_words(&fields[..7])?,
            fields.get(7).copied().unwrap_or(0),
        ))
    }

    pub(super) fn from_words(fields: &[u64]) -> archive::Result<Self> {
        if fields.len() != 7 {
            return Err(archive::protocol("missing DS scheduler coordinates"));
        }
        let position = Self {
            frame: fields[0],
            epoch: fields[1],
            global: fields[2],
            ordinal: [fields[3], fields[5]],
            tick: [fields[4], fields[6]],
        };
        if position.ordinal[0].checked_add(position.ordinal[1]) != Some(position.global) {
            return Err(archive::protocol(
                "NDT1 scheduler and CPU ordinal sums differ",
            ));
        }
        Ok(position)
    }
    pub fn fence(self, view: View) -> Fence {
        let (ordinal, tick) = match view {
            View::Arm9 => (self.ordinal[0], self.tick[0]),
            View::Arm7 => (self.ordinal[1], self.tick[1]),
            View::Joint => (self.global, self.global),
        };
        Fence {
            frame: self.frame,
            epoch: self.epoch,
            ordinal,
            tick,
        }
    }
}

pub(super) fn coordinates(row: &Row) -> (u64, u64, u64) {
    let u = |i| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
    (u(0), u(8), u(16))
}

pub(super) fn registers(row: &Row) -> archive::Result<Value> {
    let u = |i: usize| u32::from_le_bytes(row[24 + i * 4..28 + i * 4].try_into().unwrap());
    let width = u(2);
    let cpsr = u(19);
    let spsr_valid = u(21);
    if !matches!(width, 2 | 4)
        || (width == 2) != (cpsr & 0x20 != 0)
        || (width == 2 && u(1) > 65535)
        || spsr_valid != u32::from(matches!(cpsr & 31, 0x11 | 0x12 | 0x13 | 0x17 | 0x1b))
        || (spsr_valid == 0 && u(20) != 0)
    {
        return Err(archive::protocol(
            "NDT1 row has invalid opcode width, Thumb state or SPSR",
        ));
    }
    let mut payload = json!({"pc":u(0),"opcode":u(1),"width":width,"cpsr":cpsr,
        "spsr":u(20),"spsr_valid":spsr_valid==1});
    for index in 0..16 {
        payload[format!("r{index}")] = json!(u(3 + index));
    }
    for (index, bank) in ["usr", "fiq"].iter().enumerate() {
        for j in 0..7 {
            payload[format!("r{}_{}", 8 + j, bank)] = json!(u(22 + 7 * index + j));
        }
    }
    for (index, bank) in ["svc", "irq", "abt", "und"].iter().enumerate() {
        payload[format!("r13_{bank}")] = json!(u(36 + index * 2));
        payload[format!("r14_{bank}")] = json!(u(37 + index * 2));
    }
    for (index, bank) in ["fiq", "svc", "irq", "abt", "und"].iter().enumerate() {
        payload[format!("spsr_{bank}")] = json!(u(44 + index));
    }
    Ok(payload)
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
