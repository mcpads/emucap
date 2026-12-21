//! R4300 interpreter coordinates sampled at the two native parks of an RSP window.
use super::{event::EventEnvelope, instruction_trace::number};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};

pub(crate) const VI_FENCE: &str = "n64_rsp_r4300_vi_fence";
pub(crate) const FENCE: &str = "n64_rsp_r4300_fence";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Position {
    pub epoch: u64,
    pub next_ordinal: u64,
    pub count_tick: u64,
    pub dispatch_tick: u64,
    pub pc: u64,
    pub opcode: u64,
    pub lle_tasks: u64,
}
impl Position {
    pub(crate) fn write(self, payload: &mut Value) {
        payload["r4300_epoch"] = json!(self.epoch);
        payload["r4300_next_ordinal"] = json!(self.next_ordinal);
        payload["r4300_count_tick"] = json!(self.count_tick);
        payload["r4300_dispatch_tick"] = json!(self.dispatch_tick);
        payload["r4300_pc"] = json!(self.pc);
        payload["r4300_opcode"] = json!(self.opcode);
    }

    pub(super) fn read(event: &EventEnvelope, at_ipl3: bool) -> Result<Self> {
        let point = Self {
            epoch: number(event, "r4300_epoch")?,
            next_ordinal: number(event, "r4300_next_ordinal")?,
            count_tick: number(event, "r4300_count_tick")?,
            dispatch_tick: number(event, "r4300_dispatch_tick")?,
            pc: number(event, "r4300_pc")?,
            opcode: number(event, "r4300_opcode")?,
            lle_tasks: number(event, "lle_tasks")?,
        };
        ensure!(
            point.epoch > 0
                && point.pc.is_multiple_of(4)
                && point.dispatch_tick <= point.count_tick,
            "invalid R4300 position at RSP fence"
        );
        if at_ipl3 {
            ensure!(
                point.pc == 0xa4000040
                    && point.next_ordinal == 0
                    && point.count_tick == 0
                    && point.lle_tasks == 0,
                "RSP cold fence differs from first R4300 IPL3 position"
            );
        } else {
            ensure!(
                point.next_ordinal > 0,
                "rendered RSP fence has no previous R4300 dispatch"
            );
        }
        Ok(point)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub start: Position,
    pub end: Position,
}
impl Interval {
    pub(super) fn close(&mut self, end: Position) -> Result<()> {
        let start = self.start;
        ensure!(
            start.epoch == end.epoch
                && start.next_ordinal <= end.next_ordinal
                && start.count_tick <= end.count_tick
                && start.dispatch_tick <= end.dispatch_tick
                && start.lle_tasks <= end.lle_tasks,
            "R4300 coordinates or RSP tasks regressed"
        );
        if start.next_ordinal == end.next_ordinal {
            ensure!(
                (start.pc, start.opcode, start.dispatch_tick)
                    == (end.pc, end.opcode, end.dispatch_tick),
                "unchanged R4300 ordinal describes different instructions at RSP fences"
            );
        }
        self.end = end;
        Ok(())
    }
}

pub(super) fn observe(
    interval: &mut Option<Interval>,
    event: &EventEnvelope,
    cold: bool,
    closing: bool,
) -> Result<()> {
    let point = Position::read(event, cold && !closing)?;
    if closing {
        interval
            .as_mut()
            .context("missing opening RSP clock fence")?
            .close(point)?;
    } else {
        *interval = Some(Interval {
            start: point,
            end: point,
        });
    }
    Ok(())
}

pub(crate) const VI_JOINT_CLASSES: [&str; 7] = [
    "frame_boundary",
    "n64_rsp_instruction_block",
    "n64_rsp_r4300_vi_fence",
    "n64_rsp_task",
    "n64_rsp_task_vi_boundary",
    "n64_r4300_instruction_block",
    "frame_completed",
];
