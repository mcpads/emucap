//! GBA CPU exceptions recorded after the pipeline commits an IRQ entry or CPSR-restoring return.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::{
    RecordingManifest, RecordingOrigin, RecordingRequest, RuntimeIdentity,
};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

const BLOCK: &str = "gba_arm7tdmi_irq_block";
const FENCE: &str = "gba_arm7tdmi_irq_fence";
const CPU: &str = "gba_arm7tdmi_dispatch";
const CPU_FENCE: &str = "mesen_instruction_counter_fence";
const ROW: usize = 65;
const FRAME_ROWS: u64 = 32768;

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    req: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let has = |id| req.event_classes.iter().any(|c| c.id == id);
    if !has(BLOCK) && !has(FENCE) {
        return Ok(());
    }
    ensure!(runtime.system == "gba" && runtime.adapter_id == "mesen2-live"
        && matches!(origin, RecordingOrigin::LaunchFirstInstruction | RecordingOrigin::NextFrameBoundary)
        && req.event_classes.len() == 6
        && [BLOCK,FENCE,CPU,CPU_FENCE,"frame_boundary","frame_completed"].into_iter().all(has)
        && req.warmup_frames == 0 && req.event_arming.is_empty() && req.event_filters.is_empty()
        && req.input_movie.is_none() && req.poll_replay.is_none() && req.start_on.is_none()
        && req.stop_on.is_none() && req.initial_state.is_none() && req.save_start.is_none(),
        "GBA IRQ coverage requires a full unfiltered CPU/transition interval at launch or frame origin");
    Ok(())
}
pub(super) fn selected(m: &RecordingManifest) -> Result<bool> {
    validate_request(&m.runtime, &m.request, m.scope.origin)?;
    Ok(m.request.event_classes.iter().any(|c| c.id == BLOCK))
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, Serialize)]
pub struct Position {
    pub count: u64,
    pub fetches: u64,
    pub epoch: u64,
    pub tick: u64,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy, Serialize)]
pub struct Interval {
    pub opening: Position,
    pub closing: Position,
    pub accepted: u64,
    pub returned: u64,
    pub immediate_reentries: u64,
}
impl Interval {
    pub(super) fn start(self) -> Self {
        Self {
            closing: self.opening,
            accepted: 0,
            returned: 0,
            immediate_reentries: 0,
            ..self
        }
    }
    pub(super) fn extend(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.closing == other.opening,
            "GBA IRQ native fence seam differs"
        );
        self.closing = other.closing;
        self.accepted += other.accepted;
        self.returned += other.returned;
        self.immediate_reentries += other.immediate_reentries;
        Ok(())
    }
}
#[derive(Debug, Clone, Copy)]
struct Dispatch {
    tick: u64,
    pc: u32,
    opcode: u32,
    cpsr: u32,
    spsr_irq: u32,
    lr_irq: u32,
}
impl Dispatch {
    fn from_event(e: &EventEnvelope) -> Result<Self> {
        let field = |k| -> Result<u32> { Ok(number(e, k)?.try_into()?) };
        Ok(Self {
            tick: e.clock.tick,
            pc: field("pc")?,
            opcode: field("opcode")?,
            cpsr: field("cpsr")?,
            spsr_irq: field("spsr_irq")?,
            lr_irq: field("r14_irq")?,
        })
    }
}
// ARM7 condition field evaluated before dispatching the ARM instruction implementation.
fn condition_passes(opcode: u32, cpsr: u32) -> bool {
    let (n, z, c, v) = (
        cpsr >> 31 != 0,
        cpsr & (1 << 30) != 0,
        cpsr & (1 << 29) != 0,
        cpsr & (1 << 28) != 0,
    );
    let cond = opcode >> 28;
    let positive = match cond >> 1 {
        0 => z,
        1 => c,
        2 => n,
        3 => v,
        4 => c && !z,
        5 => n == v,
        6 => !z && n == v,
        _ => true,
    };
    positive != (cond & 1 != 0)
}

