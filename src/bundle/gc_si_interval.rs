//! Check the physical PPC-block/SI-publication ordering on the original event stream.
use super::{
    dolphin_save_boundary as ppc,
    event::EventEnvelope,
    gc_si::{self, Counts, Interval, Publication},
    instruction_block::{self, Schema},
    recording_manifest::ControllerPollReplay,
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub(crate) struct Evidence {
    pub interval: Interval,
    pub coordinates: super::dolphin_controller_interval::Coordinates,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Frame,
    OpenCpu,
    OpenPad,
    Events,
    CloseCpu,
    Complete,
    Finished,
}

pub(crate) struct Checker<'a> {
    plan: Option<&'a ControllerPollReplay>,
    saved: bool,
    first_frame: u64,
    frame: u64,
    end_frame: u64,
    phase: Phase,
    cpu: u64,
    epoch: u64,
    index: u64,
    first_index: u64,
    first_cpu: u64,
    field_cpu: u64,
    last_cpu_tick: u64,
    counts: Counts,
    first_counts: Counts,
    open_tick: u64,
    last_seal: u64,
    frame_start: u64,
    last_device_tick: u64,
    replayed: usize,
    field_hash: Sha256,
    fields: Vec<[u8; 32]>,
}

impl<'a> Checker<'a> {
    pub fn new(first: u64, end: u64, saved: bool, plan: Option<&'a ControllerPollReplay>) -> Self {
        Self {
            plan,
            saved,
            first_frame: first,
            frame: first,
            end_frame: end,
            phase: Phase::Frame,
            cpu: 0,
            epoch: 0,
            index: 0,
            first_index: 0,
            first_cpu: 0,
            field_cpu: 0,
            last_cpu_tick: 0,
            counts: Counts::default(),
            first_counts: Counts::default(),
            open_tick: 0,
            last_seal: 0,
            frame_start: 0,
            last_device_tick: 0,
            replayed: 0,
            field_hash: Sha256::new(),
            fields: Vec::new(),
        }
    }
    pub fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        let t = e.clock.tick;
        let num = |key: &str| {
            e.payload[key]
                .as_u64()
                .with_context(|| format!("missing GC SI {key}"))
        };
        ensure!(
            e.frame == self.frame && self.frame < self.end_frame,
            "GC SI event outside current VI field"
        );
        let first = self.frame == self.first_frame;
        // The field is inside [first_frame, end_frame), so a successor always exists.
        let next_frame = self.frame.checked_add(1).context("GC SI frame overflow")?;
        let last = next_frame == self.end_frame;
        let cpu_fence = if self.saved {
            ppc::FENCE
        } else {
            gc_si::FRAME_FENCE
        };
        match (self.phase, e.class.as_str()) {
            (Phase::Frame, "frame_boundary") => {
                self.phase = if first {
                    Phase::OpenCpu
                } else {
                    Phase::OpenPad
                };
                self.field_hash.update(b"emucap-gamecube-si-field-v1\0");
                self.field_hash.update(e.frame.to_le_bytes());
            }
            (Phase::OpenCpu, id) if id == cpu_fence => {
                self.cpu = num("ordinal")?;
                self.first_cpu = self.cpu;
                self.epoch = num("epoch")?;
                ensure!(
                    self.epoch > 0
                        && (!self.saved || self.cpu == 0)
                        && e.payload["closing"] == false,
                    "invalid GC CPU opening"
                );
                self.open_tick = t;
                self.last_seal = t;
                self.phase = Phase::OpenPad;
            }
            (Phase::OpenPad | Phase::Events, gc_si::FENCE) => {
                let closing = self.phase == Phase::Events;
                let count = Counts {
                    periodic: num("periodic")?,
                    direct: num("direct")?,
                };
                let index = num("ordinal")?;
                ensure!(
                    num("epoch")? == self.epoch
                        && num("next_cpu_ordinal")? == self.cpu
                        && count.periodic.checked_add(count.direct) == Some(index)
                        && e.payload["closing"] == closing,
                    "GC SI fence ordinal, source counts, epoch or phase differs"
                );
                if first && !closing {
                    ensure!(
                        !self.saved || index == 0,
                        "restored GC SI counters did not begin at zero"
                    );
                    self.first_index = index;
                    self.index = index;
                    self.first_counts = count;
                    self.counts = count;
                }
                ensure!(
                    self.index == index && self.counts == count,
                    "GC SI native counters disagree with published samples"
                );
                if closing {
                    ensure!(
                        t >= self.last_device_tick && index - self.frame_start <= 8192,
                        "invalid GC SI closing device tick or field capacity"
                    );
                    // Only a VI fence is sampled in both clock domains. A direct SI
                    // transfer can run while the interpreter has uncommitted cycles.
                    ensure!(
                        self.last_cpu_tick <= t,
                        "GC SI field closes before its final PPC dispatch"
                    );
                    self.last_seal = t;
                    self.phase = if last {
                        Phase::CloseCpu
                    } else {
                        Phase::Complete
                    };
                } else {
                    ensure!(
                        t == self.last_seal,
                        "GC SI opening tick differs from consecutive VI fence"
                    );
                    self.field_cpu = self.cpu;
                    self.last_cpu_tick = t;
                    self.frame_start = index;
                    self.last_device_tick = t;
                    self.phase = Phase::Events;
                }
                for value in [
                    u64::from(closing),
                    t,
                    index,
                    self.cpu,
                    count.periodic,
                    count.direct,
                ] {
                    self.field_hash.update(value.to_le_bytes());
                }
            }
            (Phase::Events, ppc::CPU) => {
                ensure!(
                    num("epoch")? == self.epoch && num("ordinal")? == self.cpu,
                    "GC SI/PPC EIB1 stream is not contiguous"
                );
                let bytes = hex::decode(
                    e.payload["block_hex"]
                        .as_str()
                        .context("missing EIB1 data")?,
                )?;
                let h = instruction_block::decode(Schema::Dolphin, &bytes, |_, tick, _, _| {
                    ensure!(
                        tick >= self.last_cpu_tick,
                        "PPC dispatch tick regresses inside SI field"
                    );
                    self.last_cpu_tick = tick;
                    Ok(())
                })?;
                ensure!(
                    h.ordinal == self.cpu && h.tick == t && h.rows == num("rows")?,
                    "GC SI EIB1 fields disagree with header"
                );
                self.cpu = h
                    .ordinal
                    .checked_add(h.rows)
                    .context("GC SI PPC ordinal overflow")?;
                ensure!(
                    self.cpu - self.field_cpu <= instruction_block::MAX_ROWS_PER_FRAME,
                    "GC SI field exceeds its PPC row capacity"
                );
            }
            (Phase::Events, gc_si::PUBLICATION) => {
                let p: Publication = serde_json::from_value(e.payload.clone())?;
                ensure!(
                    p.epoch == self.epoch
                        && p.index == self.index
                        && p.next_cpu_ordinal == self.cpu
                        && t >= self.last_device_tick
                        && self.index - self.frame_start < 8192,
                    "GC SI publication index, next PPC dispatch, device clock or bound differs"
                );
                let entry = self
                    .plan
                    .map(|plan| {
                        plan.entries
                            .get(self.replayed)
                            .context("undeclared GC SI publication after replay plan")
                    })
                    .transpose()?;
                p.validate(entry)?;
                self.last_device_tick = t;
                self.replayed += usize::from(p.replayed);
                self.index = self
                    .index
                    .checked_add(1)
                    .context("GC SI counter overflow")?;
                if p.selector == 0 {
                    self.counts.periodic += 1;
                } else {
                    self.counts.direct += 1;
                }
                for value in [
                    t,
                    p.index,
                    p.next_cpu_ordinal,
                    u64::from(p.selector),
                    p.native_hi.into(),
                    p.native_lo.into(),
                    p.applied_hi.into(),
                    p.applied_lo.into(),
                    p.supplied_word.into(),
                    p.replayed.into(),
                ] {
                    self.field_hash.update(value.to_le_bytes());
                }
            }
            (Phase::CloseCpu, id) if id == cpu_fence => {
                ensure!(
                    num("epoch")? == self.epoch
                        && num("ordinal")? == self.cpu
                        && e.payload["closing"] == true
                        && t == self.last_seal,
                    "GC SI closing fence differs from native PPC field"
                );
                self.phase = Phase::Complete;
            }
            (Phase::Complete, "frame_completed") => {
                self.fields
                    .push(std::mem::take(&mut self.field_hash).finalize().into());
                self.frame = next_frame;
                self.phase = if last { Phase::Finished } else { Phase::Frame };
            }
            _ => anyhow::bail!(
                "unexpected class or field order in GC SI capture: {}",
                e.class
            ),
        }
        Ok(())
    }
    pub fn finish(self) -> Result<Evidence> {
        ensure!(
            self.phase == Phase::Finished
                && self.plan.is_none_or(|p| p.entries.len() == self.replayed),
            "GC SI missed closing fence or replay entries"
        );
        Ok(Evidence {
            interval: Interval {
                first: self.first_counts,
                end: self.counts,
            },
            coordinates: super::dolphin_controller_interval::Coordinates {
                start: self.first_index,
                end: self.index,
                open_tick: self.open_tick,
                close_tick: self.last_seal,
                first_cpu: self.first_cpu,
                end_cpu: self.cpu,
                epoch: self.epoch,
                replayed: self.replayed as u64,
                fields: self.fields,
            },
        })
    }
}
