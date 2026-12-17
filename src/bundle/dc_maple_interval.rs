//! Verify SH-4 dispatch / actual standard-controller DMA write interleaving.
use super::{
    dc_maple as pad, event::EventEnvelope, flycast_save_boundary as sh4,
    recording_manifest::ControllerPollReplay,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub(crate) struct Pending {
    pub first: u32,
    pub end: u32,
}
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
    pub first_pending: u32,
    pub end_pending: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    ordinal: u64,
    epoch: u64,
    next_cpu_ordinal: u64,
    sample_tick: u64,
    descriptor: u32,
    destination: u32,
    request: u32,
    swapped: bool,
    native_le: String,
    applied_le: String,
    supplied_word: u32,
    replayed: bool,
}
impl Row {
    fn validate(
        &self,
        entry: Option<&super::recording_manifest::ControllerPollWord>,
    ) -> Result<()> {
        let native: [u8; 16] = hex::decode(&self.native_le)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("native Maple size"))?;
        let applied: [u8; 16] = hex::decode(&self.applied_le)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("applied Maple size"))?;
        let word = |i| {
            let le: [u8; 4] = native[i..i + 4].try_into().unwrap();
            if self.swapped {
                u32::from_be_bytes(le)
            } else {
                u32::from_le_bytes(le)
            }
        };
        let header = word(0);
        ensure!(
            self.request == 0x01002009
                && header & 0xffe0ffff == 0x03200008
                && word(4) == 0x01000000,
            "not a standard port A controller GetCondition response"
        );
        ensure!(
            self.destination & 0x1f == 0 && self.destination >> 26 == 3 && self.descriptor & 3 == 0,
            "invalid Maple DMA guest address"
        );
        let native_word = word(8);
        ensure!(
            native_word & !pad::DIGITAL & 0xffff == !pad::DIGITAL & 0xffff,
            "invalid fixed standard-pad bits"
        );
        let expected = if let Some(entry) = entry {
            ensure!(
                self.replayed
                    && entry.selector == 0
                    && entry.controller_word == self.supplied_word
                    && self.supplied_word & !pad::DIGITAL == 0,
                "Maple replay entry does not match publication"
            );
            (native_word & !pad::DIGITAL) | self.supplied_word
        } else {
            ensure!(
                !self.replayed && self.supplied_word == 0,
                "unexpected replay in Maple observation"
            );
            native_word
        };
        let mut bytes = native;
        bytes[8..12].copy_from_slice(&if self.swapped {
            expected.to_be_bytes()
        } else {
            expected.to_le_bytes()
        });
        ensure!(
            bytes == applied,
            "Maple replay changed protected bits, analog axes or packet identity"
        );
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
    origin: super::recording_manifest::RecordingOrigin,
    first: u64,
    frame: u64,
    end: u64,
    phase: Phase,
    evidence: Evidence,
    index: u64,
    field_start: u64,
    tick: u64,
    hash: Sha256,
}
impl<'a> Checker<'a> {
    pub fn new(
        first: u64,
        end: u64,
        origin: super::recording_manifest::RecordingOrigin,
        plan: Option<&'a ControllerPollReplay>,
    ) -> Self {
        Self {
            plan,
            origin,
            first,
            frame: first,
            end,
            phase: Phase::Frame,
            evidence: Evidence::default(),
            index: 0,
            field_start: 0,
            tick: 0,
            hash: Sha256::new(),
        }
    }
    pub fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        let v = |s: &str| {
            e.payload[s]
                .as_u64()
                .with_context(|| format!("missing Maple {s}"))
        };
        use super::recording_manifest::RecordingOrigin;
        let cpu_fence = match self.origin {
            RecordingOrigin::ExternalSaveAlignment => sh4::FENCE,
            RecordingOrigin::LaunchFirstInstruction => pad::ELF_FENCE,
            _ => pad::FRAME_FENCE,
        };
        let first = self.frame == self.first;
        ensure!(
            e.frame == self.frame && e.frame < self.end,
            "Maple physical frame mismatch"
        );
        let last = self.frame + 1 == self.end;
        match (self.phase, e.class.as_str()) {
            (Phase::Frame, "frame_boundary") => {
                self.hash.update(b"emucap-dreamcast-maple-field-v1\0");
                self.hash.update(self.frame.to_le_bytes());
                self.phase = if first {
                    Phase::CpuOpen
                } else {
                    Phase::PadOpen
                };
            }
            (Phase::CpuOpen, id) if id == cpu_fence => {
                self.evidence.epoch = v("epoch")?;
                self.evidence.first_cpu = v("ordinal")?;
                self.evidence.end_cpu = self.evidence.first_cpu;
                ensure!(
                    e.payload["closing"] == false
                        && self.evidence.epoch > 0
                        && (self.origin == RecordingOrigin::NextFrameBoundary
                            || self.evidence.first_cpu == 0),
                    "invalid SH-4 opening"
                );
                self.phase = Phase::PadOpen;
            }
            (Phase::PadOpen | Phase::Events, pad::FENCE) => {
                let close = matches!(self.phase, Phase::Events);
                let pending = u32::try_from(v("pending")?)?;
                let ordinal = v("ordinal")?;
                if first && !close {
                    self.index = ordinal;
                    self.evidence.start = ordinal;
                    self.evidence.first_pending = pending;
                    self.evidence.open_tick = e.clock.tick;
                    ensure!(
                        self.origin == RecordingOrigin::NextFrameBoundary
                            || (pending == 0 && ordinal == 0),
                        "restored Maple queue or counter not empty"
                    );
                }
                ensure!(
                    v("epoch")? == self.evidence.epoch
                        && v("next_cpu_ordinal")? == self.evidence.end_cpu
                        && self.index == ordinal
                        && e.payload["closing"] == close,
                    "Maple native publication fence mismatch"
                );
                if close {
                    ensure!(
                        e.clock.tick >= self.tick && self.index - self.field_start <= 8192,
                        "Maple field tick or bound"
                    );
                    self.evidence.end_pending = pending;
                    self.evidence.close_tick = e.clock.tick;
                    self.evidence.end = self.index;
                    self.phase = if last {
                        Phase::CpuClose
                    } else {
                        Phase::Complete
                    };
                } else {
                    ensure!(
                        first
                            || (self.evidence.close_tick == e.clock.tick
                                && self.evidence.end_pending == pending),
                        "Maple pending queue or tick changed at field seam"
                    );
                    self.field_start = self.index;
                    self.phase = Phase::Events;
                }
                self.tick = e.clock.tick;
                self.hash.update([u8::from(close)]);
                for n in [
                    ordinal,
                    e.clock.tick,
                    u64::from(pending),
                    self.evidence.end_cpu,
                ] {
                    self.hash.update(n.to_le_bytes());
                }
            }
            (Phase::Events, sh4::CPU) => {
                ensure!(
                    v("ordinal")? == self.evidence.end_cpu && v("epoch")? == self.evidence.epoch,
                    "SH-4 dispatch order disagrees with Maple"
                );
                self.evidence.end_cpu = self
                    .evidence
                    .end_cpu
                    .checked_add(1)
                    .context("SH-4 ordinal overflow")?;
            }
            (Phase::Events, pad::PUBLICATION) => {
                let row: Row = serde_json::from_value(e.payload.clone())?;
                ensure!(
                    row.epoch == self.evidence.epoch
                        && row.ordinal == self.index
                        && row.next_cpu_ordinal == self.evidence.end_cpu
                        && row.sample_tick <= e.clock.tick
                        && e.clock.tick >= self.tick,
                    "Maple publication coordinates differ"
                );
                let entry = self
                    .plan
                    .map(|p| {
                        p.entries
                            .get(self.evidence.replayed as usize)
                            .context("extra Maple publication")
                    })
                    .transpose()?;
                row.validate(entry)?;
                self.evidence.replayed += u64::from(entry.is_some());
                self.tick = e.clock.tick;
                self.index = self
                    .index
                    .checked_add(1)
                    .context("Maple ordinal overflow")?;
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
                        && e.payload["closing"] == true,
                    "SH-4 closing fence differs"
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
            _ => anyhow::bail!("unexpected class {} in Maple/SH-4 stream", e.class),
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
            "incomplete Maple interval or replay"
        );
        Ok(self.evidence)
    }
}

#[cfg(test)]
#[path = "dc_maple_tests.rs"]
mod tests;
