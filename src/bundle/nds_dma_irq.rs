//! DMA completion and acknowledgment order at the joint ARM dispatch frontier.
use super::{event::EventEnvelope, instruction_trace::number};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(crate) const EVENT: &str = "nds_dma_irq_transition";
pub(crate) const FENCE: &str = "nds_dma_irq_fence";
pub(crate) const FIELDS: [&str; 20] = [
    "sequence",
    "next_global_ordinal",
    "next_arm9_ordinal",
    "next_arm7_ordinal",
    "scheduler_tick",
    "cpu_id",
    "kind",
    "channel",
    "irq_requested",
    "if_before",
    "if_after",
    "ie",
    "ime",
    "source_sequence_plus_one",
    "cpu_tick",
    "vector_pc",
    "vector_opcode",
    "main_ram_beat_count",
    "interrupted_pc",
    "old_cpsr",
];
const DMA_BITS: u64 = 0xf00;
fn sole_dma(mask: u64) -> Option<usize> {
    (mask.is_power_of_two() && mask & DMA_BITS != 0).then(|| (mask.trailing_zeros() - 8) as usize)
}
pub(crate) fn valid_row(r: &[u64; 20]) -> bool {
    let &[seq, global, a9, a7, _, cpu, kind, channel, requested, before, after, ie, ime, link, tick, vector, opcode, _, pc, cpsr] =
        r;
    if a9.checked_add(a7) != Some(global)
        || cpu > 1
        || requested > 1
        || ime > 1
        || [before, after, ie, pc, opcode, cpsr]
            .iter()
            .any(|&x| x > u32::MAX.into())
    {
        return false;
    }
    let no_cpu = link == 0 && tick == 0 && vector == 0 && opcode == 0 && pc == 0 && cpsr == 0;
    match kind {
        0 => channel < 4 && no_cpu && after == before | (requested << (8 + channel)),
        1 => {
            channel == 4
                && requested == 0
                && no_cpu
                && (before ^ after) & DMA_BITS != 0
                && after & !before == 0
        }
        2 => {
            channel == 4
                && requested == 0
                && after == before
                && before & ie != 0
                && ime == 1
                && cpsr & 0x80 == 0
                && matches!(vector, 0x18 | 0xffff0018)
                && (cpu == 0 || vector == 0x18)
                && link <= seq
                && (link == 0 || sole_dma(before & ie).is_some())
        }
        _ => false,
    }
}

