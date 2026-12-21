use super::{DurationRange, IrqSamples, Row};
use anyhow::{ensure, Result};
use serde::Serialize;

const DMC: u8 = 4;

#[derive(Default, Serialize)]
pub(super) struct DmcObservations {
    dma_gets: u64,
    delivered_bytes: u64,
    discarded_bytes: u64,
    address_wraps: u64,
    loop_restarts: u64,
    terminal_irq_assertions: u64,
    high_control_clears: u64,
    high_enable_clears: u64,
    sole_dmc_irq_admissions: u64,
    terminal_to_sole_admission_cpu_ticks: Option<DurationRange>,
}

pub(super) struct Context {
    pub tick: u64,
    pub master: u64,
    pub sources: u8,
    pub mask: u8,
    pub previous: u8,
    pub remaining: u16,
    pub next_addr: u16,
    pub flags: u8,
}

#[derive(Default)]
pub(super) struct Source {
    samples: IrqSamples,
    visible: Option<u8>,
    high_since: Option<u64>,
    // A frame can begin between a get and delivery, or delivery and terminal action.
    device_seen: bool,
    fetch: Option<(Row, u64)>,
    terminal: Option<(Row, u64, u64, u8)>,
}

impl Source {
    pub fn observe(&mut self, r: Row, c: Context, out: &mut DmcObservations) -> Result<()> {
        let Context {
            tick,
            master,
            sources,
            mask,
            previous,
            remaining,
            next_addr,
            flags,
        } = c;
        let empty = remaining == 0 && next_addr == 0 && flags == 0;
        let effect = matches!(r.kind, 17..=19);
        let before = if effect { previous } else { sources };
        ensure!(
            r.kind < 22
                && r.latches < 64
                && r.ps & 0x30 == 0
                && (effect || previous == 0)
                && self.visible.is_none_or(|v| v == before & DMC),
            "NES DMC source level or phase differs"
        );
        self.visible = Some(sources & DMC);
        if let Some((_, _, _, mode)) = self.terminal {
            let required = if mode & 2 != 0 { 21 } else { 17 };
            ensure!(r.kind == required, "NES DMC terminal action missing");
        }
        if r.kind < 15 {
            ensure!(empty, "NES CPU row contains DMC device state");
            if let Some((sample_tick, active)) = self.samples.observe(r, tick, sources, mask)? {
                if active == DMC {
                    out.sole_dmc_irq_admissions += 1;
                    if let Some(start) = self.high_since.filter(|x| *x <= sample_tick) {
                        DurationRange::record(
                            &mut out.terminal_to_sole_admission_cpu_ticks,
                            tick - start,
                        );
                    }
                }
            }
            return Ok(());
        }
        if self.fetch.is_some() {
            ensure!(
                matches!(r.kind, 16 | 20),
                "NES DMC get missing matching handoff"
            );
        }
        let same = |p: Row, t: u64| {
            p.addr == r.addr
                && p.val == r.val
                && p.pc == r.pc
                && p.opcode_pc == r.opcode_pc
                && p.fetch == r.fetch
                && t == tick
        };
        let next = if r.addr == 0xffff {
            0x8000
        } else {
            r.addr.wrapping_add(1)
        };
        match r.kind {
            15 => {
                ensure!(empty && r.addr >= 0x8000, "invalid NES DMC bus get");
                self.fetch = Some((r, tick));
                out.dma_gets += 1;
            }
            16 | 20 => {
                ensure!(
                    r.addr >= 0x8000
                        && self
                            .fetch
                            .take()
                            .map_or(!self.device_seen, |(p, t)| same(p, t)),
                    "NES DMC delivered byte differs from actual get"
                );
                if r.kind == 20 {
                    ensure!(empty, "invalid NES DMC discarded return");
                    out.discarded_bytes += 1;
                } else {
                    ensure!(
                        remaining <= 4080 && next_addr == next && flags <= 3,
                        "invalid NES DMC post-consume counter or address"
                    );
                    out.delivered_bytes += 1;
                    out.address_wraps += u64::from(r.addr == 0xffff);
                    if remaining == 0 && flags != 0 {
                        self.terminal = Some((r, tick, master, flags));
                    }
                }
            }
            17 | 21 => {
                let t = self.terminal.take();
                ensure!(
                    r.addr >= 0x8000
                        && t.map_or(!self.device_seen, |(p, t, m, _)| same(p, t) && m == master),
                    "unpaired NES DMC terminal transition"
                );
                if r.kind == 17 {
                    ensure!(
                        remaining == 0
                            && next_addr == next
                            && flags == 1
                            && sources == previous | DMC,
                        "invalid NES DMC terminal IRQ assertion"
                    );
                    out.terminal_irq_assertions += 1;
                    if previous & DMC == 0 {
                        self.high_since = Some(tick);
                    }
                } else {
                    ensure!(
                        flags & 2 != 0
                            && flags <= 3
                            && t.is_none_or(|(_, _, _, f)| f == flags)
                            && (1..=4081).contains(&remaining)
                            && remaining % 16 == 1
                            && next_addr >= 0xc000
                            && next_addr.is_multiple_of(64),
                        "invalid NES DMC loop reload"
                    );
                    out.loop_restarts += 1;
                }
            }
            18 | 19 => {
                ensure!(
                    empty && sources == previous & !DMC,
                    "invalid NES DMC IRQ clear"
                );
                if r.kind == 18 {
                    ensure!(
                        r.addr == 0x4010 && r.val & 0x80 == 0,
                        "invalid NES DMC control clear"
                    );
                    out.high_control_clears += u64::from(previous & DMC != 0);
                } else {
                    ensure!(r.addr == 0x4015, "invalid NES DMC enable clear");
                    out.high_enable_clears += u64::from(previous & DMC != 0);
                }
                self.high_since = None;
            }
            _ => unreachable!(),
        }
        self.device_seen = true;
        Ok(())
    }
}
