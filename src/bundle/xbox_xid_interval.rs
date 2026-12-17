//! Reconcile port-zero USB publications against executed x86 blocks and native field counters.
use super::{
    event::EventEnvelope, recording_manifest::ControllerPollReplay, xbox_save_boundary as cpu,
    xbox_xid as pad,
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
    next_cpu_ordinal: u64,
    transfer: u64,
    length: u64,
    native: String,
    applied: String,
    replayed: bool,
}
impl Row {
    fn validate(
        &self,
        entry: Option<&super::recording_manifest::ControllerPollWord>,
    ) -> Result<()> {
        let decode = |s: &str| -> Result<[u8; 20]> {
            let mut raw = [0; 20];
            hex::decode_to_slice(s, &mut raw)?;
            ensure!(
                raw[0] == 0 && raw[1] == 20 && raw[3] == 0,
                "invalid Xbox XID report header or reserved byte"
            );
            Ok(raw)
        };
        let native = decode(&self.native)?;
        let applied = decode(&self.applied)?;
        ensure!(
            self.transfer == 0 && (1..=20).contains(&self.length)
                || self.transfer == 1 && self.length == 20,
            "invalid XID transfer or returned length"
        );
        if let Some(entry) = entry {
            let (transfer, len, expected) = pad::report(entry).context("invalid XID plan")?;
            ensure!(
                self.replayed
                    && self.transfer == transfer
                    && self.length == len
                    && applied == expected,
                "Xbox XID replayed transfer or applied report differs from plan"
            );
        } else {
            ensure!(
                !self.replayed && native == applied,
                "unexpected change to Xbox XID observation"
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
    first: u64,
    frame: u64,
    end: u64,
    phase: Phase,
    evidence: Evidence,
    index: u64,
    field_start: u64,
    field_cpu_start: u64,
    tick: u64,
    hash: Sha256,
}
impl<'a> Checker<'a> {
    pub fn new(first: u64, end: u64, saved: bool, plan: Option<&'a ControllerPollReplay>) -> Self {
        Self {
            plan,
            saved,
            first,
            frame: first,
            end,
            phase: Phase::Frame,
            evidence: Evidence::default(),
            index: 0,
            field_start: 0,
            field_cpu_start: 0,
            tick: 0,
            hash: Sha256::new(),
        }
    }
    pub fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        let v = |s: &str| {
            e.payload[s]
                .as_u64()
                .with_context(|| format!("missing XID {s}"))
        };
        let cpu_fence = if self.saved {
            cpu::FENCE
        } else {
            pad::FRAME_FENCE
        };
        let first = self.frame == self.first;
        ensure!(
            e.frame == self.frame && e.frame < self.end,
            "XID physical frame mismatch"
        );
        if !matches!(e.class.as_str(), "frame_boundary" | "frame_completed") {
            ensure!(
                e.clock.domain == pad::CLOCK,
                "unexpected Xbox XID clock domain"
            );
        }
        let last = self.frame + 1 == self.end;
        match (self.phase, e.class.as_str()) {
            (Phase::Frame, "frame_boundary") => {
                self.hash.update(b"emucap-xbox-xid-field-v1\0");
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
                    e.payload["closing"] == false && self.evidence.epoch > 0,
                    "invalid x86 opening"
                );
                self.phase = Phase::PadOpen;
            }
            (Phase::PadOpen | Phase::Events, pad::FENCE) => {
                let close = matches!(self.phase, Phase::Events);
                let ordinal = v("ordinal")?;
                if first && !close {
                    self.index = ordinal;
                    self.evidence.start = ordinal;
                    ensure!(
                        self.tick == e.clock.tick,
                        "XID and x86 opening ticks differ"
                    );
                    self.evidence.open_tick = e.clock.tick;
                    ensure!(
                        !self.saved || ordinal == 0,
                        "restored XID counter is nonzero"
                    );
                }
                ensure!(
                    v("epoch")? == self.evidence.epoch
                        && v("next_cpu_ordinal")? == self.evidence.end_cpu
                        && self.index == ordinal
                        && e.payload["closing"] == close,
                    "XID native publication fence mismatch"
                );
                if close {
                    ensure!(
                        e.clock.tick >= self.tick && self.index - self.field_start <= 8192,
                        "XID field tick or bound"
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
                        "XID tick changed at frame seam"
                    );
                    self.field_start = self.index;
                    self.field_cpu_start = self.evidence.end_cpu;
                    self.phase = Phase::Events;
                }
                self.tick = e.clock.tick;
                self.hash.update([u8::from(close)]);
                for n in [ordinal, e.clock.tick, self.evidence.end_cpu] {
                    self.hash.update(n.to_le_bytes());
                }
            }
            (Phase::Events, cpu::CPU) => {
                ensure!(
                    v("ordinal")? == self.evidence.end_cpu && v("epoch")? == self.evidence.epoch,
                    "x86 dispatch order disagrees with XID"
                );
                ensure!(
                    e.clock.tick >= self.tick,
                    "x86 dispatch predates the XID stream"
                );
                let raw = hex::decode(
                    e.payload["block_hex"]
                        .as_str()
                        .context("missing Xbox EIB1 block")?,
                )?;
                let h = super::instruction_block::decode(
                    super::instruction_block::Schema::Xbox,
                    &raw,
                    |_, t, _, _| {
                        ensure!(
                            t >= self.tick,
                            "Xbox x86 block crosses an earlier XID report tick"
                        );
                        self.tick = t;
                        Ok(())
                    },
                )?;
                ensure!(
                    h.ordinal == self.evidence.end_cpu
                        && h.tick == e.clock.tick
                        && h.rows == v("rows")?,
                    "Xbox x86 EIB1 envelope differs from block at XID frontier"
                );
                self.evidence.end_cpu = self
                    .evidence
                    .end_cpu
                    .checked_add(h.rows)
                    .context("Xbox x86 ordinal overflow")?;
                ensure!(
                    self.evidence.end_cpu - self.field_cpu_start
                        <= super::instruction_block::MAX_ROWS_PER_FRAME,
                    "Xbox x86 logical row bound exceeded"
                );
            }
            (Phase::Events, pad::REPORT) => {
                let row: Row = serde_json::from_value(e.payload.clone())?;
                ensure!(
                    row.epoch == self.evidence.epoch
                        && row.ordinal == self.index
                        && row.next_cpu_ordinal == self.evidence.end_cpu
                        && e.clock.tick >= self.tick,
                    "XID publication coordinates differ"
                );
                let entry = self
                    .plan
                    .map(|p| {
                        p.entries
                            .get(self.evidence.replayed as usize)
                            .context("extra XID publication")
                    })
                    .transpose()?;
                row.validate(entry)?;
                self.evidence.replayed += u64::from(entry.is_some());
                self.tick = e.clock.tick;
                self.index = self.index.checked_add(1).context("XID ordinal overflow")?;
                self.hash.update(b"publication\0");
                for n in [
                    e.clock.tick,
                    row.ordinal,
                    row.next_cpu_ordinal,
                    row.transfer,
                    row.length,
                ] {
                    self.hash.update(n.to_le_bytes());
                }
                self.hash.update([u8::from(row.replayed)]);
                self.hash.update(hex::decode(&row.native)?);
                self.hash.update(hex::decode(&row.applied)?);
            }
            (Phase::CpuClose, id) if id == cpu_fence => {
                ensure!(
                    v("ordinal")? == self.evidence.end_cpu
                        && v("epoch")? == self.evidence.epoch
                        && e.clock.tick == self.evidence.close_tick
                        && e.payload["closing"] == true,
                    "x86 closing fence differs"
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
            _ => anyhow::bail!("unexpected class {} in XID/x86 stream", e.class),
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
            "incomplete XID interval or replay"
        );
        Ok(self.evidence)
    }
}

#[cfg(test)]
#[path = "xbox_xid_tests.rs"]
mod tests;