// None means that no state for this channel was observed at the window edge.
// Some(0) means that a clear or coalesced request removed unique ownership.
type Sources = [[Option<u64>; 4]; 2];
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Default)]
pub struct Interval {
    pub first_sequence: u64,
    pub end_sequence: u64,
    pub completions: [u64; 2],
    pub irq_requests: [u64; 2],
    pub acknowledgments: [u64; 2],
    pub cpu_acceptances: [u64; 2],
    pub uniquely_linked: [u64; 2],
    pub first_scheduler_tick: Option<u64>,
    pub last_scheduler_tick: Option<u64>,
    pub first_main_ram_beat_count: Option<u64>,
    pub last_main_ram_beat_count: Option<u64>,
    pub opening_dma_flags: [Option<u64>; 2],
    pub closing_dma_flags: [Option<u64>; 2],
    pub required_opening_sources: Sources,
    pub observed_source_updates: Sources,
}
impl Interval {
    pub(super) fn empty(seq: u64) -> Self {
        Self {
            first_sequence: seq,
            end_sequence: seq,
            ..Default::default()
        }
    }
    fn expect_source(&mut self, cpu: usize, ch: usize, source: u64) -> Result<()> {
        if let Some(known) =
            self.observed_source_updates[cpu][ch].or(self.required_opening_sources[cpu][ch])
        {
            ensure!(
                known == source,
                "NDS DMA IRQ source differs from observed stop or acknowledge"
            );
        } else {
            ensure!(
                source <= self.first_sequence,
                "NDS DMA IRQ source missing from interval"
            );
            self.required_opening_sources[cpu][ch] = Some(source);
        }
        Ok(())
    }
    pub(super) fn extend(&mut self, b: Self) -> Result<()> {
        ensure!(
            self.end_sequence == b.first_sequence,
            "NDS DMA IRQ native sequence seam"
        );
        for (last, first) in [
            (self.last_scheduler_tick, b.first_scheduler_tick),
            (self.last_main_ram_beat_count, b.first_main_ram_beat_count),
        ] {
            ensure!(
                last.zip(first).is_none_or(|(a, b)| a <= b),
                "NDS DMA IRQ scheduler or beat count regressed at seam"
            );
        }
        for cpu in 0..2 {
            ensure!(
                self.closing_dma_flags[cpu]
                    .zip(b.opening_dma_flags[cpu])
                    .is_none_or(|(a, b)| a == b),
                "NDS DMA IRQ pending flags changed across seam"
            );
            self.opening_dma_flags[cpu] = self.opening_dma_flags[cpu].or(b.opening_dma_flags[cpu]);
            self.closing_dma_flags[cpu] = b.closing_dma_flags[cpu].or(self.closing_dma_flags[cpu]);
            for ch in 0..4 {
                if let Some(required) = b.required_opening_sources[cpu][ch] {
                    self.expect_source(cpu, ch, required)?;
                }
                if let Some(update) = b.observed_source_updates[cpu][ch] {
                    self.observed_source_updates[cpu][ch] = Some(update);
                }
            }
            self.completions[cpu] += b.completions[cpu];
            self.irq_requests[cpu] += b.irq_requests[cpu];
            self.acknowledgments[cpu] += b.acknowledgments[cpu];
            self.cpu_acceptances[cpu] += b.cpu_acceptances[cpu];
            self.uniquely_linked[cpu] += b.uniquely_linked[cpu];
        }
        self.end_sequence = b.end_sequence;
        self.first_scheduler_tick = self.first_scheduler_tick.or(b.first_scheduler_tick);
        self.last_scheduler_tick = b.last_scheduler_tick.or(self.last_scheduler_tick);
        self.first_main_ram_beat_count = self
            .first_main_ram_beat_count
            .or(b.first_main_ram_beat_count);
        self.last_main_ram_beat_count =
            b.last_main_ram_beat_count.or(self.last_main_ram_beat_count);
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Observed {
    span: Option<Interval>,
    targets: [Option<[u64; 5]>; 2],
}
impl Observed {
    pub(super) fn dispatch(&mut self, cpu: usize, e: &EventEnvelope) -> Result<()> {
        if let Some(target) = self.targets[cpu].take() {
            let actual = [
                number(e, "cpu_tick")?,
                number(e, "pc")?,
                number(e, "opcode")?,
                number(e, "spsr")?,
                number(e, "r14")?,
            ];
            ensure!(
                actual[0] >= target[0]
                    && actual[1..] == target[1..]
                    && number(e, "cpsr")? == ((target[3] & !0x3f) | 0x92),
                "NDS DMA IRQ vector differs from next CPU dispatch"
            );
        }
        Ok(())
    }
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        first: u64,
        hash: Option<&mut Sha256>,
    ) -> Result<()> {
        let mut row = [0; 20];
        for (k, v) in FIELDS.iter().zip(row.iter_mut()) {
            *v = number(e, k)?;
        }
        ensure!(valid_row(&row), "invalid NDS DMA IRQ transition");
        let [seq, _, _, _, tick, cpu, kind, ch, requested, before, after, ie, _, link, cpu_tick, pc, opcode, count, interrupted, cpsr] =
            row;
        let span = self.span.get_or_insert_with(|| Interval::empty(first));
        ensure!(
            span.end_sequence == seq
                && span.last_scheduler_tick.is_none_or(|v| v <= tick)
                && span.last_main_ram_beat_count.is_none_or(|v| v <= count),
            "NDS DMA IRQ count or tick regressed"
        );
        span.end_sequence = seq.checked_add(1).context("DMA IRQ counter overflow")?;
        span.first_scheduler_tick.get_or_insert(tick);
        span.last_scheduler_tick = Some(tick);
        span.first_main_ram_beat_count.get_or_insert(count);
        span.last_main_ram_beat_count = Some(count);
        let cpu = cpu as usize;
        ensure!(
            span.closing_dma_flags[cpu].is_none_or(|flags| flags == before & DMA_BITS),
            "NDS DMA pending flags changed without a source event"
        );
        span.opening_dma_flags[cpu].get_or_insert(before & DMA_BITS);
        span.closing_dma_flags[cpu] = Some(after & DMA_BITS);
        match kind {
            0 => {
                span.completions[cpu] += 1;
                if requested == 1 {
                    span.irq_requests[cpu] += 1;
                    span.observed_source_updates[cpu][ch as usize] =
                        Some(if before & (1 << (8 + ch)) == 0 {
                            seq + 1
                        } else {
                            0
                        });
                }
            }
            1 => {
                span.acknowledgments[cpu] += 1;
                for (ch, source) in span.observed_source_updates[cpu].iter_mut().enumerate() {
                    if (before ^ after) & (1 << (8 + ch)) != 0 {
                        *source = Some(0);
                    }
                }
            }
            2 => {
                span.cpu_acceptances[cpu] += 1;
                ensure!(
                    self.targets[cpu]
                        .replace([cpu_tick, pc, opcode, cpsr, (interrupted + 4) & 0xffff_ffff])
                        .is_none(),
                    "NDS DMA IRQ repeated before vector dispatch"
                );
                if let Some(ch) = sole_dma(before & ie) {
                    span.expect_source(cpu, ch, link)?;
                }
                span.uniquely_linked[cpu] += u64::from(link != 0);
            }
            _ => unreachable!(),
        }
        if let Some(h) = hash {
            h.update(b"nds-dma-irq-transition-v1\0");
            h.update(e.frame.to_le_bytes());
            for n in row {
                h.update(n.to_le_bytes());
            }
        }
        Ok(())
    }
    pub(super) fn result(&self, native: super::nds_dma::Interval) -> Result<Interval> {
        ensure!(
            self.targets == [None; 2],
            "NDS DMA IRQ next vector not observed before window close"
        );
        let span = self
            .span
            .unwrap_or_else(|| Interval::empty(native.first_sequence));
        ensure!(
            span.first_sequence == native.first_sequence
                && span.end_sequence == native.end_sequence,
            "NDS DMA IRQ independent count mismatch"
        );
        Ok(span)
    }
}

#[cfg(test)]
#[path = "nds_dma_irq_tests.rs"]
mod tests;
