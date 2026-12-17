//! Accepted HuC6280 hardware IRQs bracketed by native service and opcode counters.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::{
    RecordingManifest, RecordingOrigin, RecordingRequest, RuntimeIdentity,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

mod rti;

const EVENT: &str = "pce_accepted_irq";
const FENCE: &str = "pce_accepted_irq_fence";
const CPU: &str = "pce_cpu_instruction";
const CPU_FENCE: &str = "pce_instruction_fence";
const CLOCK: &str = "pce.master_clock";

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    request: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let has = |id: &str| request.event_classes.iter().any(|c| c.id == id);
    let returns = has(rti::EVENT) || has(rti::FENCE);
    if !has(EVENT) && !has(FENCE) && !returns {
        return Ok(());
    }
    let required = [
        EVENT,
        FENCE,
        CPU,
        CPU_FENCE,
        "frame_boundary",
        "frame_completed",
    ];
    let complete_classes = required.into_iter().all(has)
        && if returns {
            request.event_classes.len() == 8 && has(rti::EVENT) && has(rti::FENCE)
        } else {
            request.event_classes.len() == 6
        };
    ensure!(
        runtime.system == "pce" && runtime.adapter_id == "mednafen" &&
        runtime.content.bytes > 0 && runtime.content.sha256.as_deref()
            .is_some_and(|s| super::publish::valid_hex_digest(s,32)) &&
        matches!(origin, RecordingOrigin::ResetRelease | RecordingOrigin::NextFrameBoundary) &&
        complete_classes,
        "PCE IRQ archive requires identified HuCard media, the complete CPU/IRQ or CPU/IRQ/RTI class set and reset or frame origin"
    );
    ensure!(
        request.event_filters.is_empty()
            && request.event_arming.is_empty()
            && request.input_movie.is_none()
            && request.poll_replay.is_none()
            && request.warmup_frames == 0
            && request.start_on.is_none()
            && request.stop_on.is_none()
            && request.initial_state.is_none()
            && request.save_start.is_none(),
        "PCE IRQ archive requires an unfiltered neutral window without extra actions"
    );
    Ok(())
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Selection {
    Off,
    Irq,
    IrqAndReturns,
}
pub(super) fn selected(m: &RecordingManifest) -> Result<Selection> {
    validate_request(&m.runtime, &m.request, m.scope.origin)?;
    Ok(
        if m.request.event_classes.iter().any(|c| c.id == rti::EVENT) {
            Selection::IrqAndReturns
        } else if m.request.event_classes.iter().any(|c| c.id == EVENT) {
            Selection::Irq
        } else {
            Selection::Off
        },
    )
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub first_accepted: u64,
    pub end_accepted: u64,
    pub irq1: u64,
    pub irq2: u64,
    pub timer: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returns: Option<rti::Interval>,
}
impl Interval {
    pub(super) fn empty(first: u64) -> Self {
        Self {
            first_accepted: first,
            end_accepted: first,
            irq1: 0,
            irq2: 0,
            timer: 0,
            returns: None,
        }
    }
    pub(super) fn start(self) -> Self {
        let mut result = Self::empty(self.first_accepted);
        result.returns = self
            .returns
            .map(|span| rti::Interval::empty(span.first_completed));
        result
    }
    pub(super) fn extend(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.end_accepted == other.first_accepted,
            "PCE IRQ acceptance count differs across seam"
        );
        match (&mut self.returns, other.returns) {
            (Some(total), Some(window)) => total.extend(window)?,
            (None, None) => (),
            _ => anyhow::bail!("PCE RTI coverage changed at campaign seam"),
        }
        self.end_accepted = other.end_accepted;
        self.irq1 = self
            .irq1
            .checked_add(other.irq1)
            .context("PCE IRQ1 count overflow")?;
        self.irq2 = self
            .irq2
            .checked_add(other.irq2)
            .context("PCE IRQ2 count overflow")?;
        self.timer = self
            .timer
            .checked_add(other.timer)
            .context("PCE timer count overflow")?;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Phase {
    #[default]
    Before,
    CpuOpen,
    Armed,
    IrqClosed,
    Closed,
}
#[derive(Debug, PartialEq)]
struct Handler {
    tick: u64,
    pc: u64,
    s: u64,
    p: u64,
    mpr1: u64,
    mpr7: u64,
    speed: u64,
}

#[derive(Default)]
pub(super) struct Observed {
    returns: Option<rti::Observed>,
    phase: Phase,
    frame: Option<u64>,
    frame_services: u64,
    epoch: Option<u64>,
    next: u64,
    tick: u64,
    interval: Option<Interval>,
    handler: Option<Handler>,
}

impl Observed {
    pub(super) fn observe_selected(
        &mut self,
        selection: Selection,
        e: &EventEnvelope,
        hash: Option<&mut Sha256>,
    ) -> Result<()> {
        if selection == Selection::Off {
            return Ok(());
        }
        if selection == Selection::IrqAndReturns {
            self.returns.get_or_insert_with(rti::Observed::default);
        }
        self.observe(e, hash)
    }
    pub(super) fn receipt(
        &self,
        selection: Selection,
        origin: RecordingOrigin,
    ) -> Result<Option<Interval>> {
        (selection != Selection::Off)
            .then(|| self.result(origin))
            .transpose()
    }
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        mut hash: Option<&mut Sha256>,
    ) -> Result<()> {
        if let Some(returns) = &mut self.returns {
            returns.observe(
                e,
                self.frame,
                self.epoch,
                self.next,
                self.tick,
                hash.as_deref_mut(),
            )?;
            if matches!(e.class.as_str(), rti::EVENT | rti::FENCE) {
                self.tick = e.clock.tick;
                return Ok(());
            }
        }
        let n = |key| number(e, key);
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(
                    self.frame.is_none() && matches!(self.phase, Phase::Before | Phase::Armed),
                    "PCE IRQ unexpected frame boundary"
                );
                self.frame = Some(e.frame);
                self.frame_services = 0;
                return Ok(());
            }
            "frame_completed" => {
                ensure!(
                    self.frame.take() == Some(e.frame)
                        && matches!(self.phase, Phase::Armed | Phase::Closed),
                    "PCE IRQ frame completed outside CPU/IRQ interval"
                );
                return Ok(());
            }
            _ => {}
        }
        ensure!(
            self.frame == Some(e.frame) && e.clock.domain == CLOCK,
            "PCE IRQ frame or clock differs"
        );
        let epoch = n("epoch")?;
        ensure!(
            epoch > 0 && self.epoch.replace(epoch).is_none_or(|old| old == epoch),
            "PCE IRQ native epoch changed"
        );
        match e.class.as_str() {
            CPU_FENCE if e.payload["closing"] == false => {
                ensure!(
                    self.phase == Phase::Before && e.sequence == 1,
                    "PCE IRQ opening CPU fence out of order"
                );
                self.next = n("ordinal")?;
                self.tick = e.clock.tick;
                self.phase = Phase::CpuOpen;
            }
            FENCE => {
                let count = n("accepted")?;
                ensure!(
                    n("next_cpu_ordinal")? == self.next,
                    "PCE IRQ fence CPU ordinal differs"
                );
                if e.payload["closing"] == false {
                    ensure!(
                        self.phase == Phase::CpuOpen
                            && e.sequence == 2
                            && self.tick == e.clock.tick,
                        "PCE IRQ opening fences differ"
                    );
                    self.interval = Some(Interval::empty(count));
                    self.phase = Phase::Armed;
                } else {
                    ensure!(
                        self.phase == Phase::Armed
                            && self.handler.is_none()
                            && self.interval.is_some_and(|i| i.end_accepted == count)
                            && self.tick <= e.clock.tick,
                        "PCE IRQ closing count or final handler differs"
                    );
                    self.tick = e.clock.tick;
                    self.phase = Phase::IrqClosed;
                }
            }
            CPU_FENCE => {
                ensure!(
                    self.phase == Phase::IrqClosed
                        && n("ordinal")? == self.next
                        && self.tick == e.clock.tick,
                    "PCE IRQ closing CPU fence differs"
                );
                self.phase = Phase::Closed;
            }
            EVENT => {
                ensure!(
                    self.frame_services < 8192,
                    "PCE IRQ native per-frame capacity exceeded"
                );
                self.frame_services += 1;
                ensure!(
                    self.phase == Phase::Armed
                        && self.handler.is_none()
                        && n("next_cpu_ordinal")? == self.next,
                    "PCE IRQ service outside its next CPU dispatch"
                );
                let interval = self
                    .interval
                    .as_mut()
                    .context("missing PCE IRQ opening fence")?;
                ensure!(
                    n("index")? == interval.end_accepted,
                    "PCE IRQ service index differs from independent count"
                );
                let start = n("start_tick")?;
                let speed = n("speed")?;
                let sp = n("sp")?;
                let pushed = n("pushed_p")?;
                let p = n("handler_p")?;
                let end = n("end_tick")?;
                ensure!(
                    speed <= 1
                        && start >= self.tick
                        && end == e.clock.tick
                        && end
                            .checked_sub(start)
                            .is_some_and(|v| v >= if speed == 1 { 24 } else { 96 })
                        && n("pc")? <= 0xffff
                        && n("handler_pc")? <= 0xffff
                        && n("stack_mpr")? <= 255
                        && n("vector_mpr")? <= 255
                        && sp <= 255
                        && n("handler_sp")? == (sp.wrapping_sub(3) & 255)
                        && pushed <= 255
                        && pushed & 0x10 == 0
                        && p <= 255
                        && p & !0x10 == (pushed | 4) & !0x28,
                    "PCE IRQ service clock, stack, flags or address differs"
                );
                interval.end_accepted = interval
                    .end_accepted
                    .checked_add(1)
                    .context("PCE IRQ count overflow")?;
                match n("vector")? {
                    0xfff6 => interval.irq2 += 1,
                    0xfff8 => interval.irq1 += 1,
                    0xfffa => interval.timer += 1,
                    _ => anyhow::bail!("invalid hardware PCE IRQ vector"),
                }
                self.handler = Some(Handler {
                    tick: end,
                    pc: n("handler_pc")?,
                    s: n("handler_sp")?,
                    p,
                    mpr1: n("stack_mpr")?,
                    mpr7: n("vector_mpr")?,
                    speed,
                });
                self.tick = end;
                if let Some(hash) = hash {
                    let mut payload = e.payload.clone();
                    payload
                        .as_object_mut()
                        .context("missing PCE IRQ fields")?
                        .remove("epoch");
                    payload.sort_all_objects();
                    hash.update(b"emucap-pce-accepted-irq-v1\0");
                    hash.update(serde_json::to_vec(&(CLOCK, e.frame, end, payload))?);
                    hash.update(b"\n");
                }
            }
            CPU => {
                ensure!(
                    self.phase == Phase::Armed
                        && n("ordinal")? == self.next
                        && e.clock.tick >= self.tick,
                    "PCE IRQ CPU stream out of order"
                );
                if let Some(expected) = self.handler.take() {
                    let actual = Handler {
                        tick: e.clock.tick,
                        pc: n("pc")?,
                        s: n("s")?,
                        p: n("p")?,
                        mpr1: n("mpr1")?,
                        mpr7: n("mpr7")?,
                        speed: n("speed")?,
                    };
                    ensure!(
                        actual == expected,
                        "PCE IRQ entry differs from actual next handler dispatch"
                    );
                    let bank = number(e, &format!("mpr{}", actual.pc >> 13))?;
                    ensure!(
                        n("physical")? == (bank << 13) | (actual.pc & 0x1fff),
                        "PCE IRQ handler physical fetch differs from MPR"
                    );
                }
                self.next = self
                    .next
                    .checked_add(1)
                    .context("PCE CPU ordinal overflow")?;
                self.tick = e.clock.tick;
            }
            _ => anyhow::bail!("unexpected PCE IRQ class"),
        }
        Ok(())
    }
    pub(super) fn result(&self, origin: RecordingOrigin) -> Result<Interval> {
        let mut span = self.interval.context("PCE IRQ opening fence missing")?;
        ensure!(
            self.frame.is_none()
                && self.phase == Phase::Closed
                && (origin != RecordingOrigin::ResetRelease
                    || (span.first_accepted == 0 && self.next > 0)),
            "PCE IRQ endpoint or reset counter missing"
        );
        span.returns = self
            .returns
            .as_ref()
            .map(|r| r.result(origin))
            .transpose()?;
        Ok(span)
    }
}

#[cfg(test)]
#[path = "pce_irq_tests.rs"]
mod tests;