#[derive(Debug, Clone, Copy)]
struct Transition {
    sequence: u64,
    tick: u64,
    completion: u64,
    ordinal: u64,
    pc: u32,
    interrupted: u32,
    dest: u32,
    opcode: u32,
    before: u32,
    after: u32,
    spsr: u32,
    lr: u32,
    kind: u8,
}
impl Transition {
    fn decode(b: &[u8; ROW]) -> Self {
        let q = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let d = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        Self {
            sequence: q(0),
            tick: q(8),
            completion: q(16),
            ordinal: q(24),
            pc: d(32),
            interrupted: d(36),
            dest: d(40),
            opcode: d(44),
            before: d(48),
            after: d(52),
            spsr: d(56),
            lr: d(60),
            kind: b[64],
        }
    }
    fn owner(self) -> Result<u64> {
        match self.kind {
            0 => self
                .ordinal
                .checked_sub(1)
                .context("GBA IRQ acceptance lacks prior executed dispatch"),
            1 => Ok(self.ordinal),
            _ => bail!("unknown GBA IRQ transition kind"),
        }
    }
    fn check_owner(self, c: Dispatch) -> Result<()> {
        ensure!(
            (c.pc, c.opcode) == (self.pc, self.opcode)
                && c.tick <= self.tick
                && self.tick <= self.completion,
            "GBA IRQ owner PC/opcode or clock differs"
        );
        if self.kind == 0 {
            ensure!(
                self.dest == 0x18
                    && c.cpsr & self.before & 0x80 == 0
                    && self.before == self.spsr
                    && self.after == (self.before & !0xbf | 0x92)
                    && self.lr == self.interrupted.wrapping_add(4),
                "GBA IRQ entry vector, LR or saved status differs"
            );
        } else {
            let op = self.opcode;
            let dp = op & 0x0c10f000 == 0x0010f000
                && !(8..=11).contains(&((op >> 21) & 15))
                && (op & (1 << 25) != 0 || op & 0x90 != 0x90);
            // ARM7 substitutes a PC transfer and a 16-register address increment for an empty list.
            let list = op & 0xffff;
            let ldm = op & 0x0e500000 == 0x08500000 && (list & 0x8000 != 0 || list == 0);
            ensure!(
                self.interrupted == 0
                    && c.tick == self.tick
                    && self.before == c.cpsr
                    && self.before & 0x3f == 0x12
                    && self.spsr == c.spsr_irq
                    && self.lr == c.lr_irq
                    && self.after == self.spsr
                    && condition_passes(op, self.before)
                    && (dp || ldm),
                "GBA IRQ return owner, status restoration or return opcode differs"
            );
            // SUBS pc,lr,#imm exposes both operands in the instruction and banked LR.
            // The core clears bit 0 when reloading the pipeline in either instruction set.
            if op & 0x0ffff000 == 0x025ef000 {
                let immediate = (op & 0xff).rotate_right(((op >> 8) & 15) * 2);
                ensure!(
                    self.dest == (c.lr_irq.wrapping_sub(immediate) & !1),
                    "GBA IRQ SUBS destination differs from banked LR minus immediate"
                );
            }
        }
        Ok(())
    }
    fn check_destination(self, next: Dispatch) -> Result<()> {
        ensure!(
            next.tick >= self.completion
                && (next.pc, next.cpsr) == (self.dest, self.after)
                && (self.kind != 0 || (next.lr_irq, next.spsr_irq) == (self.lr, self.spsr)),
            "GBA IRQ destination dispatch, clock or bank differs"
        );
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Observed {
    first: Option<Position>,
    previous: Option<Position>,
    active: Option<Position>,
    frame: Option<u64>,
    finished_frame: bool,
    in_blocks: bool,
    cpus: Vec<Dispatch>,
    transitions: Vec<Transition>,
    digest: Sha256,
    irq_count: u64,
    return_count: u64,
    next: u64,
    cpu_epoch: Option<u64>,
    cpu_tick: Option<u64>,
    first_cpu_fence: Option<(u64, u64)>,
}
impl Observed {
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        mut guest: Option<&mut Sha256>,
    ) -> Result<()> {
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(
                    self.frame.replace(e.frame).is_none(),
                    "nested GBA IRQ frame"
                );
                self.finished_frame = false;
                self.in_blocks = false;
            }
            "frame_completed" => {
                ensure!(
                    self.frame.take() == Some(e.frame) && self.finished_frame,
                    "GBA IRQ frame has no closing fence"
                );
            }
            CPU_FENCE => {
                let epoch = number(e, "epoch")?;
                ensure!(
                    self.cpu_epoch.replace(epoch).is_none_or(|x| x == epoch),
                    "GBA IRQ CPU epoch changed"
                );
                self.cpu_tick = Some(e.clock.tick);
                if e.payload["closing"] == false {
                    ensure!(
                        self.first_cpu_fence
                            .replace((e.frame, number(e, "native_count")?))
                            .is_none(),
                        "duplicate GBA IRQ opening CPU fence"
                    );
                } else {
                    ensure!(
                        self.finished_frame
                            && self
                                .previous
                                .is_some_and(|p| p.tick == e.clock.tick && p.epoch == epoch),
                        "GBA IRQ closing CPU fence differs"
                    );
                }
            }
            CPU => {
                ensure!(
                    self.active.is_some()
                        && self.frame == Some(e.frame)
                        && !self.in_blocks
                        && number(e, "ordinal")? == self.cpus.len() as u64
                        && Some(number(e, "epoch")?) == self.cpu_epoch,
                    "GBA IRQ CPU row outside its open interval"
                );
                ensure!(
                    self.cpus.len() < 100_000 && e.clock.tick >= self.active.unwrap().tick,
                    "GBA IRQ dispatch outside Mesen event limit or clock interval"
                );
                self.cpus.push(Dispatch::from_event(e)?);
            }
            FENCE => {
                let p = Position {
                    count: number(e, "count")?,
                    fetches: number(e, "fetches")?,
                    epoch: number(e, "epoch")?,
                    tick: e.clock.tick,
                };
                let closing = e.payload["closing"]
                    .as_bool()
                    .context("GBA IRQ closing flag missing")?;
                ensure!(
                    self.frame == Some(e.frame)
                        && !self.finished_frame
                        && Some(p.epoch) == self.cpu_epoch,
                    "GBA IRQ fence frame or epoch differs"
                );
                if !closing {
                    ensure!(
                        self.active.is_none()
                            && self.previous.is_none_or(|x| x == p)
                            && (self.first.is_some() || self.cpu_tick == Some(p.tick)),
                        "GBA IRQ opening fence differs"
                    );
                    self.first.get_or_insert(p);
                    self.active = Some(p);
                    self.next = p.count;
                } else {
                    let open = self
                        .active
                        .take()
                        .context("GBA IRQ closing without opening")?;
                    ensure!(
                        p.count == self.next
                            && p.fetches.checked_sub(self.first.unwrap().fetches)
                                == Some(self.cpus.len() as u64)
                            && p.tick >= open.tick
                            && self.cpus.last().is_none_or(|c| c.tick <= p.tick)
                            && self
                                .transitions
                                .last()
                                .is_none_or(|t| t.completion <= p.tick),
                        "GBA IRQ native transition or dispatch count differs"
                    );
                    self.previous = Some(p);
                    self.finished_frame = true;
                }
                ensure!(
                    e.payload["rows_sha256"] == hex::encode(self.digest.finalize_reset()),
                    "GBA IRQ raw row digest differs"
                );
            }
            BLOCK => {
                self.in_blocks = true;
                let open = self.active.context("GBA IRQ block outside native fences")?;
                let rows = number(e, "rows")?;
                let data = hex::decode(
                    e.payload["data"]
                        .as_str()
                        .context("missing GBA IRQ bytes")?,
                )?;
                ensure!(
                    self.frame == Some(e.frame)
                        && (1..=256).contains(&rows)
                        && data.len() == rows as usize * ROW
                        && number(e, "ordinal")? == self.next
                        && self.next - open.count + rows <= FRAME_ROWS
                        && self.transitions.len() as u64 + rows <= 2 * self.cpus.len() as u64,
                    "GBA IRQ block size, frame or ordinal differs"
                );
                self.digest.update(&data);
                let next_dispatch = self
                    .first
                    .context("GBA IRQ opening fence missing")?
                    .fetches
                    .checked_add(self.cpus.len() as u64)
                    .context("GBA IRQ dispatch ordinal overflow")?;
                for (i, raw) in data.as_chunks::<ROW>().0.iter().enumerate() {
                    let t = Transition::decode(raw);
                    ensure!(
                        t.owner()?
                            .checked_add(1)
                            .is_some_and(|after| after >= open.fetches && after <= next_dispatch)
                            && t.completion >= open.tick
                            && t.sequence == self.next
                            && (i != 0 || t.tick == e.clock.tick)
                            && self
                                .transitions
                                .last()
                                .is_none_or(|last| t.tick >= last.completion),
                        "GBA IRQ sequence or transition clock differs"
                    );
                    self.next = self.next.checked_add(1).context("GBA IRQ count overflow")?;
                    if t.kind == 0 {
                        self.irq_count += 1;
                    } else {
                        self.return_count += 1;
                    }
                    if let Some(h) = guest.as_deref_mut() {
                        h.update(b"gba-irq-transition-v1\0");
                        h.update(raw);
                    }
                    self.transitions.push(t);
                }
            }
            _ => bail!("unexpected GBA IRQ event {}", e.class),
        }
        Ok(())
    }
    pub(super) fn result(&self, origin: RecordingOrigin) -> Result<Interval> {
        let opening = self.first.context("GBA IRQ opening fence missing")?;
        let closing = self.previous.context("GBA IRQ closing fence missing")?;
        ensure!(
            self.frame.is_none()
                && self.active.is_none()
                && (origin != RecordingOrigin::LaunchFirstInstruction
                    || (self.first_cpu_fence == Some((0, 0))
                        && (opening.count, opening.fetches, opening.epoch) == (0, 0, 1))),
            "GBA IRQ open interval or invalid first launch counts"
        );
        let cpu = |id: u64| {
            id.checked_sub(opening.fetches)
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| self.cpus.get(i))
                .copied()
                .context("GBA IRQ owner or destination outside recorded dispatches")
        };
        let mut i = 0;
        let mut immediate_reentries = 0;
        while let Some(&t) = self.transitions.get(i) {
            let owner = t.owner()?;
            let c = cpu(owner)?;
            t.check_owner(c)?;
            if i > 0 {
                ensure!(
                    self.transitions[i - 1].owner()? < owner,
                    "GBA IRQ owner ordinal regressed or duplicated"
                );
            }
            let mut final_step = t;
            if let Some(&a) = self.transitions.get(i + 1) {
                if a.owner()? == owner {
                    ensure!(
                        t.kind == 1
                            && a.kind == 0
                            && (t.completion, t.dest, t.after) == (a.tick, a.interrupted, a.before),
                        "GBA IRQ immediate reentry differs from restored state"
                    );
                    a.check_owner(c)?;
                    immediate_reentries += 1;
                    final_step = a;
                    i += 1;
                }
            }
            final_step.check_destination(cpu(owner
                .checked_add(1)
                .context("GBA IRQ owner overflow")?)?)?;
            i += 1;
        }
        Ok(Interval {
            opening,
            closing,
            accepted: self.irq_count,
            returned: self.return_count,
            immediate_reentries,
        })
    }
}

#[cfg(test)]
#[path = "gba_irq_tests.rs"]
mod tests;
