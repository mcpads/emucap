//! Accepted Mega Drive MC68000 interrupts and executed RTEs between native service counters.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::{
    RecordingManifest, RecordingOrigin, RecordingRequest, RuntimeIdentity,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const ACCEPTED: &str = "md_interrupt_accepted";
pub const RTE: &str = "md_rte_return";
pub const FENCE: &str = "md_interrupt_service_fence";
const CPU: &str = "md_cpu_instruction";
const CPU_FENCE: &str = "md_instruction_fence";
const CLOCK: &str = "md.m68k_clock";
const SUPERVISOR: u64 = 0x2000;
const RTE_OPCODE: u64 = 0x4e73;
/// Interrupt entry costs 44 clock periods before the handler's first fetch.
const SERVICE_CLOCKS: u64 = 44;
const FRAME_SERVICES: u64 = 8192;

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    request: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let has = |id: &str| request.event_classes.iter().any(|c| c.id == id);
    if ![ACCEPTED, RTE, FENCE].into_iter().any(has) {
        return Ok(());
    }
    let required = [
        ACCEPTED,
        RTE,
        FENCE,
        CPU,
        CPU_FENCE,
        "frame_boundary",
        "frame_completed",
    ];
    ensure!(
        runtime.system == "md"
            && runtime.adapter_id == "mednafen"
            && matches!(
                origin,
                RecordingOrigin::ResetRelease | RecordingOrigin::NextFrameBoundary
            )
            && request.event_classes.len() == required.len()
            && required.into_iter().all(has),
        "MD interrupt service archive requires the 68000 interval, both service classes, their fence and a reset or frame origin"
    );
    ensure!(
        request.event_filters.is_empty()
            && request.event_arming.is_empty()
            && request.poll_replay.is_none()
            && request.warmup_frames == 0
            && request.start_on.is_none()
            && request.stop_on.is_none()
            && request.initial_state.is_none()
            && request.save_start.is_none(),
        "MD interrupt service archive requires an unfiltered window without extra actions"
    );
    Ok(())
}

pub(super) fn selected(m: &RecordingManifest) -> Result<bool> {
    validate_request(&m.runtime, &m.request, m.scope.origin)?;
    Ok(m.request.event_classes.iter().any(|c| c.id == ACCEPTED))
}

/// Native counter spans covered by one window, with accepted interrupts counted by level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub first_accepted: u64,
    pub end_accepted: u64,
    pub first_return: u64,
    pub end_return: u64,
    /// Accepted interrupts at levels 1 through 7.
    pub levels: [u64; 7],
}

impl Interval {
    fn empty(first_accepted: u64, first_return: u64) -> Self {
        Self {
            first_accepted,
            end_accepted: first_accepted,
            first_return,
            end_return: first_return,
            levels: [0; 7],
        }
    }

    pub(super) fn start(self) -> Self {
        Self::empty(self.first_accepted, self.first_return)
    }

