//! Couple the two native SH-2 dispatch counters to serviced work-RAM operands.
use super::instruction_trace::number;
use super::{event::EventEnvelope, saturn_scu_words as scu};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(super) const OP: &str = "saturn_scheduler_instruction";
pub(super) const FENCE: &str = "saturn_scheduler_instruction_fence";
pub(super) const BUS: &str = "saturn_shared_ram_access";
pub(super) const BUS_FENCE: &str = "saturn_shared_ram_fence";

pub(crate) fn validate_request(
    runtime: &super::recording_manifest::RuntimeIdentity,
    request: &super::recording_manifest::RecordingRequest,
    origin: super::recording_manifest::RecordingOrigin,
) -> Result<()> {
    let has = |id: &str| request.event_classes.iter().any(|c| c.id == id);
    let selected_scu = has(scu::SERVICE) || has(scu::FENCE);
    if !selected_scu && ![OP, FENCE, BUS, BUS_FENCE].iter().any(|id| has(id)) {
        return Ok(());
    }
    ensure!(
        runtime.system == "saturn"
            && runtime.adapter_id == "mednafen"
            && origin == super::recording_manifest::RecordingOrigin::NextFrameBoundary,
        "Saturn joint recording requires a native field park"
    );
    ensure!(
        has(scu::SERVICE) == has(scu::FENCE)
            && request.event_classes.len() == if selected_scu { 8 } else { 6 }
            && [
                "frame_boundary",
                OP,
                FENCE,
                BUS,
                BUS_FENCE,
                "frame_completed"
            ]
            .into_iter()
            .all(has),
        "Saturn joint recording requires both CPU lanes and all device fences"
    );
    ensure!(
        request.event_filters.is_empty()
            && request.input_movie.is_none()
            && request.poll_replay.is_none()
            && request.save_start.is_none()
            && request.initial_state.is_none()
            && request.stop_on.is_none()
            && request.start_on.is_none(),
        "Saturn joint recording requires a complete neutral-input field interval"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Position {
    pub master_ordinal: u64,
    pub master_tick: u64,
    pub slave_ordinal: u64,
    pub slave_tick: u64,
    pub accesses: [[u64; 2]; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scu_words: Option<scu::Counters>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Copy)]
struct Owner {
    ordinal: u64,
    tick: u64,
    pc: u64,
    opcode: u64,
    address: u64,
    value: u64,
}

#[derive(Default)]
pub(super) struct Observed {
    cursor: Position,
    start: Option<Position>,
    end: Option<Position>,
    epoch: Option<u64>,
    opened_bus: bool,
    closed_bus: bool,
    owners: [Option<Owner>; 2],
    native_hash: Sha256,
    scu: scu::Observed,
}

fn sum(values: impl IntoIterator<Item = u64>) -> Result<u64> {
    values
        .into_iter()
        .try_fold(0_u64, u64::checked_add)
        .context("Saturn counter overflow")
}

impl Observed {
    pub(super) fn interval(&self) -> Option<Interval> {
        Some(Interval {
            start: self.start?,
            end: self.end?,
        })
    }
    fn frontier(&self) -> Result<u64> {
        sum([self.cursor.master_ordinal, self.cursor.slave_ordinal])
    }
    fn cpu_fence(&mut self, e: &EventEnvelope, ord: u64, epoch: u64) -> Result<()> {
        let m = number(e, "master_ordinal")?;
        let s = number(e, "slave_ordinal")?;
        let mt = number(e, "master_tick")?;
        let st = number(e, "slave_tick")?;
        ensure!(
            ord == sum([m, s])? && e.clock.tick == ord,
            "Saturn joint fence differs from CPU counters"
        );
        if e.payload["closing"] == true {
            ensure!(
                self.closed_bus
                    && self.end.is_none()
                    && self.frontier()? == ord
                    && m == self.cursor.master_ordinal
                    && s == self.cursor.slave_ordinal
                    && mt >= self.cursor.master_tick
                    && st >= self.cursor.slave_tick,
                "Saturn CPU counters disagree at close"
            );
            self.cursor.master_tick = mt;
            self.cursor.slave_tick = st;
            self.end = Some(self.cursor);
        } else {
            ensure!(self.epoch.is_none(), "duplicate Saturn opening");
            self.epoch = Some(epoch);
            self.cursor = Position {
                master_ordinal: m,
                master_tick: mt,
                slave_ordinal: s,
                slave_tick: st,
                ..Default::default()
            };
        }
        Ok(())
    }
    fn bus_fence(&mut self, e: &EventEnvelope, ord: u64) -> Result<()> {
        let counts = [
            [number(e, "master_reads")?, number(e, "master_writes")?],
            [number(e, "slave_reads")?, number(e, "slave_writes")?],
        ];
        ensure!(
            self.epoch.is_some()
                && number(e, "next_dispatch")? == self.frontier()?
                && ord == sum(counts.into_iter().flatten())?
                && e.clock.tick == ord,
            "Saturn bus/CPU frontier mismatch"
        );
        ensure!(
            e.payload["native_sha256"].as_str()
                == Some(&hex::encode(self.native_hash.clone().finalize())),
            "Saturn bus bytes differ from native transfer hash"
        );
        if e.payload["closing"] == true {
            ensure!(
                self.opened_bus && !self.closed_bus && self.cursor.accesses == counts,
                "Saturn bus totals differ at close"
            );
            self.closed_bus = true;
        } else {
            ensure!(!self.opened_bus, "duplicate Saturn bus opening");
            self.opened_bus = true;
            self.cursor.accesses = counts;
            self.start = Some(self.cursor);
        }
        Ok(())
    }
    fn dispatch(&mut self, e: &EventEnvelope, ord: u64, lane: usize) -> Result<()> {
        let tick = number(e, "cpu_tick")?;
        let local = number(e, "local_ordinal")?;
        ensure!(
            self.frontier()? == ord && ord == e.clock.tick,
            "Saturn joint dispatch ordinal differs"
        );
        let (next, clock) = if lane == 0 {
            (
                &mut self.cursor.master_ordinal,
                &mut self.cursor.master_tick,
            )
        } else {
            (&mut self.cursor.slave_ordinal, &mut self.cursor.slave_tick)
        };
        ensure!(
            local == *next && tick >= *clock,
            "Saturn local dispatch ordinal or clock differs"
        );
        *next = sum([*next, 1])?;
        *clock = tick;
        let op = number(e, "opcode")?;
        let write = op & 0xf00f == 0x2002;
        self.owners[lane] = if write || op & 0xf00f == 0x6002 {
            let n = (op >> 8) & 15;
            let m = (op >> 4) & 15;
            Some(Owner {
                ordinal: local,
                tick,
                pc: number(e, "pc")?,
                opcode: op,
                address: number(e, &format!("r{}", if write { n } else { m }))?,
                value: number(e, &format!("r{m}"))?,
            })
        } else {
            None
        };
        Ok(())
    }
    fn access(
        &mut self,
        e: &EventEnvelope,
        ord: u64,
        lane: usize,
        hash: Option<&mut Sha256>,
    ) -> Result<()> {
        let o = self.owners[lane]
            .take()
            .context("Saturn transfer has no matching in-window MOV.L owner")?;
        let write = e.payload["write"]
            .as_bool()
            .context("missing transfer direction")?;
        let value = number(e, "value")?;
        ensure!(
            ord == sum(self.cursor.accesses.into_iter().flatten())?
                && e.clock.tick == ord
                && number(e, "next_dispatch")? == self.frontier()?,
            "Saturn shared service order differs"
        );
        ensure!(
            o.ordinal == number(e, "owner_ordinal")?
                && o.tick == number(e, "owner_tick")?
                && o.pc == number(e, "pc")?
                && o.opcode == number(e, "opcode")?
                && o.address == number(e, "address")?
                && o.address & 0xfe000003 == 0x26000000
                && o.opcode & 0xf00f == if write { 0x2002 } else { 0x6002 }
                && (!write || value == o.value),
            "Saturn serviced word differs from its decoded owner"
        );
        let count = &mut self.cursor.accesses[lane][usize::from(write)];
        *count = sum([*count, 1])?;
        for v in [
            ord,
            lane as u64,
            o.ordinal,
            o.tick,
            o.pc,
            o.opcode,
            o.address,
            value,
            u64::from(write),
        ] {
            self.native_hash.update(v.to_le_bytes());
        }
        if let Some(h) = hash {
            h.update(b"saturn_shared_ram_access/v1\0");
            for v in [
                e.frame,
                ord,
                lane as u64,
                self.frontier()?,
                o.ordinal,
                o.tick,
                o.pc,
                o.opcode,
                o.address,
                value,
                u64::from(write),
            ] {
                h.update(v.to_le_bytes());
            }
        }
        Ok(())
    }
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        selected_scu: bool,
        hash: Option<&mut Sha256>,
    ) -> Result<()> {
        if matches!(e.class.as_str(), scu::FENCE | scu::SERVICE) {
            ensure!(
                selected_scu
                    && self.opened_bus
                    && !self.closed_bus
                    && self.epoch == Some(number(e, "epoch")?),
                "SCU word event outside shared RAM interval"
            );
            self.scu.observe(
                e,
                self.frontier()?,
                sum(self.cursor.accesses.into_iter().flatten())?,
                hash,
            )?;
            self.cursor.scu_words = self.scu.position();
            if e.class == scu::FENCE && e.payload["closing"] == false {
                self.start = Some(self.cursor);
            }
            return Ok(());
        }
        if selected_scu && matches!(e.class.as_str(), OP | BUS) {
            ensure!(
                self.scu.position().is_some() && !self.scu.closed(),
                "Saturn service outside SCU DMA fences"
            );
        }
        if selected_scu && e.class == BUS_FENCE && e.payload["closing"] == true {
            ensure!(self.scu.closed(), "SCU word closing fence missing");
        }
        if !matches!(e.class.as_str(), OP | FENCE | BUS | BUS_FENCE) {
            return Ok(());
        }
        let epoch = number(e, "epoch")?;
        ensure!(
            self.epoch.is_none_or(|v| v == epoch),
            "Saturn observation epoch changed"
        );
        let ord = number(e, "ordinal")?;
        match e.class.as_str() {
            FENCE => self.cpu_fence(e, ord, epoch),
            BUS_FENCE => self.bus_fence(e, ord),
            _ => {
                ensure!(
                    self.opened_bus && !self.closed_bus,
                    "Saturn row outside bus fences"
                );
                let cpu = number(e, "cpu")?;
                ensure!(cpu <= 1, "unknown Saturn CPU");
                if e.class == OP {
                    self.dispatch(e, ord, cpu as usize)
                } else {
                    self.access(e, ord, cpu as usize, hash)
                }
            }
        }
    }
}
