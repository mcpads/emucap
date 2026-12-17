//! Actual aligned SCU direct DMA sound-RAM reads and high work-RAM writes.
use super::{event::EventEnvelope, instruction_trace::number};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(super) const SERVICE: &str = "saturn_scu_dma_transfer";
pub(super) const FENCE: &str = "saturn_scu_dma_fence";
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize)]
pub struct Counters {
    pub reads: u64,
    pub writes: u64,
}
impl Counters {
    fn ordinal(self) -> Result<u64> {
        self.reads
            .checked_add(self.writes)
            .context("SCU counter overflow")
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Buffered {
    source_ordinal: u64,
    source: u64,
    destination: u64,
    word: u64,
}
#[derive(Default)]
pub(super) struct Observed {
    cursor: Option<Counters>,
    closed: bool,
    pending: [Option<Buffered>; 3],
    digest: Sha256,
}
impl Observed {
    pub(super) fn closed(&self) -> bool {
        self.closed
    }
    pub(super) fn position(&self) -> Option<Counters> {
        self.cursor
    }
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        dispatch: u64,
        shared: u64,
        hash: Option<&mut Sha256>,
    ) -> Result<()> {
        let ordinal = number(e, "ordinal")?;
        ensure!(
            e.clock.tick == ordinal
                && number(e, "next_dispatch")? == dispatch
                && number(e, "next_shared")? == shared,
            "SCU DMA CPU or bus frontier mismatch"
        );
        if e.class == FENCE {
            let pos = Counters {
                reads: number(e, "reads")?,
                writes: number(e, "writes")?,
            };
            ensure!(
                pos.ordinal()? == ordinal && self.pending.iter().all(Option::is_none),
                "SCU DMA endpoints require paired source and destination services"
            );
            ensure!(
                e.payload["native_sha256"].as_str()
                    == Some(&hex::encode(self.digest.clone().finalize())),
                "SCU DMA native service hash mismatch"
            );
            if e.payload["closing"] == true {
                ensure!(
                    self.cursor == Some(pos) && !self.closed,
                    "SCU DMA closing counter mismatch"
                );
                self.closed = true;
            } else {
                ensure!(self.cursor.is_none(), "duplicate SCU DMA opening");
                self.cursor = Some(pos);
            }
            return Ok(());
        }
        let pos = self
            .cursor
            .as_mut()
            .context("SCU DMA service before opening fence")?;
        ensure!(
            !self.closed && ordinal == pos.ordinal()?,
            "SCU DMA service order mismatch"
        );
        let write = e.payload["write"]
            .as_bool()
            .context("missing SCU DMA direction")?;
        let level = number(e, "level")?;
        let level_slot = self
            .pending
            .get_mut(usize::try_from(level)?)
            .context("invalid SCU DMA level")?;
        let b = Buffered {
            source_ordinal: number(e, "source_ordinal")?,
            source: number(e, "source")?,
            destination: number(e, "destination")?,
            word: number(e, "word")?,
        };
        ensure!(
            (0x05a00000..0x05a80000).contains(&b.source)
                && (0x06000000..0x06100000).contains(&b.destination)
                && (b.source | b.destination) & 3 == 0,
            "SCU DMA operand outside supported RAM or alignment"
        );
        let count = if write {
            ensure!(
                level_slot.take() == Some(b),
                "SCU DMA write differs from source buffer"
            );
            &mut pos.writes
        } else {
            ensure!(
                b.source_ordinal == ordinal && level_slot.replace(b).is_none(),
                "SCU DMA read replaced a pending source"
            );
            &mut pos.reads
        };
        *count = count.checked_add(1).context("SCU DMA counter overflow")?;
        let mut raw = [0u8; 72];
        for (cell, v) in raw.as_chunks_mut::<8>().0.iter_mut().zip([
            ordinal,
            u64::from(write),
            level,
            b.source_ordinal,
            b.source,
            b.destination,
            b.word,
            dispatch,
            shared,
        ]) {
            cell.copy_from_slice(&v.to_le_bytes());
        }
        self.digest.update(raw);
        if let Some(h) = hash {
            h.update(b"saturn_scu_dma_transfer/v1\0");
            h.update(e.frame.to_le_bytes());
            h.update(raw);
        }
        Ok(())
    }
}
