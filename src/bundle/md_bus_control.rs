//! Actual 68000 data callbacks at the native Z80 bus-control device.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

pub(super) const EVENT: &str = "md_z80_bus_control";
pub(super) const FENCE: &str = "md_z80_bus_control_fence";

#[derive(Default)]
pub(super) struct Bus {
    pub cursor: Option<(u64, u8)>,
    pub close: Option<(u64, u64)>,
    pub owner: Option<(u64, u64, u64)>,
    hash: Sha256,
}

fn state(bits: u64) -> Result<u8> {
    ensure!(
        bits < 8 && bits >> 2 == (1 ^ ((bits & 1) & ((bits >> 1) & 1))),
        "invalid MD BUSACK state"
    );
    Ok(bits as u8)
}

impl Bus {
    pub fn fence(&mut self, e: &EventEnvelope, next: u64, closing: bool) -> Result<(u64, u8)> {
        let ordinal = number(e, "ordinal")?;
        let state = state(number(e, "state")?)?;
        ensure!(
            number(e, "next_scheduler_ordinal")? == next && self.close.is_none(),
            "MD bus fence scheduler ordinal mismatch"
        );
        ensure!(
            e.payload["native_sha256"].as_str() == Some(&hex::encode(self.hash.clone().finalize())),
            "MD native bus callback digest mismatch"
        );
        if closing {
            ensure!(
                self.cursor == Some((ordinal, state)),
                "MD closing bus count/state mismatch"
            );
            self.close = Some((e.sequence, e.clock.tick));
        } else {
            ensure!(self.cursor.is_none(), "duplicate MD opening bus fence");
            self.cursor = Some((ordinal, state));
        }
        Ok((ordinal, state))
    }

    pub fn access(
        &mut self,
        e: &EventEnvelope,
        next: u64,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        let n = |k| number(e, k);
        let ordinal = n("ordinal")?;
        let owner = n("owner_ordinal")?;
        let cpu_tick = n("m68k_tick")?;
        let pc = u32::try_from(n("pc")?)?;
        let address = u32::try_from(n("address")?)?;
        let opcode = u16::try_from(n("opcode")?)?;
        let data = u16::try_from(n("data")?)?;
        let kind = u8::try_from(n("kind")?)?;
        let width = u8::try_from(n("width")?)?;
        let before = state(n("before")?)?;
        let after = state(n("after")?)?;
        ensure!(
            self.close.is_none() && self.cursor == Some((ordinal, before)),
            "MD bus callback missing or misplaced"
        );
        ensure!(
            self.owner == Some((owner, pc.into(), opcode.into()))
                && n("next_scheduler_ordinal")? == next,
            "MD bus callback differs from active 68000 instruction"
        );
        ensure!(
            cpu_tick.checked_mul(7) == Some(e.clock.tick),
            "MD bus callback clock mismatch"
        );
        let page = (address >> 8) & 255;
        ensure!(
            (0xa10000..0xc00000).contains(&address)
                && (matches!(kind, 0 | 1) && page == 0x11 || kind == 2 && page == 0x12)
                && (width == 1 && data <= 255 && (kind == 2 || address & 1 == 0)
                    || width == 2 && address & 1 == 0),
            "invalid MD bus callback decoder or transfer"
        );
        let bit = ((data >> (8 * (width - 1))) & 1) as u8;
        let changed = match kind {
            0 => {
                ensure!(
                    bit == before >> 2,
                    "MD BUSACK readback disagrees with native wire"
                );
                before & 3
            }
            1 => before & 2 | bit,
            _ => before & 1 | bit << 1,
        };
        ensure!(
            after & 3 == changed,
            "invalid MD bus request/reset transition"
        );
        let mut raw = Vec::with_capacity(48);
        for v in [ordinal, next, owner, cpu_tick] {
            raw.extend(v.to_le_bytes());
        }
        for v in [pc, address] {
            raw.extend(v.to_le_bytes());
        }
        for v in [opcode, data] {
            raw.extend(v.to_le_bytes());
        }
        raw.extend([kind, width, before, after]);
        self.hash.update(&raw);
        if let Some(g) = guest {
            g.update(b"md_z80_bus_control\0");
            g.update(e.frame.to_le_bytes());
            g.update(raw);
        }
        self.cursor = Some((
            ordinal
                .checked_add(1)
                .context("MD callback count overflow")?,
            after,
        ));
        Ok(())
    }
}
