//! Sealed direct Z80 FM writes in a two-CPU Mega Drive scheduler interval.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

pub(super) const EVENT: &str = "md_z80_ym2612_write";
pub(super) const FENCE: &str = "md_z80_ym2612_write_fence";

#[derive(Default)]
pub(super) struct Fm {
    pub owner: Option<[u64; 5]>, // scheduler ordinal, local ordinal, Z80 tick, PC, opcode
    pub cursor: Option<u64>,
    pub close: Option<(u64, u64)>,
    last_master: Option<u64>,
    frame_base: Option<(u64, u64)>,
    hash: Sha256,
}

impl Fm {
    pub fn fence(&mut self, event: &EventEnvelope, next: u64, closing: bool) -> Result<u64> {
        let ordinal = number(event, "ordinal")?;
        ensure!(
            self.close.is_none() && number(event, "next_scheduler_ordinal")? == next,
            "YM2612 fence scheduler position differs"
        );
        ensure!(
            event.payload["native_sha256"].as_str()
                == Some(&hex::encode(self.hash.clone().finalize())),
            "native YM2612 write digest differs"
        );
        if closing {
            ensure!(
                self.cursor == Some(ordinal),
                "YM2612 closing write count differs"
            );
            self.close = Some((event.sequence, event.clock.tick));
        } else {
            ensure!(self.cursor.is_none(), "duplicate YM2612 opening fence");
            self.cursor = Some(ordinal);
        }
        Ok(ordinal)
    }

    pub fn access(
        &mut self,
        event: &EventEnvelope,
        next: u64,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        let n = |key| number(event, key);
        let ordinal = n("ordinal")?;
        let (local, scheduler, tick, master) = (
            n("owner_ordinal")?,
            n("scheduler_ordinal")?,
            n("owner_tick")?,
            n("master_tick")?,
        );
        let (pc, address, latch) = (
            u16::try_from(n("pc")?)?,
            u16::try_from(n("address")?)?,
            u16::try_from(n("latch")?)?,
        );
        let (opcode, data, kind) = (
            u8::try_from(n("opcode")?)?,
            u8::try_from(n("data")?)?,
            u8::try_from(n("kind")?)?,
        );
        let (relative, samples) = (
            u32::try_from(n("frame_tick")?)?,
            u32::try_from(n("samples_run")?)?,
        );
        let (sample, stored) = (
            u16::try_from(n("next_sample")?)?,
            u16::try_from(n("stored")?)?,
        );
        ensure!(
            self.cursor == Some(ordinal) && self.close.is_none(),
            "YM2612 write count or order differs"
        );
        ensure!(
            scheduler.checked_add(1) == Some(next)
                && self.owner == Some([scheduler, local, tick, pc.into(), opcode.into()]),
            "YM2612 write differs from its native Z80 owner"
        );
        ensure!(
            self.last_master.is_none_or(|prev| prev <= master)
                && master <= event.clock.tick
                && u64::from(relative) <= master,
            "YM2612 device timestamp differs"
        );
        let base = master - u64::from(relative);
        if let Some((frame, previous)) = self.frame_base {
            ensure!(
                if frame == event.frame {
                    base == previous
                } else {
                    base >= previous
                },
                "YM2612 frame-relative timestamp differs"
            );
        }
        self.frame_base = Some((event.frame, base));
        self.last_master = Some(master);
        ensure!(
            (0x4000..0x6000).contains(&address)
                && latch <= 511
                && match kind {
                    0 => samples == 0 && sample == 0 && stored == 256,
                    1 =>
                        address & 1 == 0
                            && latch == (u16::from(data) | ((address & 2) << 7))
                            && samples == 0
                            && sample == 0
                            && stored == 256,
                    2 =>
                        address & 1 == 1
                            && (1..=1008).contains(&sample)
                            && stored
                                == if (0x100..0x130).contains(&latch) {
                                    256
                                } else {
                                    u16::from(data)
                                },
                    _ => false,
                },
            "YM2612 write conflicts with port, native latch or chip register result"
        );
        let mut raw = Vec::with_capacity(61);
        for value in [ordinal, local, scheduler, tick, master] {
            raw.extend(value.to_le_bytes());
        }
        for value in [relative, samples] {
            raw.extend(value.to_le_bytes());
        }
        for value in [sample, pc, address, latch] {
            raw.extend(value.to_le_bytes());
        }
        raw.extend([opcode, data, kind]);
        raw.extend(stored.to_le_bytes());
        self.hash.update(&raw);
        if let Some(hash) = guest {
            hash.update(b"md_z80_ym2612_write\0");
            hash.update(event.frame.to_le_bytes());
            hash.update(&raw);
        }
        self.cursor = Some(
            ordinal
                .checked_add(1)
                .context("YM2612 write count overflow")?,
        );
        Ok(())
    }
}