    pub(super) fn extend(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.end_accepted == other.first_accepted && self.end_return == other.first_return,
            "MD interrupt service count differs across seam"
        );
        self.end_accepted = other.end_accepted;
        self.end_return = other.end_return;
        for (total, window) in self.levels.iter_mut().zip(other.levels) {
            *total = total
                .checked_add(window)
                .context("MD interrupt level count overflow")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Phase {
    #[default]
    Before,
    CpuOpen,
    Armed,
    ServiceClosed,
    Closed,
}

/// The CPU state the next dispatch or accepted interrupt must show after a service.
struct Resume {
    pc: u64,
    sr: u64,
    stack: Option<u64>,
}

#[derive(Clone, Copy)]
struct Dispatch {
    ordinal: u64,
    opcode: u64,
    sr: u64,
    stack: u64,
}

#[derive(Default)]
pub(super) struct Observed {
    phase: Phase,
    frame: Option<u64>,
    frame_services: u64,
    epoch: Option<u64>,
    next: u64,
    tick: u64,
    interval: Option<Interval>,
    resume: Option<Resume>,
    last: Option<Dispatch>,
}

impl Observed {
    fn resumes(&mut self, pc: u64, sr: u64, stack: Option<u64>) -> bool {
        self.resume.take().is_none_or(|expected| {
            expected.pc == pc
                && expected.sr == sr
                && expected
                    .stack
                    .zip(stack)
                    .is_none_or(|(expected, actual)| expected == actual)
        })
    }

    pub(super) fn observe(&mut self, e: &EventEnvelope, hash: Option<&mut Sha256>) -> Result<()> {
        let n = |key| number(e, key);
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(
                    self.frame.is_none() && matches!(self.phase, Phase::Before | Phase::Armed),
                    "MD interrupt service unexpected frame boundary"
                );
                self.frame = Some(e.frame);
                self.frame_services = 0;
                return Ok(());
            }
            "frame_completed" => {
                ensure!(
                    self.frame.take() == Some(e.frame)
                        && matches!(self.phase, Phase::Armed | Phase::Closed),
                    "MD interrupt service frame completed outside its interval"
                );
                return Ok(());
            }
            _ => {}
        }
        ensure!(
            self.frame == Some(e.frame) && e.clock.domain == CLOCK,
            "MD interrupt service frame or clock differs"
        );
        let epoch = n("epoch")?;
        ensure!(
            epoch > 0 && self.epoch.replace(epoch).is_none_or(|old| old == epoch),
            "MD interrupt service native epoch changed"
        );
        match e.class.as_str() {
            CPU_FENCE if e.payload["closing"] == false => {
                ensure!(
                    self.phase == Phase::Before && e.sequence == 1,
                    "MD interrupt service opening CPU fence out of order"
                );
                self.next = n("ordinal")?;
                self.tick = e.clock.tick;
                self.phase = Phase::CpuOpen;
            }
            FENCE => {
                let (accepted, returns) = (n("accepted")?, n("returns")?);
                ensure!(
                    n("next_cpu_ordinal")? == self.next,
                    "MD interrupt service fence CPU ordinal differs"
                );
                if e.payload["closing"] == false {
                    ensure!(
                        self.phase == Phase::CpuOpen
                            && e.sequence == 2
                            && self.tick == e.clock.tick,
                        "MD interrupt service opening fences differ"
                    );
                    self.interval = Some(Interval::empty(accepted, returns));
                    self.phase = Phase::Armed;
                } else {
                    ensure!(
                        self.phase == Phase::Armed
                            && self.resume.is_none()
                            && self.interval.is_some_and(|i| {
                                i.end_accepted == accepted && i.end_return == returns
                            })
                            && self.tick <= e.clock.tick,
                        "MD interrupt service closing count or pending resume differs"
                    );
                    self.tick = e.clock.tick;
                    self.phase = Phase::ServiceClosed;
                }
            }
            CPU_FENCE => {
                ensure!(
                    self.phase == Phase::ServiceClosed
                        && n("ordinal")? == self.next
                        && self.tick == e.clock.tick,
                    "MD interrupt service closing CPU fence differs"
                );
                self.phase = Phase::Closed;
            }
            CPU => {
                let dispatch = Dispatch {
                    ordinal: n("ordinal")?,
                    opcode: n("opcode")?,
                    sr: n("sr")?,
                    stack: n("a7")?,
                };
                ensure!(
                    self.phase == Phase::Armed
                        && dispatch.ordinal == self.next
                        && e.clock.tick >= self.tick,
                    "MD interrupt service CPU stream out of order"
                );
                ensure!(
                    self.resumes(n("pc")?, dispatch.sr, Some(dispatch.stack)),
                    "MD dispatch differs from the state its interrupt service left"
                );
                self.last = Some(dispatch);
                self.next = self
                    .next
                    .checked_add(1)
                    .context("MD CPU ordinal overflow")?;
                self.tick = e.clock.tick;
            }
            ACCEPTED | RTE => {
                ensure!(
                    self.frame_services < FRAME_SERVICES,
                    "MD interrupt service native per-frame capacity exceeded"
                );
                self.frame_services += 1;
                ensure!(
                    self.phase == Phase::Armed,
                    "MD interrupt service outside its interval"
                );
                let end = n("end_tick")?;
                ensure!(
                    end == e.clock.tick && end >= self.tick,
                    "MD interrupt service clock differs"
                );
                if e.class == ACCEPTED {
                    self.accepted(e)?;
                } else {
                    self.returned(e)?;
                }
                self.tick = end;
                if let Some(hash) = hash {
                    let mut payload = e.payload.clone();
                    payload
                        .as_object_mut()
                        .context("missing MD interrupt service fields")?
                        .remove("epoch");
                    payload.sort_all_objects();
                    hash.update(b"emucap-md-interrupt-service-v1\0");
                    hash.update(serde_json::to_vec(&(&e.class, e.frame, end, payload))?);
                    hash.update(b"\n");
                }
            }
            _ => anyhow::bail!("unexpected MD interrupt service class"),
        }
        Ok(())
    }

