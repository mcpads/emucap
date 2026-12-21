//! Verify the full R4300 lane against cxd4's independently sampled task owners.
use super::{
    event::EventEnvelope,
    instruction_block::{self, Schema},
    instruction_trace::number,
    n64_rsp_clock::Position,
    n64_rsp_tasks::{BOUNDARY, ROW, VI_BOUNDARY},
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

pub(crate) const BLOCK: &str = "n64_r4300_instruction_block";

#[derive(Copy, Clone, PartialEq, Eq)]
struct Dispatch {
    ordinal: u64,
    tick: u64,
    pc: u64,
    physical: u64,
    opcode: u64,
    slot: u64,
    status: u64,
}

#[derive(Default)]
pub(super) struct Observed {
    opening: Option<Position>,
    closing: Option<Position>,
    frame: Option<u64>,
    next: u64,
    tick: u64,
    last: Option<Dispatch>,
    owners: VecDeque<Dispatch>,
    pub(super) instructions: u64,
}

impl Observed {
    pub(super) fn observe(
        &mut self,
        event: &EventEnvelope,
        cold: bool,
        mut hash: Option<&mut Sha256>,
    ) -> Result<()> {
        match event.class.as_str() {
            BOUNDARY | VI_BOUNDARY if event.payload["closing"] == false => {
                let p = Position::read(event, cold && event.frame == 0)?;
                ensure!(self.frame.is_none(), "duplicate joint R4300 opening");
                self.frame = Some(event.frame);
                self.next = p.next_ordinal;
                self.tick = p.count_tick;
                self.opening = Some(p);
            }
            ROW => {
                ensure!(
                    self.frame == Some(event.frame)
                        && self.closing.is_none()
                        && self.owners.len() < 4096,
                    "RSP task outside joint R4300 window"
                );
                self.owners.push_back(Dispatch {
                    ordinal: number(event, "r4300_ordinal")?,
                    tick: number(event, "r4300_dispatch_tick")?,
                    pc: number(event, "r4300_pc")?,
                    physical: number(event, "r4300_physical")?,
                    opcode: number(event, "r4300_opcode")?,
                    slot: number(event, "r4300_delay_slot")?,
                    status: number(event, "r4300_status")?,
                });
            }
            BOUNDARY | VI_BOUNDARY => {
                let p = Position::read(event, false)?;
                ensure!(
                    self.frame == Some(event.frame) && self.closing.replace(p).is_none(),
                    "duplicate or misplaced joint R4300 closing"
                );
            }
            BLOCK => {
                let open = self.opening.context("missing joint R4300 opening")?;
                let end = self
                    .closing
                    .context("R4300 block before task ledger was sealed")?;
                let encoded = event.payload["block_hex"]
                    .as_str()
                    .context("missing R4300 block")?;
                ensure!(
                    self.frame == Some(event.frame)
                        && number(event, "epoch")? == open.epoch
                        && encoded.len() <= 2 * instruction_block::MAX_BYTES,
                    "invalid joint R4300 block context"
                );
                let data = hex::decode(encoded)?;
                let h = instruction_block::header(Schema::R4300, &data)?;
                ensure!(
                    h.ordinal == self.next
                        && h.ordinal == number(event, "ordinal")?
                        && h.tick == event.clock.tick
                        && h.rows == number(event, "rows")?
                        && h.ordinal + h.rows <= end.next_ordinal,
                    "joint R4300 block range differs"
                );
                if cold && h.ordinal == 0 {
                    super::instruction_trace::r4300_entry::check_first_block(event, open.opcode)?;
                }
                instruction_block::decode(Schema::R4300, &data, |ordinal, tick, pc, state| {
                    let cell = |i: usize| {
                        u32::from_le_bytes(state[i * 4..i * 4 + 4].try_into().unwrap()) as u64
                    };
                    let dispatch = Dispatch {
                        ordinal,
                        tick,
                        pc: u64::from(pc),
                        physical: cell(1),
                        opcode: cell(2),
                        slot: cell(3),
                        status: cell(72 + 12),
                    };
                    ensure!(
                        tick >= self.tick && tick <= end.count_tick,
                        "joint R4300 tick outside park"
                    );
                    while self.owners.front().is_some_and(|o| o.ordinal <= ordinal) {
                        ensure!(
                            self.owners.pop_front() == Some(dispatch),
                            "RSP task owner differs from joint R4300 dispatch"
                        );
                    }
                    if let Some(digest) = hash.as_deref_mut() {
                        digest.update(b"n64.r4300\0");
                        digest.update(ordinal.to_le_bytes());
                        digest.update(tick.to_le_bytes());
                        digest.update(state);
                    }
                    self.last = Some(dispatch);
                    self.tick = tick;
                    self.next = ordinal + 1;
                    Ok(())
                })?;
                self.instructions = self
                    .instructions
                    .checked_add(h.rows)
                    .context("joint R4300 count overflow")?;
            }
            "frame_completed" => {
                let end = self.closing.take().context("missing joint R4300 closing")?;
                let open = self.opening.take().context("missing joint R4300 opening")?;
                ensure!(
                    self.frame.take() == Some(event.frame)
                        && self.next == end.next_ordinal
                        && self.owners.is_empty(),
                    "missing R4300 dispatch or RSP task owner"
                );
                if end.next_ordinal > open.next_ordinal {
                    let last = self
                        .last
                        .as_ref()
                        .context("missing last joint R4300 dispatch")?;
                    ensure!(
                        (last.pc, last.opcode, last.tick)
                            == (end.pc, end.opcode, end.dispatch_tick),
                        "last joint R4300 dispatch differs from closing park"
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}
