//! Verify field fences and controller responses alongside NP2kai IA-32 or PCSX2 EE dispatch.
use super::{
    event::EventEnvelope, np2kai_opna as pad, np2kai_save_boundary as cpu,
    recording_manifest::ControllerPollReplay,
};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Default)]
pub(crate) struct Evidence {
    pub start: u64,
    pub end: u64,
    pub first_cpu: u64,
    pub end_cpu: u64,
    pub epoch: u64,
    pub open_tick: u64,
    pub close_tick: u64,
    pub replayed: u64,
    pub fields: Vec<[u8; 32]>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    ordinal: u64,
    epoch: u64,
    owner_ordinal: u64,
    pc: u32,
    port: u16,
    reg15: u8,
    native: u8,
    applied: u8,
    supplied_word: u8,
    replayed: bool,
}
impl Row {
    fn validate(
        &self,
        entry: Option<&super::recording_manifest::ControllerPollWord>,
    ) -> Result<()> {
        ensure!(
            matches!(self.port & 0xfff, 0x18a | 0x28a) && self.reg15 & 0x40 == 0,
            "expected a PC-9801-86 OPNA0 port 1 read"
        );
        if let Some(entry) = entry {
            ensure!(
                self.replayed
                    && entry.selector == 0
                    && entry.controller_word == u32::from(self.supplied_word)
                    && self.supplied_word <= 0x3f
                    && self.applied == (self.native & 0xc0) | self.supplied_word,
                "OPNA plan, protected bits or applied word differ"
            );
        } else {
            ensure!(
                !self.replayed && self.supplied_word == 0 && self.native == self.applied,
                "unexpected change to observed OPNA input"
            );
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
enum Phase {
    Frame,
    CpuOpen,
    PadOpen,
    Events,
    CpuClose,
    Complete,
    Done,
}
pub(crate) struct Checker<'a> {
    plan: Option<&'a ControllerPollReplay>,
    saved: bool,
    sio2: bool,
    previous_iop_tick: Option<u64>,
    first: u64,
    frame: u64,
    end: u64,
    phase: Phase,
    evidence: Evidence,
    index: u64,
    field_start: u64,
    owner: Option<(u64, u32)>,
    tick: u64,
    hash: Sha256,
}
impl<'a> Checker<'a> {
    pub fn new(first: u64, end: u64, saved: bool, plan: Option<&'a ControllerPollReplay>) -> Self {
        Self {
            plan,
            saved,
            sio2: false,
            previous_iop_tick: None,
            first,
            frame: first,
            end,
            phase: Phase::Frame,
            evidence: Evidence::default(),
            index: 0,
            field_start: 0,
            owner: None,
            tick: 0,
            hash: Sha256::new(),
        }
    }
    pub(crate) fn sio2(
        first: u64,
        end: u64,
        saved: bool,
        plan: Option<&'a ControllerPollReplay>,
    ) -> Self {
        Self {
            sio2: true,
            ..Self::new(first, end, saved, plan)
        }
    }
    pub fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        let v = |s: &str| {
            e.payload[s]
                .as_u64()
                .with_context(|| format!("missing controller field {s}"))
        };
        let (response, response_fence) = if self.sio2 {
            (super::pcsx2_sio2::READ, super::pcsx2_sio2::FENCE)
        } else {
            (pad::READ, pad::FENCE)
        };
        let cpu_fence = if self.sio2 {
            if self.saved {
                super::ps2_save_boundary::FENCE
            } else {
                super::pcsx2_sio2::FRAME_FENCE
            }
        } else if self.saved {
            cpu::NATIVE_PROFILE_FENCE
        } else {
            pad::FRAME_FENCE
        };
        let first = self.frame == self.first;
        ensure!(
            e.frame == self.frame && e.frame < self.end,
            "controller physical frame mismatch"
        );
        let last = self.frame + 1 == self.end;
        match (self.phase, e.class.as_str()) {
            (Phase::Frame, "frame_boundary") => {
                self.hash.update(if self.sio2 {
                    &b"emucap-ps2-sio2-field-v1\0"[..]
                } else {
                    &b"emucap-np2kai-opna-field-v1\0"[..]
                });
                self.hash.update(self.frame.to_le_bytes());
                self.phase = if first {
                    Phase::CpuOpen
                } else {
                    Phase::PadOpen
                };
            }
            (Phase::CpuOpen, id) if id == cpu_fence => {
                self.tick = e.clock.tick;
                self.evidence.epoch = v("epoch")?;
                self.evidence.first_cpu = v("ordinal")?;
                self.evidence.end_cpu = self.evidence.first_cpu;
                ensure!(
                    e.payload["closing"] == false
                        && self.evidence.epoch > 0
                        && (!self.saved || self.evidence.first_cpu == 0),
                    "invalid CPU opening fence"
                );
                self.phase = Phase::PadOpen;
            }
            (Phase::PadOpen | Phase::Events, id) if id == response_fence => {
                let close = matches!(self.phase, Phase::Events);
                let ordinal = v("ordinal")?;
                if first && !close {
                    self.index = ordinal;
                    self.evidence.start = ordinal;
                    ensure!(
                        self.tick == e.clock.tick,
                        "controller and CPU opening ticks differ"
                    );
                    self.evidence.open_tick = e.clock.tick;
                    ensure!(
                        !self.saved || ordinal == 0,
                        "restored controller counter is nonzero"
                    );
                }
                ensure!(
                    v("epoch")? == self.evidence.epoch
                        && v("next_cpu_ordinal")? == self.evidence.end_cpu
                        && self.index == ordinal
                        && e.payload["closing"] == close,
                    "native controller publication fence mismatch"
                );
                if close {
                    ensure!(
                        e.clock.tick >= self.tick && self.index - self.field_start <= 8192,
                        "controller field tick or bound"
                    );

                    self.evidence.close_tick = e.clock.tick;
                    self.evidence.end = self.index;
                    self.phase = if last {
                        Phase::CpuClose
                    } else {
                        Phase::Complete
                    };
                } else {
                    ensure!(
                        first || self.evidence.close_tick == e.clock.tick,
                        "controller tick changed at frame seam"
                    );
                    self.owner = None;
                    self.field_start = self.index;
                    self.phase = Phase::Events;
                }
                self.tick = e.clock.tick;
                self.hash.update([u8::from(close)]);
                for n in [ordinal, e.clock.tick, self.evidence.end_cpu] {
                    self.hash.update(n.to_le_bytes());
                }
            }
            (Phase::Events, super::ps2_save_boundary::CPU) if self.sio2 => {
                use super::instruction_block as codec;
                let data = hex::decode(
                    e.payload["block_hex"]
                        .as_str()
                        .context("missing EE block")?,
                )?;
                let mut tick = self.tick;
                let header = codec::decode(
                    codec::Schema::for_class(super::ps2_save_boundary::CPU).unwrap(),
                    &data,
                    |_, t, _, _| {
                        ensure!(t >= tick, "EE dispatch predates SIO2 publication");
                        tick = t;
                        Ok(())
                    },
                )?;
                ensure!(
                    v("epoch")? == self.evidence.epoch
                        && v("ordinal")? == self.evidence.end_cpu
                        && header.ordinal == self.evidence.end_cpu
                        && v("rows")? == header.rows
                        && e.clock.tick == header.tick,
                    "SIO2 and native EE block coordinates differ"
                );
                self.tick = tick;
                self.evidence.end_cpu = self
                    .evidence
                    .end_cpu
                    .checked_add(header.rows)
                    .context("EE ordinal overflow")?;
            }
            (Phase::Events, cpu::CPU) if !self.sio2 => {
                ensure!(
                    v("ordinal")? == self.evidence.end_cpu && v("epoch")? == self.evidence.epoch,
                    "IA-32 dispatch order disagrees with OPNA"
                );
                ensure!(
                    e.clock.tick >= self.tick,
                    "IA-32 dispatch predates the OPNA stream"
                );
                self.tick = e.clock.tick;
                self.owner = Some((self.evidence.end_cpu, u32::try_from(v("pc")?)?));
                self.evidence.end_cpu = self
                    .evidence
                    .end_cpu
                    .checked_add(1)
                    .context("IA-32 ordinal overflow")?;
            }
            (Phase::Events, id) if id == response => {
                let entry = self
                    .plan
                    .map(|p| {
                        p.entries
                            .get(self.evidence.replayed as usize)
                            .context("extra controller publication")
                    })
                    .transpose()?;
                if self.sio2 {
                    let iop = v("iop_cycle")?;
                    ensure!(
                        v("epoch")? == self.evidence.epoch
                            && v("ordinal")? == self.index
                            && v("next_cpu_ordinal")? == self.evidence.end_cpu
                            && e.clock.tick >= self.tick
                            && self.previous_iop_tick.is_none_or(|p| iop >= p),
                        "SIO2 publication coordinates differ"
                    );
                    super::pcsx2_sio2::validate_row(&e.payload, entry)?;
                    self.previous_iop_tick = Some(iop);
                } else {
                    let row: Row = serde_json::from_value(e.payload.clone())?;
                    ensure!(
                        row.epoch == self.evidence.epoch
                            && row.ordinal == self.index
                            && self.owner == Some((row.owner_ordinal, row.pc))
                            && e.clock.tick >= self.tick,
                        "OPNA publication coordinates differ"
                    );
                    row.validate(entry)?;
                }
                self.evidence.replayed += u64::from(entry.is_some());
                self.tick = e.clock.tick;
                self.index = self
                    .index
                    .checked_add(1)
                    .context("controller ordinal overflow")?;
                let mut payload = e.payload.clone();
                payload.as_object_mut().unwrap().remove("epoch");
                self.hash.update(b"publication\0");
                self.hash.update(e.clock.tick.to_le_bytes());
                self.hash.update(serde_json::to_vec(&payload)?);
            }
            (Phase::CpuClose, id) if id == cpu_fence => {
                ensure!(
                    v("ordinal")? == self.evidence.end_cpu
                        && v("epoch")? == self.evidence.epoch
                        && e.clock.tick == self.evidence.close_tick
                        && e.payload["closing"] == true,
                    "CPU closing fence differs"
                );
                self.phase = Phase::Complete;
            }
            (Phase::Complete, "frame_completed") => {
                self.evidence
                    .fields
                    .push(std::mem::take(&mut self.hash).finalize().into());
                self.frame += 1;
                self.phase = if last { Phase::Done } else { Phase::Frame };
            }
            _ => anyhow::bail!("unexpected class {} in controller/CPU stream", e.class),
        }
        Ok(())
    }
    pub fn finish(self) -> Result<Evidence> {
        ensure!(
            matches!(self.phase, Phase::Done)
                && self.frame == self.end
                && self
                    .plan
                    .is_none_or(|p| p.entries.len() as u64 == self.evidence.replayed),
            "incomplete controller interval or replay"
        );
        Ok(self.evidence)
    }
}

#[cfg(test)]
#[path = "np2kai_opna_tests.rs"]
mod tests;