    fn accepted(&mut self, e: &EventEnvelope) -> Result<()> {
        let n = |key| number(e, key);
        let (level, vector, frame) = (n("level")?, n("vector")?, n("frame")?);
        let (saved, handler) = (n("saved_sr")?, n("handler_sr")?);
        let pc = n("pc")?;
        ensure!(
            n("next_cpu_ordinal")? == self.next,
            "MD accepted interrupt outside its next CPU dispatch"
        );
        let interval = self
            .interval
            .as_mut()
            .context("missing MD interrupt service opening fence")?;
        ensure!(
            n("index")? == interval.end_accepted,
            "MD accepted interrupt index differs from independent count"
        );
        ensure!(
            (1..=7).contains(&level)
                && vector <= 255
                && saved <= 0xffff
                && (level == 7 || (saved >> 8) & 7 < level)
                && handler == (saved & 0x00ff) | SUPERVISOR | (level << 8)
                && e.clock.tick.checked_sub(n("start_tick")?) == Some(SERVICE_CLOCKS)
                && pc <= u64::from(u32::MAX)
                && n("handler_pc")? <= u64::from(u32::MAX)
                && frame <= u64::from(u32::MAX),
            "MD accepted interrupt level, status, clock or address differs"
        );
        interval.end_accepted = interval
            .end_accepted
            .checked_add(1)
            .context("MD accepted interrupt count overflow")?;
        interval.levels[level as usize - 1] += 1;
        let interrupted_stack = (saved & SUPERVISOR != 0).then_some((frame + 6) & 0xffff_ffff);
        ensure!(
            self.resumes(pc, saved, interrupted_stack),
            "MD accepted interrupt differs from the state the preceding service left"
        );
        self.resume = Some(Resume {
            pc: n("handler_pc")?,
            sr: handler,
            stack: Some(frame),
        });
        Ok(())
    }

    fn returned(&mut self, e: &EventEnvelope) -> Result<()> {
        let n = |key| number(e, key);
        let (frame, restored) = (n("frame")?, n("restored_sr")?);
        let interval = self
            .interval
            .as_mut()
            .context("missing MD interrupt service opening fence")?;
        ensure!(
            n("index")? == interval.end_return,
            "MD RTE index differs from independent count"
        );
        let last = self.last.context("MD RTE without a dispatched opcode")?;
        ensure!(
            self.resume.is_none()
                && self.next == last.ordinal + 1
                && n("cpu_ordinal")? == last.ordinal
                && last.opcode == RTE_OPCODE
                && n("sr")? == last.sr
                && last.sr & SUPERVISOR != 0
                && frame == last.stack
                && restored <= 0xffff
                && n("return_pc")? <= u64::from(u32::MAX),
            "MD RTE completion differs from its dispatched opcode"
        );
        interval.end_return = interval
            .end_return
            .checked_add(1)
            .context("MD RTE count overflow")?;
        self.resume = Some(Resume {
            pc: n("return_pc")?,
            sr: restored,
            stack: (restored & SUPERVISOR != 0).then_some((frame + 6) & 0xffff_ffff),
        });
        Ok(())
    }

    pub(super) fn result(&self, origin: RecordingOrigin) -> Result<Interval> {
        let span = self
            .interval
            .context("MD interrupt service opening fence missing")?;
        ensure!(
            self.frame.is_none()
                && self.phase == Phase::Closed
                && (origin != RecordingOrigin::ResetRelease
                    || (span.first_accepted == 0 && span.first_return == 0 && self.next > 0)),
            "MD interrupt service endpoint or reset counter missing"
        );
        Ok(span)
    }
}

#[cfg(test)]
#[path = "md_irq_tests.rs"]
mod tests;
