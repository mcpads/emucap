//! One admitted main-RAM to wave-RAM copy, its Holly completion and later ARM fetches.
use super::event::EventEnvelope;
use super::instruction_receipt::number;
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;

pub(crate) const ROW: &str = "dreamcast_aica_wave_dma";
pub(crate) const FENCE: &str = "dreamcast_aica_wave_dma_fence";
pub(crate) const PIN: &str = "280d3c1e9ebeb0f1e0ea19c185a138d4011d29b85f70fa78707c3a34a48e5b95";

#[derive(Default, Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Proof {
    pub first_transfer: u64,
    pub end_transfer: u64,
    pub first_row: u64,
    pub end_row: u64,
    pub bytes_copied: u64,
    pub words_overwritten_by_sh4: u64,
    pub first_fetch_equal: u64,
    pub first_fetch_different: u64,
}

#[derive(Default)]
pub(super) struct Observed {
    pub proof: Option<Proof>,
    copy: Option<(u64, u64, u64, u64)>, // source, destination, length, scheduler tick at actual copy
    offset: u64,
    scheduler: u64,
    pub(super) pending: BTreeMap<u32, u32>,
}
impl Observed {
    pub fn fence(&mut self, e: &EventEnvelope) -> Result<()> {
        let transfers = number(e, "dma_count")?;
        let rows = number(e, "dma_rows")?;
        if e.payload["closing"] == true {
            let p = self.proof.as_ref().context("missing G2 opening fence")?;
            ensure!(
                self.copy.is_none() && p.end_transfer == transfers && p.end_row == rows,
                "G2 DMA closing counts or pending completion differ"
            );
        } else {
            ensure!(self.proof.is_none(), "duplicate G2 DMA opening");
            self.proof = Some(Proof {
                first_transfer: transfers,
                end_transfer: transfers,
                first_row: rows,
                end_row: rows,
                ..Default::default()
            });
        }
        Ok(())
    }

    pub fn store(&mut self, address: u32) {
        if self.pending.remove(&address).is_some() {
            if let Some(proof) = &mut self.proof {
                proof.words_overwritten_by_sh4 += 1;
            }
        }
    }

    pub fn fetch(&mut self, address: u32, op: u32) {
        if let (Some(value), Some(proof)) = (self.pending.remove(&address), &mut self.proof) {
            if value == op {
                proof.first_fetch_equal += 1;
            } else {
                proof.first_fetch_different += 1;
            }
        }
    }
    pub fn row(&mut self, e: &EventEnvelope, direct: &mut BTreeMap<u32, u32>) -> Result<()> {
        let p = self.proof.as_mut().context("missing G2 DMA opening")?;
        let src = number(e, "source")?;
        let dst = number(e, "destination")?;
        let length = number(e, "length")?;
        let part = number(e, "part_offset")?;
        let scheduler = number(e, "scheduler_tick")?;
        ensure!(
            number(e, "sequence")? == p.end_row
                && number(e, "transfer")? == p.end_transfer
                && scheduler >= self.scheduler,
            "G2 DMA sequence, transfer or scheduler tick differs"
        );
        self.scheduler = scheduler;
        ensure!(
            (0x0c000000..0x0d000000).contains(&src)
                && (0x00800000..0x00a00000).contains(&dst)
                && length > 0
                && (src | dst | length) & 31 == 0
                && length <= 0x0d000000 - src
                && length <= 0x00a00000 - dst,
            "G2 DMA physical span escapes system or wave RAM"
        );
        let bytes = hex::decode(
            e.payload["data_le"]
                .as_str()
                .context("missing G2 wave bytes")?,
        )?;
        if self.copy.is_none() {
            ensure!(part == 0 && !bytes.is_empty(), "missing actual G2 DMA copy");
            self.copy = Some((src, dst, length, scheduler));
            self.offset = 0;
        }
        let (source, dest, len, started) = self.copy.context("G2 DMA has no owner")?;
        ensure!(
            (src, dst, length, part) == (source, dest, len, self.offset),
            "G2 DMA address, length or copy offset differs"
        );
        if e.payload["completed"] == true {
            // Pinned Write_SB_ADST schedules four SH4 cycles per byte above 512 cycles.
            // Smaller transfers call dma_end_sched directly, without advancing the scheduler.
            let elapsed = scheduler
                .checked_sub(started)
                .context("G2 DMA completion clock regressed")?;
            ensure!(
                if length <= 128 {
                    elapsed == 0
                } else {
                    elapsed >= length * 4
                },
                "G2 DMA completion contradicts the native scheduler deadline"
            );
            ensure!(
                part == length
                    && bytes.is_empty()
                    && number(e, "istnrm")? & (1 << 15) != 0
                    && number(e, "adst")? == 0
                    && number(e, "adsusp")? & 0x10 != 0,
                "G2 DMA Holly completion lacks copied bytes or native register transition"
            );
            self.copy = None;
            p.end_transfer = p
                .end_transfer
                .checked_add(1)
                .context("G2 transfer overflow")?;
        } else {
            ensure!(
                part < length
                    && bytes.len() as u64 == (length - part).min(256)
                    && scheduler == started
                    && number(e, "istnrm")? == 0
                    && number(e, "adst")? == 0
                    && number(e, "adsusp")? == 0,
                "invalid G2 DMA copy chunk"
            );
            for (i, word) in bytes.as_chunks::<4>().0.iter().enumerate() {
                let at = (dst - 0x00800000 + part + 4 * i as u64) as u32;
                direct.remove(&at);
                self.pending.insert(at, u32::from_le_bytes(*word));
            }
            self.offset += bytes.len() as u64;
            p.bytes_copied += bytes.len() as u64;
        }
        p.end_row = p.end_row.checked_add(1).context("G2 DMA row overflow")?;
        Ok(())
    }
}
