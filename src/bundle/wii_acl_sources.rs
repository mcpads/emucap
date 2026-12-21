//! Carry the identities of at most one native Bluetooth queue across VI fields.
use super::{
    wii_acl::{Counts, Delivery},
    wii_acl_queue::{SavedQueue, SavedReport},
};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, VecDeque};

#[derive(Debug, Clone)]
pub(super) struct Source {
    pub report: SavedReport,
    pub queued: bool,
    pub inherited: bool,
}
impl From<&Delivery> for Source {
    fn from(p: &Delivery) -> Self {
        Self {
            report: SavedReport {
                id: p.report_id,
                cid: p.cid,
                ordinal: p.source_ordinal,
                tick: p.source_tick,
                epoch: p.source_epoch,
                native_hex: if p.inherited {
                    p.native_report_hex.clone()
                } else {
                    String::new()
                },
            },
            queued: p.queued,
            inherited: p.inherited,
        }
    }
}
#[derive(Debug, Clone)]
pub(super) struct Field {
    pub first: Counts,
    pub end: Counts,
    pub epoch: u64,
    pub start_tick: u64,
    pub end_tick: u64,
    pub deliveries: Vec<Source>,
}
pub(super) struct Queue {
    first_source: u64,
    first_tick: u64,
    unknown: u64,
    saved: Option<VecDeque<SavedReport>>,
    generated: BTreeMap<u64, (u64, u64)>,
    last_queued: Option<u64>,
    last_immediate: Option<u64>,
}
impl Queue {
    pub fn new(field: &Field, saved: Option<&SavedQueue>) -> Result<Self> {
        let reports = saved.map(SavedQueue::reports).transpose()?;
        ensure!(
            saved.is_none_or(|q| q.next_source_ordinal == field.first.next_source_ordinal)
                && reports
                    .as_ref()
                    .is_none_or(|r| r.len() as u64 == field.first.pending),
            "Wii source queue does not start at the declared marker"
        );
        Ok(Self {
            first_source: field.first.next_source_ordinal,
            first_tick: field.start_tick,
            unknown: if saved.is_none() {
                field.first.pending
            } else {
                0
            },
            saved: reports,
            generated: BTreeMap::new(),
            last_queued: None,
            last_immediate: None,
        })
    }
    fn pending(&self) -> u64 {
        self.unknown
            + self.generated.len() as u64
            + self.saved.as_ref().map_or(0, |q| q.len() as u64)
    }
    pub fn observe(&mut self, f: &Field) -> Result<()> {
        let amount = f
            .end
            .next_source_ordinal
            .checked_sub(f.first.next_source_ordinal)
            .context("Wii source ordinal regressed")?;
        ensure!(
            self.pending() == f.first.pending
                && amount <= 8192 + 100
                && f.deliveries.len() <= 8192
                && f.start_tick <= f.end_tick,
            "invalid Wii source window"
        );
        for ordinal in f.first.next_source_ordinal..f.end.next_source_ordinal {
            ensure!(
                self.generated
                    .insert(ordinal, (f.start_tick, f.end_tick))
                    .is_none(),
                "duplicate Wii source generation"
            );
        }
        for delivery in &f.deliveries {
            let s = &delivery.report;
            let last = if delivery.queued {
                &mut self.last_queued
            } else {
                &mut self.last_immediate
            };
            ensure!(
                last.is_none_or(|v| v < s.ordinal),
                "Wii delivery source regressed at field seam"
            );
            *last = Some(s.ordinal);
            if s.ordinal < self.first_source {
                ensure!(
                    delivery.queued && s.tick <= self.first_tick,
                    "Wii initial pending source did not precede observation"
                );
                if let Some(saved) = &mut self.saved {
                    ensure!(
                        delivery.inherited && saved.pop_front().as_ref() == Some(s),
                        "Wii inherited report differs from marked queue at field seam"
                    );
                } else {
                    self.unknown = self
                        .unknown
                        .checked_sub(1)
                        .context("additional Wii report predates the opening")?;
                }
            } else {
                let (start, end) = self
                    .generated
                    .remove(&s.ordinal)
                    .context("Wii report was already consumed or not generated")?;
                ensure!(
                    !delivery.inherited
                        && s.epoch == f.epoch
                        && (start..=end).contains(&s.tick)
                        && (delivery.queued || s.ordinal >= f.first.next_source_ordinal),
                    "Wii source clock or ownership differs"
                );
            }
        }
        ensure!(
            self.pending() == f.end.pending && f.end.pending <= 100,
            "Wii source backlog differs from native close"
        );
        Ok(())
    }
}
