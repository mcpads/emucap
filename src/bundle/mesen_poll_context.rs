//! Pair a native controller observation with the immediately following CPU-ordered input sample.
use super::event::EventEnvelope;
use anyhow::{ensure, Context, Result};
use serde::Serialize;

pub(super) const CLASS: &str = "mesen_controller_poll_context";
pub(super) const HASH_DOMAIN: &[u8] = b"emucap-mesen-native-poll-context-v1\0";

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct Coverage {
    pub debugger_generation: Option<u64>,
}

impl Coverage {
    fn observe(&mut self, generation: u64) -> Result<()> {
        ensure!(
            generation > 0 && self.debugger_generation.is_none_or(|old| old == generation),
            "Mesen poll context debugger generation is zero or changed"
        );
        self.debugger_generation = Some(generation);
        Ok(())
    }

    pub(super) fn join(accumulated: &mut Option<Self>, window: Option<Self>) -> Result<()> {
        match (accumulated, window) {
            (Some(current), Some(next)) => {
                if let Some(generation) = next.debugger_generation {
                    current.observe(generation)?;
                }
            }
            (None, None) => (),
            _ => anyhow::bail!("Mesen poll context coverage changed between windows"),
        }
        Ok(())
    }
}

pub(super) struct Paired {
    frame: u64,
    tick: u64,
    epoch: u64,
    ordinal: u64,
    next_cpu: u64,
    native: u64,
    mask: u64,
}

fn number(e: &EventEnvelope, key: &str) -> Result<u64> {
    e.payload[key]
        .as_u64()
        .with_context(|| format!("missing poll context {key}"))
}

impl Paired {
    pub(super) fn read(e: &EventEnvelope, coverage: &mut Coverage) -> Result<Self> {
        ensure!(
            e.clock.domain == "mesen_master_clock",
            "invalid poll context clock"
        );
        coverage.observe(number(e, "debugger_generation")?)?;
        Ok(Self {
            frame: e.frame,
            tick: e.clock.tick,
            epoch: number(e, "epoch")?,
            ordinal: number(e, "ordinal")?,
            next_cpu: number(e, "main_cpu_boundary_count")?,
            native: number(e, "native_word")?,
            mask: number(e, "replay_mask")?,
        })
    }
    pub(super) fn validate(
        &self,
        e: &EventEnvelope,
        selector: u64,
        applied: u64,
        replayed: bool,
    ) -> Result<[u64; 2]> {
        let (mask, max) = match e.class.as_str() {
            "snes_controller_poll_with_cpu" if selector == 0x4016 => (0xfff, 0xfff),
            "gb_p1_read_with_cpu" if selector & !0x30 == 0xff00 => (0xf, 0xff),
            "gba_keyinput_read_with_cpu" if selector == 0x130 => (0xff, 0xff),
            "gba_keyinput_read_with_cpu" if selector == 0x131 => (0x03, 0xff),
            "gg_controller_read_with_cpu" if selector == 0 => (0x80, 0xff),
            "gg_controller_read_with_cpu" if matches!(selector, 0xc0 | 0xdc) => (0x3f, 0xff),
            "sms_controller_read_with_cpu" if selector <= 0xff && selector & 0xc1 == 0xc0 => {
                (0x3f, 0xff)
            }
            _ => anyhow::bail!("unsupported Mesen poll context selector"),
        };
        ensure!(
            self.frame == e.frame
                && self.tick == e.clock.tick
                && self.epoch == number(e, "epoch")?
                && self.ordinal == number(e, "ordinal")?
                && self.next_cpu == number(e, "next_cpu_ordinal")?,
            "Mesen poll context frame, tick, epoch, poll or CPU ordinal differs"
        );
        ensure!(
            self.native <= max
                && applied <= max
                && self.mask == mask
                && (self.native ^ applied) & !mask == 0
                && (replayed || self.native == applied),
            "Mesen native controller word, protected bits or replay mask differs"
        );
        Ok([self.native, self.mask])
    }
}

#[cfg(test)]
#[path = "mesen_poll_context_tests.rs"]
mod tests;
