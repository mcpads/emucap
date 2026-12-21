//! Native accepted IRQ and SPSR-restoring return observations in joint interpreter order.
pub(crate) const EVENT: &str = "nds_irq_transition";
pub(crate) const FENCE: &str = "nds_irq_transition_fence";
pub(crate) const CLOCK: &str = "desmume.dispatch_order";
pub(crate) const FIELDS: [&str; 16] = [
    "sequence",
    "cpu_id",
    "kind",
    "global_ordinal",
    "local_ordinal",
    "cpu_tick",
    "pc",
    "destination_pc",
    "opcode",
    "cpsr_before",
    "cpsr_after",
    "spsr_irq",
    "lr_irq",
    "interrupt_flags",
    "interrupt_enable",
    "ime",
];

use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::RecordingManifest;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(super) fn selected(m: &RecordingManifest) -> Result<bool> {
    let has = |id: &str| m.request.event_classes.iter().any(|c| c.id == id);
    if !has(EVENT) && !has(FENCE) {
        return Ok(false);
    }
    let classes = [
        "frame_boundary",
        "frame_completed",
        "nds_scheduler_instruction",
        "nds_scheduler_instruction_fence",
        EVENT,
        FENCE,
    ];
    ensure!(
        m.runtime.system == "nds"
            && m.runtime.adapter_id == "desmume-nds-rust-gdb"
            && m.request.event_classes.len() == classes.len()
            && classes.iter().all(|id| has(id))
            && m.request.event_filters.is_empty(),
        "IRQ archive requires six unfiltered joint scheduler and IRQ classes"
    );
    Ok(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub first_sequence: u64,
    pub end_sequence: u64,
    pub accepted: [u64; 2],
    pub returned: [u64; 2],
}
impl Interval {
    pub(super) fn extend(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.end_sequence == other.first_sequence,
            "IRQ sequence seam differs"
        );
        self.end_sequence = other.end_sequence;
        for cpu in 0..2 {
            self.accepted[cpu] = self.accepted[cpu]
                .checked_add(other.accepted[cpu])
                .context("IRQ count overflow")?;
            self.returned[cpu] = self.returned[cpu]
                .checked_add(other.returned[cpu])
                .context("IRQ count overflow")?;
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
struct Dispatch {
    global: u64,
    tick: u64,
    pc: u64,
    opcode: u64,
    cpsr: u64,
    spsr: u64,
    lr: u64,
}
#[derive(Clone, Copy)]
struct Target {
    pc: u64,
    cpsr: u64,
    tick: u64,
    vector: Option<(u64, u64, u64)>,
}
#[derive(Default)]
pub(super) struct Observed {
    interval: Option<Interval>,
    frame: Option<u64>,
    // 0 outside frame, 1 before opening, 2 inside, 3 after close.
    phase: u8,
    epoch: Option<u64>,
    global: u64,
    local: [u64; 2],
    tick: [u64; 2],
    previous: [Option<Dispatch>; 2],
    target: [Option<Target>; 2],
    frame_first: u64,
    largest_frame: u64,
    first: [Option<First>; 2],
}
impl Observed {
    pub(super) fn observe(&mut self, e: &EventEnvelope, hash: Option<&mut Sha256>) -> Result<()> {
        let n = |k| number(e, k);
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(self.phase == 0, "IRQ frame boundary repeated");
                self.previous = [None; 2]; // A return must belong to a dispatch in this frame.
                self.phase = 1;
                self.frame = Some(e.frame);
                return Ok(());
            }
            "frame_completed" => {
                ensure!(
                    self.phase == 3 && self.frame == Some(e.frame),
                    "IRQ frame missing native fences"
                );
                self.phase = 0;
                return Ok(());
            }
            _ => ensure!(self.frame == Some(e.frame), "IRQ event outside its frame"),
        }
        let epoch = n("epoch")?;
        ensure!(
            self.epoch.replace(epoch).is_none_or(|p| p == epoch),
            "IRQ epoch differs from CPU"
        );
        match e.class.as_str() {
            "nds_scheduler_instruction_fence" => {
                if e.payload["closing"] == false {
                    ensure!(
                        self.phase == 1 && self.interval.is_none(),
                        "unexpected joint opening"
                    );
                    self.global = n("ordinal")?;
                    self.local = [n("arm9_ordinal")?, n("arm7_ordinal")?];
                    self.tick = [n("arm9_tick")?, n("arm7_tick")?];
                } else {
                    ensure!(
                        self.phase == 3
                            && n("ordinal")? == self.global
                            && self.tick[0] <= n("arm9_tick")?
                            && self.tick[1] <= n("arm7_tick")?,
                        "IRQ clock or dispatch beyond CPU close"
                    );
                }
            }
            FENCE => {
                let count = n("native_count")?;
                ensure!(
                    e.clock.tick == self.global && n("dispatch_ordinal")? == self.global,
                    "IRQ fence differs from next global ordinal"
                );
                let span = self.interval.get_or_insert(Interval {
                    first_sequence: count,
                    end_sequence: count,
                    accepted: [0; 2],
                    returned: [0; 2],
                });
                ensure!(
                    count == span.end_sequence,
                    "IRQ fence count or seam mismatch"
                );
                if e.payload["closing"] == false {
                    ensure!(self.phase == 1, "unexpected IRQ opening");
                    self.phase = 2;
                    self.frame_first = count;
                } else {
                    ensure!(self.phase == 2, "IRQ frame missing opening");
                    self.largest_frame = self.largest_frame.max(count - self.frame_first);
                    self.phase = 3;
                }
            }
            "nds_scheduler_instruction" => {
                ensure!(self.phase == 2, "instruction outside IRQ fences");
                let cpu = usize::try_from(n("cpu_id")?)?;
                ensure!(
                    cpu < 2
                        && self.global == n("ordinal")?
                        && self.local[cpu] == n("local_ordinal")?,
                    "IRQ component ordinal mismatch"
                );
                let d = Dispatch {
                    global: self.global,
                    tick: n("cpu_tick")?,
                    pc: n("pc")?,
                    opcode: n("opcode")?,
                    cpsr: n("cpsr")?,
                    spsr: n("spsr")?,
                    lr: n("r14")?,
                };
                ensure!(
                    d.tick >= self.tick[cpu],
                    "IRQ clock went backward before dispatch"
                );
                self.first[cpu].get_or_insert(First::Dispatch(d));
                if let Some(t) = self.target[cpu].take() {
                    t.check(d)?;
                }
                self.tick[cpu] = d.tick;
                self.previous[cpu] = Some(d);
                self.global = self
                    .global
                    .checked_add(1)
                    .context("IRQ global cursor overflow")?;
                self.local[cpu] = self.local[cpu]
                    .checked_add(1)
                    .context("IRQ local cursor overflow")?;
            }
            EVENT => {
                ensure!(
                    self.phase == 2 && e.clock.tick == self.global,
                    "IRQ transition outside its dispatch boundary"
                );
                let cpu = usize::try_from(n("cpu_id")?)?;
                ensure!(cpu < 2, "invalid IRQ CPU");
                let span = self.interval.as_mut().context("missing IRQ opening")?;
                ensure!(
                    span.end_sequence == n("sequence")?,
                    "native IRQ sequence gap"
                );
                span.end_sequence = span
                    .end_sequence
                    .checked_add(1)
                    .context("IRQ sequence overflow")?;
                let (g, l, t, pc, dest, op, before, after, spsr, lr) = (
                    n("global_ordinal")?,
                    n("local_ordinal")?,
                    n("cpu_tick")?,
                    n("pc")?,
                    n("destination_pc")?,
                    n("opcode")?,
                    n("cpsr_before")?,
                    n("cpsr_after")?,
                    n("spsr_irq")?,
                    n("lr_irq")?,
                );
                if n("kind")? == 0 {
                    ensure!(
                        g == self.global
                            && l == self.local[cpu]
                            && t >= self.tick[cpu]
                            && n("interrupt_flags")? & n("interrupt_enable")? != 0
                            && n("ime")? != 0
                            && before & 128 == 0
                            && after == ((before & !0x3f) | 0x92)
                            && before == spsr
                            && matches!(dest, 0x18 | 0xffff0018)
                            && (cpu == 0 || dest == 0x18)
                            && lr == (pc + 4) & 0xffff_ffff,
                        "invalid accepted IRQ coordinates"
                    );
                    self.first[cpu].get_or_insert(First::Acceptance {
                        pc,
                        cpsr: before,
                        tick: t,
                    });
                    if let Some(prev) = self.target[cpu] {
                        ensure!(
                            prev.vector.is_none() && prev.pc == pc && prev.cpsr == before,
                            "IRQ interrupted unexpected pending target"
                        );
                    }
                    self.target[cpu] = Some(Target {
                        pc: dest,
                        cpsr: after,
                        tick: t,
                        vector: Some((op, spsr, lr)),
                    });
                    span.accepted[cpu] += 1;
                } else {
                    let d = self.previous[cpu].context("IRQ return without owning dispatch")?;
                    ensure!(
                        g.checked_add(1) == Some(self.global)
                            && l.checked_add(1) == Some(self.local[cpu])
                            && g == d.global
                            && (pc, op, t, before, spsr, lr)
                                == (d.pc, d.opcode, d.tick, d.cpsr, d.spsr, d.lr)
                            && before & 31 == 18
                            && after == spsr
                            && self.target[cpu].is_none()
                            && n("interrupt_flags")? | n("interrupt_enable")? | n("ime")? == 0,
                        "IRQ return differs from its actual owner"
                    );
                    self.target[cpu] = Some(Target {
                        pc: dest,
                        cpsr: after,
                        tick: t,
                        vector: None,
                    });
                    span.returned[cpu] += 1;
                }
                self.tick[cpu] = t;
                if let Some(h) = hash {
                    h.update(b"nds-irq-transition-v1\0");
                    for k in &FIELDS[1..] {
                        h.update(n(k)?.to_le_bytes());
                    }
                }
            }
            _ => anyhow::bail!("unexpected event in NDS IRQ archive"),
        }
        Ok(())
    }
    pub(super) fn edges(&self) -> Edges {
        Edges {
            first: self.first,
            target: self.target,
        }
    }
    pub(super) fn result(&self, manifest: &RecordingManifest) -> Result<Interval> {
        // The row and fence contracts are unchanged. Only this qualified native
        // patchset retains rows outside the independently visible live ring.
        let capacity = match manifest.runtime.emulator_patchset_sha256.as_str() {
            "0262c5b597bb49d685be557335b677a5d4481d5e5efad55faeb88087f5e9fab5" => 1_200_000,
            _ => 1024,
        };
        ensure!(
            self.largest_frame <= capacity.min(manifest.request.limits.max_events),
            "IRQ frame exceeds native retention or requested event limit"
        );
        ensure!(self.phase == 0, "unclosed IRQ interval");
        self.interval.context("missing IRQ fences")
    }
}

#[derive(Clone, Copy)]
enum First {
    Dispatch(Dispatch),
    Acceptance { pc: u64, cpsr: u64, tick: u64 },
}
#[derive(Default)]
pub(super) struct Edges {
    first: [Option<First>; 2],
    target: [Option<Target>; 2],
}
impl Edges {
    pub(super) fn join(&mut self, next: &Self) -> Result<()> {
        for cpu in 0..2 {
            if let Some(first) = next.first[cpu] {
                if let Some(p) = self.target[cpu] {
                    match first {
                        First::Dispatch(d) => p.check(d)?,
                        First::Acceptance { pc, cpsr, tick } => ensure!(
                            p.vector.is_none() && (p.pc, p.cpsr) == (pc, cpsr) && p.tick <= tick,
                            "IRQ seam interrupted an unexpected target"
                        ),
                    }
                }
                self.target[cpu] = next.target[cpu];
            }
        }
        Ok(())
    }
}
impl Target {
    fn check(self, d: Dispatch) -> Result<()> {
        ensure!(
            d.pc == self.pc && d.cpsr == self.cpsr && d.tick >= self.tick,
            "IRQ destination differs from next CPU dispatch"
        );
        if let Some(v) = self.vector {
            ensure!(
                v == (d.opcode, d.spsr, d.lr),
                "IRQ vector instruction or banked state differs"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "nds_irq_tests.rs"]
mod tests;
