//! Validate PPC dispatch order and native IOS delivery counters for each VI field.
use super::{
    dolphin_save_boundary as ppc,
    event::EventEnvelope,
    gc_si::FRAME_FENCE,
    instruction_block::{self, Schema},
    recording_manifest::ControllerPollReplay,
    wii_acl::{self, Counts, Delivery, Interval},
    wii_acl_queue::SavedQueue,
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub(crate) struct Evidence {
    pub interval: Interval,
    pub sources: Vec<super::wii_acl_sources::Field>,
    pub coordinates: super::dolphin_controller_interval::Coordinates,
}
#[derive(PartialEq, Eq, Clone, Copy)]
enum Phase {
    Frame,
    OpenCpu,
    OpenDevice,
    Events,
    CloseCpu,
    Complete,
    Finished,
}

pub(crate) struct Checker<'a> {
    plan: Option<&'a ControllerPollReplay>,
    deliveries: Vec<super::wii_acl_sources::Source>,
    sources: Vec<super::wii_acl_sources::Field>,
    saved: Option<&'a SavedQueue>,
    phase: Phase,
    start: u64,
    frame: u64,
    end: u64,
    epoch: u64,
    first_cpu: u64,
    cpu: u64,
    field_cpu: u64,
    open_tick: u64,
    seal: u64,
    cpu_tick: u64,
    delivery_tick: u64,
    first: Option<Counts>,
    fence: Counts,
    index: u64,
    field_start: u64,
    first_index: u64,
    immediate: u64,
    queued: u64,
    replayed: usize,
    field_hash: Sha256,
    fields: Vec<[u8; 32]>,
}
impl<'a> Checker<'a> {
    pub fn new(
        start: u64,
        end: u64,
        saved: Option<&'a SavedQueue>,
        plan: Option<&'a ControllerPollReplay>,
    ) -> Result<Self> {
        Ok(Self {
            plan,
            deliveries: Vec::new(),
            sources: Vec::new(),
            saved,
            phase: Phase::Frame,
            start,
            frame: start,
            end,
            epoch: 0,
            first_cpu: 0,
            cpu: 0,
            field_cpu: 0,
            open_tick: 0,
            seal: 0,
            cpu_tick: 0,
            delivery_tick: 0,
            first: None,
            fence: Counts::default(),
            index: 0,
            field_start: 0,
            first_index: 0,
            immediate: 0,
            queued: 0,
            replayed: 0,
            field_hash: Sha256::new(),
            fields: Vec::new(),
        })
    }
    fn hash(&mut self, words: &[u64]) {
        for value in words {
            self.field_hash.update(value.to_le_bytes());
        }
    }
    pub fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        ensure!(
            e.frame == self.frame && self.frame < self.end,
            "event outside Wii VI field"
        );
        let tick = e.clock.tick;
        let n = |key: &str| {
            e.payload[key]
                .as_u64()
                .with_context(|| format!("missing Wii ACL {key}"))
        };
        let cpu_fence = if self.saved.is_some() {
            ppc::FENCE
        } else {
            FRAME_FENCE
        };
        let last = self.frame + 1 == self.end;
        match (self.phase, e.class.as_str()) {
            (Phase::Frame, "frame_boundary") => {
                self.phase = if self.frame == self.start {
                    Phase::OpenCpu
                } else {
                    Phase::OpenDevice
                };
                self.field_hash.update(b"emucap-wii-remote1-ios-field-v1\0");
                self.hash(&[self.frame]);
            }
            (Phase::OpenCpu, id) if id == cpu_fence => {
                self.cpu = n("ordinal")?;
                self.epoch = n("epoch")?;
                ensure!(
                    self.epoch > 0
                        && (self.saved.is_none() || self.cpu == 0)
                        && e.payload["closing"] == false
                        && e.clock.domain == ppc::CLOCK,
                    "invalid Wii PPC opening"
                );
                self.first_cpu = self.cpu;
                self.open_tick = tick;
                self.seal = tick;
                self.phase = Phase::OpenDevice;
            }
            (Phase::OpenDevice | Phase::Events, wii_acl::FENCE) => {
                let close = self.phase == Phase::Events;
                let count = Counts {
                    immediate: n("immediate")?,
                    queued: n("queued")?,
                    next_source_ordinal: n("next_source_ordinal")?,
                    pending: n("pending")?,
                    dropped: n("dropped")?,
                };
                let index = n("ordinal")?;
                ensure!(
                    count.pending <= 100
                        && count.pending <= count.next_source_ordinal
                        && e.clock.domain == wii_acl::CLOCK
                        && e.payload["closing"] == close
                        && n("epoch")? == self.epoch
                        && n("next_cpu_ordinal")? == self.cpu
                        && count.immediate.checked_add(count.queued) == Some(index),
                    "invalid Wii native delivery fence"
                );
                if self.first.is_none() {
                    if self.saved.is_some() {
                        ensure!(
                            index == 0 && count.dropped == 0,
                            "Wii opening differs from saved native queue"
                        );
                    }
                    self.first = Some(count);
                    self.first_index = index;
                    self.index = index;
                    self.fence = count;
                    self.immediate = count.immediate;
                    self.queued = count.queued;
                }
                ensure!(
                    self.index == index
                        && self.immediate == count.immediate
                        && self.queued == count.queued,
                    "Wii ACL delivery counters differ"
                );
                if close {
                    self.fence
                        .validate_end(count, self.index - self.field_start)?;
                    ensure!(
                        tick >= self.delivery_tick && tick >= self.cpu_tick,
                        "Wii VI fence excludes delivered source or clock"
                    );
                    self.sources.push(super::wii_acl_sources::Field {
                        first: self.fence,
                        end: count,
                        epoch: self.epoch,
                        start_tick: self.seal,
                        end_tick: tick,
                        deliveries: std::mem::take(&mut self.deliveries),
                    });
                    self.seal = tick;
                    self.phase = if last {
                        Phase::CloseCpu
                    } else {
                        Phase::Complete
                    };
                } else {
                    ensure!(
                        self.fence == count && tick == self.seal,
                        "Wii VI opening counters or tick differ"
                    );
                    self.delivery_tick = tick;
                    self.cpu_tick = tick;
                    self.field_start = index;
                    self.field_cpu = self.cpu;
                    self.phase = Phase::Events;
                }
                self.fence = count;
                self.hash(&[
                    0,
                    close.into(),
                    tick,
                    index,
                    self.cpu,
                    count.immediate,
                    count.queued,
                    count.next_source_ordinal,
                    count.pending,
                    count.dropped,
                ]);
            }
            (Phase::Events, ppc::CPU) => {
                ensure!(
                    e.clock.domain == ppc::CLOCK
                        && n("epoch")? == self.epoch
                        && n("ordinal")? == self.cpu,
                    "Wii PPC dispatch ordering differs"
                );
                let block = hex::decode(
                    e.payload["block_hex"]
                        .as_str()
                        .context("missing Wii EIB1 data")?,
                )?;
                let h = instruction_block::decode(Schema::Dolphin, &block, |_, t, _, _| {
                    ensure!(t >= self.cpu_tick, "Wii dispatch tick regressed");
                    self.cpu_tick = t;
                    Ok(())
                })?;
                ensure!(
                    h.ordinal == self.cpu && h.rows == n("rows")? && h.tick == tick,
                    "invalid Wii PPC block header"
                );
                self.cpu = self
                    .cpu
                    .checked_add(h.rows)
                    .context("Wii PPC ordinal overflow")?;
                ensure!(
                    self.cpu - self.field_cpu <= instruction_block::MAX_ROWS_PER_FRAME,
                    "Wii PPC field exceeds bound"
                );
            }
            (Phase::Events, wii_acl::PUBLICATION) => {
                let p: Delivery = serde_json::from_value(e.payload.clone())?;
                ensure!(
                    p.epoch == self.epoch
                        && p.index == self.index
                        && p.next_cpu_ordinal == self.cpu
                        && e.clock.domain == wii_acl::CLOCK
                        && tick >= self.delivery_tick
                        && self.index - self.field_start < 8192,
                    "invalid Wii delivery order or clock"
                );
                let entry = self
                    .plan
                    .map(|plan| {
                        plan.entries
                            .get(self.replayed)
                            .context("unexpected extra Wii Remote report")
                    })
                    .transpose()?;
                p.validate(tick, entry)?;
                self.deliveries.push((&p).into());
                self.index = self.index.checked_add(1).context("Wii delivery overflow")?;
                if p.queued {
                    self.queued += 1;
                } else {
                    self.immediate += 1;
                }
                self.replayed += usize::from(p.replayed);
                self.delivery_tick = tick;
                self.hash(&[
                    1,
                    tick,
                    p.index,
                    self.cpu,
                    p.source_ordinal,
                    p.source_tick,
                    p.inherited.into(),
                    if p.inherited { p.source_epoch } else { 0 },
                    p.queued.into(),
                    p.handle.into(),
                    p.cid.into(),
                    p.report_id.into(),
                    p.guest_address.into(),
                    p.ios_request_address.into(),
                    p.endpoint.into(),
                    p.replayed.into(),
                    p.supplied_word.into(),
                ]);
                self.field_hash.update(hex::decode(&p.native_report_hex)?);
                self.field_hash.update(hex::decode(&p.applied_report_hex)?);
            }
            (Phase::CloseCpu, id) if id == cpu_fence => {
                ensure!(
                    e.clock.domain == ppc::CLOCK
                        && e.payload["closing"] == true
                        && n("epoch")? == self.epoch
                        && n("ordinal")? == self.cpu
                        && tick == self.seal,
                    "Wii PPC close differs from IOS field"
                );
                self.phase = Phase::Complete;
            }
            (Phase::Complete, "frame_completed") => {
                self.fields
                    .push(std::mem::take(&mut self.field_hash).finalize().into());
                self.frame += 1;
                self.phase = if last { Phase::Finished } else { Phase::Frame };
            }
            _ => anyhow::bail!("unexpected Wii field event {}", e.class),
        }
        Ok(())
    }
    pub fn finish(self) -> Result<Evidence> {
        ensure!(
            self.phase == Phase::Finished
                && self.plan.is_none_or(|p| p.entries.len() == self.replayed),
            "incomplete Wii field or replay"
        );
        let mut sources = super::wii_acl_sources::Queue::new(
            self.sources.first().context("empty Wii source interval")?,
            self.saved,
        )?;
        for field in &self.sources {
            sources.observe(field)?;
        }
        Ok(Evidence {
            sources: self.sources,
            interval: Interval {
                first: self.first.context("missing Wii opening")?,
                end: self.fence,
            },
            coordinates: super::dolphin_controller_interval::Coordinates {
                start: self.first_index,
                end: self.index,
                open_tick: self.open_tick,
                close_tick: self.seal,
                first_cpu: self.first_cpu,
                end_cpu: self.cpu,
                epoch: self.epoch,
                replayed: self.replayed as u64,
                fields: self.fields,
            },
        })
    }
}
