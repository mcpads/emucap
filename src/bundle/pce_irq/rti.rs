//! Native completed RTIs. The stack bytes can originate from software, including BRK.
use super::{number, EventEnvelope, RecordingOrigin, CLOCK, CPU, CPU_FENCE};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(super) const EVENT: &str = "pce_rti_return";
pub(super) const FENCE: &str = "pce_rti_return_fence";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Position {
    ordinal: u64,
    tick: u64,
    pc: u64,
    sp: u64,
    p: u64,
    stack_mpr: u64,
    speed: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Action {
    position: Position,
    irq: bool,
}

impl Position {
    fn check(self, action: Action) -> Result<()> {
        let mut expected = self;
        let mut observed = action.position;
        ensure!(
            observed.tick >= expected.tick,
            "PCE RTI continuation clock regressed"
        );
        observed.tick = expected.tick;
        if action.irq {
            expected.p &= !0x10;
        } // hardware pushes P with B clear
        ensure!(
            observed == expected,
            "PCE RTI continuation differs from restored CPU state"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub first_completed: u64,
    pub end_completed: u64,
    pub first_action: Option<Action>,
    pub trailing_return: Option<Position>,
}
impl Interval {
    pub(super) fn empty(first: u64) -> Self {
        Self {
            first_completed: first,
            end_completed: first,
            first_action: None,
            trailing_return: None,
        }
    }
    pub(super) fn extend(&mut self, rhs: Self) -> Result<()> {
        ensure!(
            self.end_completed == rhs.first_completed,
            "PCE RTI completed count differs across seam"
        );
        self.end_completed = rhs.end_completed;
        if let Some(action) = rhs.first_action {
            if let Some(ret) = self.trailing_return {
                ret.check(action)?;
            }
            self.first_action.get_or_insert(action);
            self.trailing_return = rhs.trailing_return;
        }
        Ok(())
    }
    fn action(&mut self, action: Action) -> Result<()> {
        self.first_action.get_or_insert(action);
        if let Some(prev) = self.trailing_return.take() {
            prev.check(action)?;
        }
        Ok(())
    }
}
#[derive(Default, PartialEq)]
enum Phase {
    #[default]
    Before,
    IrqOpened,
    Armed,
    ReturnClosed,
    IrqClosed,
}
#[derive(Default)]
pub(super) struct Observed {
    phase: Phase,
    count_in_frame: u64,
    interval: Option<Interval>,
    opcode: Option<Position>,
    closing_tick: Option<u64>,
}
impl Observed {
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        frame: Option<u64>,
        epoch: Option<u64>,
        next: u64,
        tick: u64,
        hash: Option<&mut Sha256>,
    ) -> Result<()> {
        let id = e.class.as_str();
        let n = |k| number(e, k);
        match self.phase {
            Phase::IrqOpened => ensure!(
                id == FENCE && e.payload["closing"] == false,
                "PCE RTI opening fences separated"
            ),
            Phase::ReturnClosed => ensure!(
                id == super::FENCE && e.payload["closing"] == true,
                "PCE RTI closing fences separated"
            ),
            _ => (),
        }
        if self.opcode.is_some() {
            ensure!(id == EVENT, "PCE RTI opcode has no matching completion");
        }
        match id {
            "frame_boundary" => self.count_in_frame = 0,
            super::FENCE if e.payload["closing"] == false => {
                ensure!(self.phase == Phase::Before, "PCE RTI opening order differs");
                self.phase = Phase::IrqOpened;
            }
            FENCE | EVENT => {
                ensure!(
                    frame == Some(e.frame)
                        && e.clock.domain == CLOCK
                        && epoch == Some(n("epoch")?)
                        && e.clock.tick >= tick
                        && n("next_cpu_ordinal")? == next,
                    "PCE RTI frame, epoch, clock or dispatch ordinal differs"
                );
                if id == EVENT {
                    self.complete(e, hash)?;
                } else if e.payload["closing"] == false {
                    ensure!(
                        self.phase == Phase::IrqOpened && e.sequence == 3 && e.clock.tick == tick,
                        "PCE RTI opening fences differ"
                    );
                    self.interval = Some(Interval::empty(n("completed")?));
                    self.phase = Phase::Armed;
                } else {
                    ensure!(
                        self.phase == Phase::Armed
                            && self
                                .interval
                                .context("missing PCE RTI opening")?
                                .end_completed
                                == n("completed")?,
                        "PCE RTI closing completed count differs"
                    );
                    self.closing_tick = Some(e.clock.tick);
                    self.phase = Phase::ReturnClosed;
                }
            }
            super::FENCE => {
                ensure!(
                    self.phase == Phase::ReturnClosed && self.closing_tick == Some(e.clock.tick),
                    "PCE RTI closing fence order or clock differs"
                );
                self.phase = Phase::IrqClosed;
            }
            CPU | super::EVENT => {
                ensure!(
                    self.phase == Phase::Armed,
                    "PCE RTI stream outside its fences"
                );
                let irq = id == super::EVENT;
                let pos = Position {
                    ordinal: next,
                    tick: if irq { n("start_tick")? } else { e.clock.tick },
                    pc: n("pc")?,
                    sp: n(if irq { "sp" } else { "s" })?,
                    p: n(if irq { "pushed_p" } else { "p" })?,
                    speed: n("speed")?,
                    stack_mpr: n(if irq { "stack_mpr" } else { "mpr1" })?,
                };
                self.interval
                    .as_mut()
                    .context("missing PCE RTI opening")?
                    .action(Action { position: pos, irq })?;
                if !irq && n("opcode")? == 0x40 {
                    let bank = number(e, &format!("mpr{}", pos.pc >> 13))?;
                    ensure!(
                        pos.pc <= 0xffff
                            && bank <= 255
                            && n("physical")? == (bank << 13) | (pos.pc & 0x1fff),
                        "PCE RTI opcode physical fetch differs from MPR"
                    );
                    self.opcode = Some(pos);
                }
            }
            CPU_FENCE if e.payload["closing"] == true => ensure!(
                self.phase == Phase::IrqClosed,
                "PCE RTI closing CPU fence order differs"
            ),
            _ => {}
        }
        Ok(())
    }
    fn complete(&mut self, e: &EventEnvelope, hash: Option<&mut Sha256>) -> Result<()> {
        let op = self
            .opcode
            .take()
            .context("PCE RTI return without actual opcode")?;
        let n = |k| number(e, k);
        let owner = Position {
            ordinal: n("cpu_ordinal")?,
            tick: n("start_tick")?,
            pc: n("pc")?,
            sp: n("sp")?,
            p: n("p")?,
            stack_mpr: n("stack_mpr")?,
            speed: n("speed")?,
        };
        ensure!(
            op == owner
                && op.speed <= 1
                && op.sp <= 255
                && op.p <= 255
                && op.stack_mpr <= 255
                && op.ordinal.checked_add(1) == Some(n("next_cpu_ordinal")?),
            "PCE RTI opcode owner or native coordinates differ"
        );
        let (p, lo, hi) = (n("popped_p")?, n("popped_lo")?, n("popped_hi")?);
        ensure!(
            p <= 255
                && lo <= 255
                && hi <= 255
                && n("restored_p")? == p
                && n("restored_pc")? == (hi << 8) | lo
                && n("restored_sp")? == (op.sp + 3) & 255,
            "PCE RTI three stack pops differ from restored PC, S or P"
        );
        ensure!(
            e.clock.tick == n("end_tick")?
                && e.clock
                    .tick
                    .checked_sub(op.tick)
                    .is_some_and(|d| d >= if op.speed == 1 { 21 } else { 84 }),
            "PCE RTI service clock differs"
        );
        let span = self.interval.as_mut().context("missing PCE RTI opening")?;
        ensure!(
            self.phase == Phase::Armed
                && self.count_in_frame < 32768
                && n("index")? == span.end_completed,
            "PCE RTI completion index or frame limit differs"
        );
        self.count_in_frame += 1;
        span.end_completed = span
            .end_completed
            .checked_add(1)
            .context("PCE RTI counter overflow")?;
        span.trailing_return = Some(Position {
            ordinal: n("next_cpu_ordinal")?,
            tick: e.clock.tick,
            pc: n("restored_pc")?,
            sp: n("restored_sp")?,
            p,
            stack_mpr: op.stack_mpr,
            speed: op.speed,
        });
        if let Some(hash) = hash {
            let mut payload = e.payload.clone();
            payload
                .as_object_mut()
                .context("missing PCE RTI fields")?
                .remove("epoch");
            payload.sort_all_objects();
            hash.update(b"emucap-pce-completed-rti-v1\0");
            hash.update(serde_json::to_vec(&(
                CLOCK,
                e.frame,
                e.clock.tick,
                payload,
            ))?);
            hash.update(b"\n");
        }
        Ok(())
    }
    pub(super) fn result(&self, origin: RecordingOrigin) -> Result<Interval> {
        let span = self.interval.context("missing PCE RTI opening")?;
        ensure!(
            self.phase == Phase::IrqClosed
                && self.opcode.is_none()
                && (origin != RecordingOrigin::ResetRelease || span.first_completed == 0),
            "PCE RTI endpoint or reset counter missing"
        );
        Ok(span)
    }
}

#[cfg(test)]
#[path = "rti_tests.rs"]
mod tests;
