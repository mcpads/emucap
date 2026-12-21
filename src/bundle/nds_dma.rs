//! Main RAM DMA writes in service order at the native joint CPU frontier.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::{
    RecordingManifest, RecordingOrigin, RecordingRequest, RuntimeIdentity,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(crate) const EVENT: &str = "nds_main_ram_dma_beat";
pub(crate) const FENCE: &str = "nds_main_ram_dma_fence";
pub(crate) const CLOCK: &str = "desmume.dispatch_order";
pub(crate) const FIELDS: [&str; 14] = [
    "sequence",
    "next_global_ordinal",
    "next_arm9_ordinal",
    "next_arm7_ordinal",
    "scheduler_tick",
    "cpu_id",
    "channel",
    "mode",
    "width",
    "source",
    "destination",
    "value",
    "beat_index",
    "batch_beats",
];
const CPU: &str = "nds_scheduler_instruction";
const CPU_FENCE: &str = "nds_scheduler_instruction_fence";

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    req: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let has = |id: &str| req.event_classes.iter().any(|c| c.id == id);
    let (event, fence) = if has(super::nds_dma_irq::EVENT) || has(super::nds_dma_irq::FENCE) {
        (super::nds_dma_irq::EVENT, super::nds_dma_irq::FENCE)
    } else {
        (EVENT, FENCE)
    };
    if !has(event) && !has(fence) {
        return Ok(());
    }
    let expected = [
        "frame_boundary",
        "frame_completed",
        CPU,
        CPU_FENCE,
        event,
        fence,
    ];
    ensure!(
        runtime.system == "nds"
            && runtime.adapter_id == "desmume-nds-rust-gdb"
            && origin == RecordingOrigin::NextFrameBoundary
            && req.event_classes.len() == expected.len()
            && expected.into_iter().all(has),
        "DMA requires both CPUs, both DMA classes and complete NDS VBlank frames"
    );
    ensure!(
        req.warmup_frames == 0
            && req.event_arming.is_empty()
            && req.event_filters.is_empty()
            && req.poll_replay.is_none()
            && req.input_movie.is_none()
            && req.initial_state.is_none()
            && req.save_start.is_none()
            && req.start_on.is_none()
            && req.stop_on.is_none(),
        "DMA requires an unfiltered neutral interval"
    );
    Ok(())
}
pub(super) fn selected(m: &RecordingManifest) -> Result<bool> {
    validate_request(&m.runtime, &m.request, m.scope.origin)?;
    Ok(m.request.event_classes.iter().any(|c| c.id == EVENT))
}
pub(crate) fn valid_beat(row: &[u64; 14]) -> bool {
    let &[_, global, arm9, arm7, _, cpu, channel, mode, width, source, dest, value, index, total] =
        row;
    let address_ok = |a: u64| (0x0200_0000..0x0240_0000).contains(&a) && a.is_multiple_of(width);
    arm9.checked_add(arm7) == Some(global)
        && cpu < 2
        && channel < 4
        && mode <= 9
        && matches!(width, 2 | 4)
        && address_ok(source)
        && address_ok(dest)
        && index < total
        && total <= u32::MAX.into()
        && value
            <= if width == 2 {
                u16::MAX.into()
            } else {
                u32::MAX.into()
            }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub first_sequence: u64,
    pub end_sequence: u64,
    pub beats_by_cpu: [u64; 2],
    pub bytes_by_cpu: [u64; 2],
    pub first_scheduler_tick: Option<u64>,
    pub last_scheduler_tick: Option<u64>,
}
impl Interval {
    pub(super) fn empty(seq: u64) -> Self {
        Self {
            first_sequence: seq,
            end_sequence: seq,
            beats_by_cpu: [0; 2],
            bytes_by_cpu: [0; 2],
            first_scheduler_tick: None,
            last_scheduler_tick: None,
        }
    }
    pub(super) fn extend(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.end_sequence == other.first_sequence,
            "DMA count changed at seam"
        );
        if let (Some(a), Some(b)) = (self.last_scheduler_tick, other.first_scheduler_tick) {
            ensure!(a <= b, "DMA scheduler went backward across seam");
        }
        self.first_scheduler_tick = self.first_scheduler_tick.or(other.first_scheduler_tick);
        self.last_scheduler_tick = other.last_scheduler_tick.or(self.last_scheduler_tick);
        self.end_sequence = other.end_sequence;
        for i in 0..2 {
            self.beats_by_cpu[i] = self.beats_by_cpu[i]
                .checked_add(other.beats_by_cpu[i])
                .context("DMA count overflow")?;
            self.bytes_by_cpu[i] = self.bytes_by_cpu[i]
                .checked_add(other.bytes_by_cpu[i])
                .context("DMA byte count overflow")?;
        }
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Observed {
    interval: Option<Interval>,
    pub(super) lifecycle: super::nds_dma_irq::Observed,
    frame: Option<u64>,
    phase: u8,
    epoch: Option<u64>,
    local: [u64; 2],
    first_sequence: u64,
}
impl Observed {
    pub(super) fn result(&self) -> Result<Interval> {
        ensure!(self.phase == 0, "unterminated DMA frame");
        self.interval.context("missing DMA fences")
    }
    pub(super) fn observe(&mut self, e: &EventEnvelope, hash: Option<&mut Sha256>) -> Result<()> {
        let n = |k| number(e, k);
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(self.phase == 0, "repeated DMA frame");
                self.phase = 1;
                self.frame = Some(e.frame);
                return Ok(());
            }
            "frame_completed" => {
                ensure!(
                    self.phase == 3 && self.frame.take() == Some(e.frame),
                    "DMA frame missing fences"
                );
                self.phase = 0;
                return Ok(());
            }
            _ => ensure!(self.frame == Some(e.frame), "DMA event outside frame"),
        }
        let epoch = n("epoch")?;
        ensure!(
            self.epoch.replace(epoch).is_none_or(|x| x == epoch),
            "DMA epoch differs from CPU"
        );
        if e.class == CPU_FENCE && e.payload["closing"] == false {
            ensure!(
                self.phase == 1 && self.interval.is_none(),
                "unexpected CPU opening"
            );
            self.local = [n("arm9_ordinal")?, n("arm7_ordinal")?];
            return Ok(());
        }
        let global = self.local[0]
            .checked_add(self.local[1])
            .context("CPU frontier overflow")?;
        match e.class.as_str() {
            CPU_FENCE => ensure!(
                self.phase == 3
                    && n("ordinal")? == global
                    && [n("arm9_ordinal")?, n("arm7_ordinal")?] == self.local,
                "DMA frontier differs from CPU close"
            ),
            FENCE | super::nds_dma_irq::FENCE => {
                let seq = n("native_count")?;
                ensure!(
                    e.clock.tick == global && n("dispatch_ordinal")? == global,
                    "DMA fence outside CPU frontier"
                );
                let interval = self.interval.get_or_insert_with(|| Interval::empty(seq));
                ensure!(interval.end_sequence == seq, "DMA count mismatch");
                if e.payload["closing"] == false {
                    ensure!(self.phase == 1, "unexpected DMA opening");
                    self.first_sequence = seq;
                    self.phase = 2;
                } else {
                    ensure!(
                        self.phase == 2
                            && seq
                                .checked_sub(self.first_sequence)
                                .is_some_and(|n| n <= 65536),
                        "invalid DMA closing count"
                    );
                    self.phase = 3;
                }
            }
            CPU => {
                let cpu = usize::try_from(n("cpu_id")?)?;
                ensure!(
                    self.phase == 2
                        && cpu < 2
                        && n("ordinal")? == global
                        && n("local_ordinal")? == self.local[cpu],
                    "DMA component ordinal mismatch"
                );
                self.lifecycle.dispatch(cpu, e)?;
                self.local[cpu] = self.local[cpu]
                    .checked_add(1)
                    .context("CPU ordinal overflow")?;
            }
            super::nds_dma_irq::EVENT => {
                let span = self
                    .interval
                    .as_mut()
                    .context("DMA IRQ transition outside fences")?;
                ensure!(
                    self.phase == 2
                        && n("sequence")? == span.end_sequence
                        && e.clock.tick == global
                        && n("next_global_ordinal")? == global
                        && [n("next_arm9_ordinal")?, n("next_arm7_ordinal")?] == self.local,
                    "DMA IRQ sequence or CPU frontier disagrees"
                );
                self.lifecycle.observe(e, span.first_sequence, hash)?;
                span.end_sequence = span
                    .end_sequence
                    .checked_add(1)
                    .context("DMA IRQ sequence overflow")?;
            }
            EVENT => {
                let mut row = [0; 14];
                for (v, k) in row.iter_mut().zip(FIELDS) {
                    *v = n(k)?;
                }
                let span = self
                    .interval
                    .as_mut()
                    .context("DMA beat before first fence")?;
                ensure!(
                    self.phase == 2
                        && valid_beat(&row)
                        && row[0] == span.end_sequence
                        && row[1] == global
                        && row[2..4] == self.local
                        && e.clock.tick == global,
                    "DMA beat at incorrect CPU frontier or address"
                );
                let tick = row[4];
                ensure!(
                    span.last_scheduler_tick.is_none_or(|p| p <= tick),
                    "DMA scheduler tick went backward"
                );
                span.first_scheduler_tick.get_or_insert(tick);
                span.last_scheduler_tick = Some(tick);
                let cpu = row[5] as usize;
                span.end_sequence = span
                    .end_sequence
                    .checked_add(1)
                    .context("DMA sequence overflow")?;
                span.beats_by_cpu[cpu] += 1;
                span.bytes_by_cpu[cpu] += row[8];
                if let Some(h) = hash {
                    h.update(b"nds-main-ram-dma-beat-v1\0");
                    h.update(e.frame.to_le_bytes());
                    for v in row {
                        h.update(v.to_le_bytes());
                    }
                }
            }
            _ => anyhow::bail!("unexpected DMA archive class"),
        }
        Ok(())
    }
}
