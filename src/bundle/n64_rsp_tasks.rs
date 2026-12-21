//! Match cxd4 task spans to sealed per-field task, RSP dispatch and R4300 park counters.
use super::{
    event::EventEnvelope,
    instruction_trace::number,
    n64_rsp_clock::{Position, FENCE},
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

pub(crate) const ROW: &str = "n64_rsp_task";
pub(crate) const VI_BOUNDARY: &str = "n64_rsp_task_vi_boundary";
pub(crate) const BOUNDARY: &str = "n64_rsp_task_boundary";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Park {
    parent: Position,
    ordinal: u64,
    epoch: u64,
}
impl Park {
    fn read(e: &EventEnvelope, cold: bool) -> Result<Self> {
        let ordinal = number(e, "ordinal")?;
        ensure!(
            e.clock.tick == ordinal
                && number(e, "gfx_bypasses")? == 0
                && number(e, "audio_bypasses")? == 0,
            "invalid RSP task fence"
        );
        Ok(Self {
            parent: Position::read(e, cold)?,
            ordinal,
            epoch: number(e, "epoch")?,
        })
    }
}

#[derive(Default)]
pub(super) struct Observed {
    pub(super) records: u64,
    park: Option<Park>,
    active: Option<u64>,
    sealed: Option<u64>,
    next_task: u64,
    next_ordinal: u64,
    last_parent: Option<Position>,
}

impl Observed {
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        cold: bool,
        cpu_next: u64,
        hash: Option<&mut Sha256>,
    ) -> Result<()> {
        match e.class.as_str() {
            FENCE | super::n64_rsp_clock::VI_FENCE => {
                let closing = e.payload["closing"] == true;
                let park = Park::read(e, cold && !closing)?;
                if closing {
                    ensure!(
                        self.park == Some(park) && self.sealed == Some(e.frame),
                        "RSP task ledger differs from closing window"
                    );
                } else {
                    ensure!(self.park.is_none(), "duplicate RSP task window start");
                    self.park = Some(park);
                }
                return Ok(());
            }
            BOUNDARY | VI_BOUNDARY => {
                let opened = self.park.context("RSP task interval before window")?;
                let closing = e.payload["closing"] == true;
                let point = Park::read(e, cold && !closing && e.frame == 0)?;
                ensure!(
                    point.epoch == opened.epoch && point.ordinal == cpu_next,
                    "RSP task fence and decoded instruction frontier differ"
                );
                if closing {
                    ensure!(
                        self.active == Some(e.frame)
                            && self.next_ordinal == point.ordinal
                            && self.next_task == point.parent.lle_tasks
                            && point.parent.epoch == opened.parent.epoch,
                        "RSP task count or instruction span missing at rendered fence"
                    );
                    if let Some(last) = self.last_parent {
                        check_order(last, point.parent)?;
                    }
                    check_order(opened.parent, point.parent)?;
                    self.active = None;
                    self.sealed = Some(e.frame);
                    self.park = Some(point);
                } else {
                    ensure!(
                        self.active.is_none()
                            && self
                                .sealed
                                .is_none_or(|f| f.checked_add(1) == Some(e.frame))
                            && point == opened,
                        "RSP task field seam mismatch"
                    );
                    self.active = Some(e.frame);
                    self.next_task = point.parent.lle_tasks;
                    self.next_ordinal = point.ordinal;
                    self.last_parent = None;
                }
            }
            ROW => {
                let park = self.park.context("RSP task has no opening park")?;
                let first = number(e, "first_ordinal")?;
                let end = number(e, "end_ordinal")?;
                ensure!(
                    self.active == Some(e.frame)
                        && e.clock.tick == end
                        && end == cpu_next
                        && first == self.next_ordinal
                        && end >= first
                        && number(e, "task")? == self.next_task
                        && number(e, "epoch")? == park.epoch,
                    "RSP task has unexpected frame, sequence or dispatch range"
                );
                let pc = number(e, "r4300_pc")?;
                let phys = number(e, "r4300_physical")?;
                ensure!(
                    pc % 4 == 0
                        && phys <= 0x1ffffffc
                        && phys % 4 == 0
                        && ((pc >> 30) != 2 || (pc & 0x1fffffff) == phys),
                    "invalid R4300 fetch address at RSP task"
                );
                let parent = Position {
                    epoch: number(e, "r4300_epoch")?,
                    next_ordinal: number(e, "r4300_ordinal")?
                        .checked_add(1)
                        .context("R4300 ordinal overflow")?,
                    dispatch_tick: number(e, "r4300_dispatch_tick")?,
                    count_tick: number(e, "r4300_count_tick")?,
                    pc,
                    opcode: number(e, "r4300_opcode")?,
                    lle_tasks: self.next_task,
                };
                check_order(self.last_parent.unwrap_or(park.parent), parent)?;
                self.last_parent = Some(parent);
                self.next_task = self
                    .next_task
                    .checked_add(1)
                    .context("RSP task sequence overflow")?;
                self.next_ordinal = end;
                self.records = self
                    .records
                    .checked_add(1)
                    .context("RSP task record count overflow")?;
            }
            "frame_completed" => {
                ensure!(
                    self.active.is_none() && self.sealed == Some(e.frame),
                    "unsealed RSP task field"
                );
                return Ok(());
            }
            "n64_rsp_instruction" | "n64_rsp_instruction_block" => {
                ensure!(
                    self.active == Some(e.frame),
                    "RSP instruction outside task field"
                );
                return Ok(());
            }
            _ => return Ok(()),
        }
        if let Some(h) = hash {
            h.update(serde_json::to_vec(&(
                &e.class,
                e.frame,
                e.clock.tick,
                &e.payload,
            ))?);
            h.update(b"\n");
        }
        Ok(())
    }
}
fn check_order(a: Position, b: Position) -> Result<()> {
    let mut interval = super::n64_rsp_clock::Interval { start: a, end: a };
    ensure!(
        b.dispatch_tick <= b.count_tick,
        "RSP task enters before the observed R4300 dispatch"
    );
    interval.close(b)
}
