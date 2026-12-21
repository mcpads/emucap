//! Interleaved R3000A dispatches and commits of the COP0 exception-entry and RFE paths.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::{
    RecordingManifest, RecordingOrigin, RecordingRequest, RuntimeIdentity,
};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
mod decode;
use decode::{Effect, Pipeline};
const CPU: &str = "psx_cpu_instruction";
const CPU_FENCE: &str = "psx_instruction_fence";
const EVENT: &str = "psx_cop0_transition";
const FENCE: &str = "psx_cop0_transition_fence";
pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    r: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let has = |id| r.event_classes.iter().any(|c| c.id == id);
    if !has(EVENT) && !has(FENCE) {
        return Ok(());
    }
    let complete = r.event_classes.len() == 6
        && [
            EVENT,
            FENCE,
            CPU,
            CPU_FENCE,
            "frame_boundary",
            "frame_completed",
        ]
        .into_iter()
        .all(has);
    ensure!(
        runtime.system=="psx" && runtime.adapter_id=="mednafen" && complete
            && matches!(origin,RecordingOrigin::ResetRelease|RecordingOrigin::NextFrameBoundary)
            && r.event_filters.is_empty() && r.event_arming.is_empty() && r.warmup_frames==0
            && r.input_movie.is_none() && r.poll_replay.is_none()
            && r.start_on.is_none() && r.stop_on.is_none()
            && r.initial_state.is_none() && r.save_start.is_none(),
        "PSX exception coverage requires the complete unfiltered CPU/transition interval at reset or frame origin"
    );
    Ok(())
}
pub(super) fn selected(m: &RecordingManifest) -> Result<bool> {
    validate_request(&m.runtime, &m.request, m.scope.origin)?;
    Ok(m.request.event_classes.iter().any(|c| c.id == EVENT))
}
fn word(e: &EventEnvelope, k: &str) -> Result<u32> {
    Ok(number(e, k)?.try_into()?)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct Action {
    ordinal: u64,
    tick: u64,
    pipeline: Pipeline,
    sr: u32,
    epc: Option<u32>,
    cause: Option<u32>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct Destination {
    position: Action,
    from_rfe: bool,
}
impl Destination {
    fn check(self, a: Action) -> Result<()> {
        let p = self.position;
        ensure!(
            p.ordinal == a.ordinal && p.pipeline == a.pipeline && p.sr == a.sr && p.tick <= a.tick,
            "PSX exception continuation differs from post-transition coordinates"
        );
        match (a.epc, a.cause) {
            (Some(epc), Some(cause)) => ensure!(
                p.epc == Some(epc) && p.cause.is_some_and(|c| (c ^ cause) & !0xfc00 == 0),
                "PSX exception continuation EPC or CAUSE differs"
            ),
            (None, None) => ensure!(
                self.from_rfe,
                "PSX handler displaced immediately after masked entry"
            ),
            _ => bail!("invalid PSX continuation state"),
        };
        Ok(())
    }
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
struct RegisterSpan {
    required: Option<u32>,
    last: Option<u32>,
}
impl RegisterSpan {
    fn value(&mut self, v: u32, write: bool) -> Result<()> {
        if !write {
            ensure!(
                self.last.is_none_or(|old| old == v),
                "PSX unwritten TAR or BadVAddr changed"
            );
            if self.last.is_none() {
                self.required = Some(v);
            }
        }
        self.last = Some(v);
        Ok(())
    }
    fn extend(&mut self, rhs: Self) -> Result<()> {
        if let Some(v) = rhs.required {
            self.value(v, false)?;
        }
        if let Some(v) = rhs.last {
            self.last = Some(v);
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub first_index: u64,
    pub end_index: u64,
    pub instruction_exceptions: u64,
    pub interrupts: u64,
    pub fetch_faults: u64,
    pub rfes: u64,
    first_action: Option<Action>,
    trailing_destination: Option<Destination>,
    trailing_pipeline: Option<Pipeline>,
    tar: RegisterSpan,
    bad_address: RegisterSpan,
}
impl Interval {
    pub(super) fn start(self) -> Self {
        Self {
            first_index: self.first_index,
            end_index: self.first_index,
            ..Self::default()
        }
    }
    pub(super) fn extend(&mut self, rhs: Self) -> Result<()> {
        ensure!(
            self.end_index == rhs.first_index,
            "PSX transition count differs across campaign seam"
        );
        if let Some(a) = rhs.first_action {
            self.action(a)?;
            self.trailing_destination = rhs.trailing_destination;
            self.trailing_pipeline = rhs.trailing_pipeline;
        }
        self.tar.extend(rhs.tar)?;
        self.bad_address.extend(rhs.bad_address)?;
        self.end_index = rhs.end_index;
        self.instruction_exceptions += rhs.instruction_exceptions;
        self.interrupts += rhs.interrupts;
        self.fetch_faults += rhs.fetch_faults;
        self.rfes += rhs.rfes;
        Ok(())
    }
    fn action(&mut self, a: Action) -> Result<()> {
        if let Some(expected) = self.trailing_pipeline.take() {
            ensure!(
                expected == a.pipeline,
                "PSX next fetch PC, branch target or delay state differs from preceding dispatch"
            );
        }
        if let Some(p) = self.trailing_destination.take() {
            p.check(a)?;
        }
        self.first_action.get_or_insert(a);
        Ok(())
    }
}
#[derive(Debug, Clone, Copy)]
struct Dispatch {
    action: Action,
    opcode: u32,
    successor: Pipeline,
    effect: Option<Effect>,
}
impl Dispatch {
    fn read(e: &EventEnvelope) -> Result<Self> {
        let w = |k| word(e, k);
        let opcode = w("opcode")?;
        let sr = w("sr")?;
        let register = |shift: u32| word(e, &format!("gpr{}", (opcode >> shift) & 31));
        let rs = register(21)?;
        let rt = register(16)?;
        let pipeline = Pipeline {
            pc: w("pc")?,
            next_pc: w("next_pc")?,
            delay: w("branch_delay")?,
        };
        Ok(Self {
            action: Action {
                ordinal: number(e, "ordinal")?,
                tick: e.clock.tick,
                pipeline,
                sr,
                epc: Some(w("epc")?),
                cause: Some(w("cause")?),
            },
            opcode,
            successor: Pipeline::after(opcode, pipeline.next_pc, rs, rt),
            effect: decode::effect(opcode, sr, rs, rt),
        })
    }
}
#[derive(Default, PartialEq)]
enum Phase {
    #[default]
    Before,
    CpuOpen,
    Open,
    TransitionClosed,
    Closed,
}
#[derive(Default)]
pub(super) struct Observed {
    interval: Option<Interval>,
    phase: Phase,
    frame: Option<u64>,
    epoch: Option<u64>,
    next: u64,
    tick: u64,
    frame_events: u32,
    last: Option<Dispatch>,
}
impl Observed {
    pub(super) fn observe(&mut self, e: &EventEnvelope, guest: Option<&mut Sha256>) -> Result<()> {
        let n = |k| number(e, k);
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(
                    self.frame.replace(e.frame).is_none()
                        && matches!(self.phase, Phase::Before | Phase::Open),
                    "PSX exception frame boundary out of order"
                );
                self.frame_events = 0;
                return Ok(());
            }
            "frame_completed" => {
                ensure!(
                    self.frame.take() == Some(e.frame)
                        && matches!(self.phase, Phase::Open | Phase::Closed),
                    "PSX exception frame closed without fences"
                );
                return Ok(());
            }
            _ => (),
        }
        ensure!(
            self.frame == Some(e.frame)
                && e.clock.domain == "psx.cpu_clock"
                && e.clock.tick >= self.tick,
            "PSX transition clock or active frame differs"
        );
        let epoch = n("epoch")?;
        ensure!(
            epoch > 0 && self.epoch.replace(epoch).is_none_or(|p| p == epoch),
            "PSX transition epoch changed"
        );
        let closing = e.payload["closing"].as_bool();
        let tick = e.clock.tick;
        match e.class.as_str() {
            CPU_FENCE if closing == Some(false) => {
                ensure!(
                    self.phase == Phase::Before && e.sequence == 1,
                    "PSX opening CPU fence out of order"
                );
                self.next = n("ordinal")?;
                self.phase = Phase::CpuOpen;
            }
            FENCE if closing == Some(false) => {
                ensure!(
                    self.phase == Phase::CpuOpen
                        && e.sequence == 2
                        && self.next == n("next_cpu_ordinal")?
                        && self.tick == tick,
                    "PSX transition opening fence differs"
                );
                let i = n("count")?;
                self.interval = Some(Interval {
                    first_index: i,
                    end_index: i,
                    ..Default::default()
                });
                self.phase = Phase::Open;
            }
            CPU => {
                self.require_no_effect()?;
                let d = Dispatch::read(e)?;
                ensure!(
                    self.phase == Phase::Open
                        && d.action.ordinal == self.next
                        && d.action.pipeline.pc & 3 == 0
                        && matches!(d.action.pipeline.delay, 0 | 2 | 3),
                    "PSX dispatch PC, ordinal or delay differs"
                );
                self.interval
                    .as_mut()
                    .context("missing PSX opening")?
                    .action(d.action)?;
                self.interval.as_mut().unwrap().trailing_pipeline = Some(d.successor);
                self.last = Some(d);
                self.next = self
                    .next
                    .checked_add(1)
                    .context("PSX dispatch counter overflow")?;
            }
            EVENT => {
                ensure!(
                    self.phase == Phase::Open
                        && n("next_cpu_ordinal")? == self.next
                        && self.frame_events < 32768
                        && n("tick")? == tick,
                    "PSX exception outside interval, native budget or dispatch cursor"
                );
                self.transition(e)?;
                self.frame_events += 1;
                if let Some(h) = guest {
                    h.update(b"psx-cop0-transition-v1\0");
                    h.update(e.frame.to_le_bytes());
                    // The epoch identifies a local reset or restore and has already
                    // been checked against both fences for this window.
                    let mut payload = e.payload.clone();
                    payload.sort_all_objects();
                    payload
                        .as_object_mut()
                        .context("expected PSX transition fields")?
                        .remove("epoch");
                    h.update(serde_json::to_vec(&payload)?);
                }
            }
            FENCE if closing == Some(true) => {
                self.require_no_effect()?;
                let count = n("count")?;
                ensure!(
                    self.phase == Phase::Open
                        && self.next == n("next_cpu_ordinal")?
                        && self.interval.is_some_and(|i| i.end_index == count),
                    "PSX independent transition or dispatch closing count differs"
                );
                self.phase = Phase::TransitionClosed;
            }
            CPU_FENCE if closing == Some(true) => {
                ensure!(
                    self.phase == Phase::TransitionClosed
                        && self.next == n("ordinal")?
                        && self.tick == tick,
                    "PSX closing CPU fence differs"
                );
                self.phase = Phase::Closed;
            }
            _ => bail!("unexpected PSX transition event"),
        }
        self.tick = tick;
        Ok(())
    }
    fn require_no_effect(&self) -> Result<()> {
        ensure!(
            self.last.is_none_or(|d| d.effect.is_none()),
            "PSX dispatched trapping instruction or RFE lacks native transition"
        );
        Ok(())
    }
    fn transition(&mut self, e: &EventEnvelope) -> Result<()> {
        let n = |k| number(e, k);
        let w = |k| word(e, k);
        let kind = w("kind")?;
        let code = w("code")?;
        let op = w("opcode")?;
        let pc = w("pc")?;
        let next_pc = w("next_pc")?;
        let delay = w("branch_delay")?;
        let sr = w("sr_before")?;
        let after = w("sr_after")?;
        let cause = w("cause")?;
        let epc = w("epc")?;
        let tar = w("tar")?;
        let bad = w("bad_address")?;
        let handler = w("handler")?;
        let fetch = n("fetch_tick")?;
        let tick = e.clock.tick;
        let span = self
            .interval
            .as_mut()
            .context("missing PSX transition opening")?;
        ensure!(
            span.end_index == n("index")? && matches!(delay, 0 | 2 | 3) && fetch <= tick,
            "PSX transition index, fetch tick or branch delay differs"
        );
        span.end_index = span
            .end_index
            .checked_add(1)
            .context("PSX transition index overflow")?;
        if kind == 0 || kind == 3 {
            let d = self
                .last
                .take()
                .context("PSX transition lacks immediately preceding executed opcode")?;
            ensure!(
                d.action.ordinal.checked_add(1) == Some(self.next)
                    && (
                        d.action.pipeline.pc,
                        d.opcode,
                        d.action.sr,
                        d.action.pipeline.delay,
                        d.action.pipeline.next_pc,
                        d.action.tick
                    ) == (pc, op, sr, delay, next_pc, fetch),
                "PSX transition owner PC/opcode, SR, delay, cursor or fetch tick differs"
            );
            match d.effect {
 Some(Effect::Entry(c)) if kind==0&&c==code=>(),
 Some(Effect::Address(c,a)) if kind==0&&c==code&&a==bad=>(),
 Some(Effect::Rfe) if kind==3=>ensure!(d.action.epc==Some(epc)&&d.action.cause==Some(cause),"PSX RFE changed EPC or CAUSE"),
 _=>bail!("PSX transition effect differs from actual opcode, operands or effective address")}
            if kind == 0 {
                ensure!(
                    d.action.cause.is_some_and(|c| c & 0xff00 == cause & 0xff00),
                    "PSX exception changed pending bits"
                );
            }
        } else {
            ensure!(
                self.last
                    .is_none_or(|d| d.effect.is_none() && d.action.pipeline.next_pc == pc),
                "PSX undispatched exception PC differs from preceding dispatch"
            );
            let action = Action {
                ordinal: self.next,
                tick: if kind == 2 { tick } else { fetch },
                pipeline: Pipeline { pc, next_pc, delay },
                sr,
                epc: None,
                cause: None,
            };
            span.action(action)?;
            self.last = None;
        }
        ensure!(
            if kind == 2 {
                fetch == 0 && op == 0 && pc & 3 != 0 && bad == pc && code == 4
            } else {
                pc & 3 == 0
            },
            "PSX unaligned fetch or displaced opcode differs"
        );
        if kind == 3 {
            ensure!(
                code == 0 && handler == 0 && after == ((sr & !15) | ((sr >> 2) & 15)),
                "PSX RFE status pop or sentinel differs"
            );
            span.rfes += 1;
        } else {
            ensure!(
                matches!(kind, 0..=2)
                    && after == ((sr & !63) | ((sr << 2) & 63))
                    && handler
                        == (if sr & (1 << 22) != 0 {
                            0xbfc00180
                        } else {
                            0x80000080
                        })
                    && epc
                        == (if delay & 2 != 0 {
                            pc.wrapping_sub(4)
                        } else {
                            pc
                        })
                    && (delay & 2 == 0 || tar == next_pc)
                    && cause == (cause & 0xff00 | code << 2 | delay << 30 | (op << 2) & 0x30000000),
                "PSX exception SR, vector, EPC, TAR or CAUSE differs"
            );
            match kind {
                0 => span.instruction_exceptions += 1,
                1 => {
                    ensure!(
                        code == 0
                            && fetch >= self.tick
                            && op >> 26 != 18
                            && sr & 1 != 0
                            && sr & cause & 0xff00 != 0,
                        "PSX interrupt mask, displaced opcode or code differs"
                    );
                    span.interrupts += 1;
                }
                _ => span.fetch_faults += 1,
            }
        }
        span.tar.value(tar, kind != 3 && delay & 2 != 0)?;
        span.bad_address
            .value(bad, kind != 3 && matches!(code, 4 | 5))?;
        span.trailing_pipeline = None;
        span.trailing_destination = Some(Destination {
            from_rfe: kind == 3,
            position: Action {
                ordinal: self.next,
                tick,
                pipeline: Pipeline::sequential(if kind == 3 { next_pc } else { handler }),
                sr: after,
                epc: Some(epc),
                cause: Some(cause),
            },
        });
        Ok(())
    }
    pub(super) fn result(&self, origin: RecordingOrigin) -> Result<Interval> {
        let i = self.interval.context("missing PSX exception interval")?;
        ensure!(
            self.phase == Phase::Closed
                && self.frame.is_none()
                && (origin != RecordingOrigin::ResetRelease
                    || (i.first_index == 0
                        && i.first_action.is_some_and(|a| a.ordinal == 0
                            && a.tick == 0
                            && a.pipeline == Pipeline::sequential(0xbfc00000)
                            && a.epc == Some(0))
                        && i.tar.required.unwrap_or(0) == 0
                        && i.bad_address.required.unwrap_or(0) == 0)),
            "PSX transition window incomplete or invalid reset baseline"
        );
        Ok(i)
    }
}

#[cfg(test)]
#[path = "psx_exception_tests.rs"]
mod tests;
