//! Compare native integer register banks across adjacent pre-dispatch coordinates.
use super::{number, Context, EventEnvelope, Result, Serialize, Word};
use anyhow::ensure;

#[derive(Serialize)]
struct RegisterChange {
    index: usize,
    before: String,
    after: String,
}

struct Registers {
    bytes: usize,
    values: [u128; 32],
}

impl Registers {
    fn from_event(e: &EventEnvelope) -> Result<Self> {
        let mut values = [0; 32];
        let bytes = match e.class.as_str() {
            "psp_allegrex_instruction" => {
                let mut bank = [0; 128];
                hex::decode_to_slice(
                    e.payload["gpr_le"]
                        .as_str()
                        .context("missing Allegrex integer bank")?,
                    &mut bank,
                )?;
                for (value, bytes) in values.iter_mut().zip(bank.as_chunks::<4>().0) {
                    *value = u32::from_le_bytes(*bytes).into();
                }
                4
            }
            "psx_cpu_instruction" | "n64_r4300_instruction" => {
                let (prefix, bytes) = if e.class == "psx_cpu_instruction" {
                    ("gpr", 4)
                } else {
                    ("r", 8)
                };
                for (i, value) in values.iter_mut().enumerate() {
                    *value = number(e, &format!("{prefix}{i}"))?.into();
                }
                bytes
            }
            _ => anyhow::bail!("unrecognized MIPS register bank"),
        };
        Ok(Self { bytes, values })
    }

    fn changes(&self, next: &Self) -> Vec<RegisterChange> {
        let width = self.bytes * 2;
        self.values
            .iter()
            .zip(&next.values)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(index, (a, b))| RegisterChange {
                index,
                before: format!("{a:0width$x}"),
                after: format!("{b:0width$x}"),
            })
            .collect()
    }
}

#[derive(Serialize)]
pub(in crate::bundle) struct Point {
    #[serde(skip)]
    registers: Registers,
    ordinal: u64,
    epoch: u64,
    tick: u64,
    pc: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    physical_address: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delay_slot: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch_delay: Option<u32>,
}

impl Point {
    pub(in crate::bundle) fn ee(
        ordinal: u64,
        epoch: u64,
        tick: u64,
        pc: u32,
        state: &[u8],
    ) -> Self {
        // EIB1 stores PC, opcode and delay flag as three 64-bit fields before the 32 GPRs.
        let (pairs, _) = state[24..24 + 32 * 16].as_chunks::<16>();
        let values = std::array::from_fn(|i| u128::from_le_bytes(pairs[i]));
        Self {
            registers: Registers { bytes: 16, values },
            ordinal,
            epoch,
            tick,
            pc,
            physical_address: None,
            delay_slot: Some(state[16] != 0),
            branch_delay: None,
        }
    }

    fn read(e: &EventEnvelope, pc: u32, ordinal: u64) -> Result<Self> {
        Ok(Self {
            registers: Registers::from_event(e)?,
            ordinal,
            epoch: number(e, "epoch")?,
            tick: e.clock.tick,
            pc,
            physical_address: e.payload["physical_address"].as_u64(),
            delay_slot: e.payload["delay_slot"].as_bool(),
            branch_delay: e.payload["branch_delay"]
                .as_u64()
                .map(u32::try_from)
                .transpose()?,
        })
    }
}

#[derive(Serialize)]
pub(in crate::bundle) struct Dispatch {
    #[serde(flatten)]
    word: Word,
    at: Point,
    following_dispatches: Vec<Point>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gpr_changes_to_next_dispatch: Option<Vec<RegisterChange>>,
}

pub(in crate::bundle) struct Selection {
    wanted: Option<u64>,
    address: u64,
    selected: Option<Dispatch>,
}

impl Selection {
    pub(in crate::bundle) fn new(wanted: Option<u64>, address: u64) -> Self {
        Self {
            wanted,
            address,
            selected: None,
        }
    }

    pub(in crate::bundle) fn observe(
        &mut self,
        e: &EventEnvelope,
        pc: u32,
        decode: impl FnOnce() -> Result<Word>,
    ) -> Result<()> {
        if self.wanted.is_none() {
            return Ok(());
        }
        let ordinal = number(e, "ordinal")?;
        self.observe_row(ordinal, pc, || Point::read(e, pc, ordinal), decode)
    }

    pub(in crate::bundle) fn observe_row(
        &mut self,
        ordinal: u64,
        pc: u32,
        point: impl FnOnce() -> Result<Point>,
        decode: impl FnOnce() -> Result<Word>,
    ) -> Result<()> {
        if let Some(s) = &mut self.selected {
            if s.following_dispatches.len() < 2 {
                let next = point()?;
                if s.following_dispatches.is_empty() {
                    ensure!(
                        s.at.ordinal.checked_add(1) == Some(next.ordinal)
                            && s.at.epoch == next.epoch,
                        "MIPS successor crosses a native ordinal or epoch gap"
                    );
                    s.gpr_changes_to_next_dispatch = Some(s.at.registers.changes(&next.registers));
                }
                s.following_dispatches.push(next);
            }
        } else if self.wanted == Some(ordinal) {
            ensure!(
                u64::from(pc) == self.address,
                "selected dispatch PC differs from requested address"
            );
            self.selected = Some(Dispatch {
                word: decode()?,
                at: point()?,
                following_dispatches: Vec::new(),
                gpr_changes_to_next_dispatch: None,
            });
        }
        Ok(())
    }

    pub(in crate::bundle) fn finish(self) -> Result<Option<Dispatch>> {
        ensure!(
            self.wanted.is_none() || self.selected.is_some(),
            "selected dispatch ordinal outside recorded interval"
        );
        Ok(self.selected)
    }
}
