//! Relate MD callback order to each native dispatch stream and the 68K scheduler frontier.
use super::event::EventEnvelope;
use super::instruction_trace::{number, DispatchPosition};
use super::md_bus_control::{Bus, EVENT, FENCE};
use super::md_fm;
use super::recording_manifest::{RecordingManifest, RecordingOrigin};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::Sha256;

pub(super) fn validate_scope(manifest: &RecordingManifest) -> Result<()> {
    let selected = |id: &str| manifest.request.event_classes.iter().any(|c| c.id == id);
    ensure!(
        manifest.runtime.adapter_id == "mednafen"
            && manifest.scope.origin == RecordingOrigin::NextFrameBoundary
            && selected("md_scheduler_instruction")
            && selected("md_scheduler_instruction_fence")
            && selected(EVENT) == selected(FENCE)
            && selected(md_fm::EVENT) == selected(md_fm::FENCE)
            && !(selected(EVENT) && selected(md_fm::EVENT))
            && (!(selected(EVENT) || selected(md_fm::EVENT))
                || (selected("frame_completed")
                    && manifest.request.event_filters.is_empty()
                    && manifest.request.event_classes.len() == 6))
            && manifest.request.event_classes.iter().all(|c| [
                "frame_boundary",
                "frame_completed",
                "md_scheduler_instruction",
                "md_scheduler_instruction_fence",
                EVENT,
                FENCE,
                md_fm::EVENT,
                md_fm::FENCE
            ]
            .contains(&c.id.as_str())),
        "MD joint recording requires a frame park and its paired scheduler events"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MdSchedulerPosition {
    pub m68k: DispatchPosition,
    pub z80: DispatchPosition,
    pub halt_refreshes: u64,
    pub irq_entries: u64,
    pub reset_asserted: bool,
    pub bus_requested: bool,
    pub halted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus_callbacks: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fm_writes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MdSchedulerInterval {
    pub start: MdSchedulerPosition,
    pub end: MdSchedulerPosition,
}

#[derive(Default)]
pub(super) struct ObservedMdScheduler {
    start: Option<MdSchedulerPosition>,
    end: Option<MdSchedulerPosition>,
    cursor: Option<[DispatchPosition; 2]>,
    frontier: u64,
    bus: Bus,
    fm: md_fm::Fm,
}

impl ObservedMdScheduler {
    pub(super) fn interval(&self) -> Option<MdSchedulerInterval> {
        Some(MdSchedulerInterval {
            start: self.start?,
            end: self.end?,
        })
    }

    pub(super) fn observe_bus(
        &mut self,
        e: &EventEnvelope,
        epoch: Option<u64>,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        if e.class == "md_scheduler_instruction_fence" && e.payload["closing"] == true {
            let (seq, tick) = self.bus.close.context("missing closing MD bus fence")?;
            let (count, bits) = self.bus.cursor.context("missing native MD bus counter")?;
            let end = self
                .end
                .as_mut()
                .context("missing MD closing scheduler fence")?;
            ensure!(
                seq.checked_add(1) == Some(e.sequence)
                    && tick == e.clock.tick
                    && end.bus_requested == (bits & 1 != 0)
                    && end.reset_asserted == (bits & 2 == 0),
                "MD bus and scheduler closing fences disagree"
            );
            end.bus_callbacks = Some(count);
            return Ok(());
        }
        if e.class != EVENT && e.class != FENCE {
            return Ok(());
        }
        let lanes = self
            .cursor
            .context("missing scheduler counters for MD bus observation")?;
        let next = lanes[0]
            .ordinal
            .checked_add(lanes[1].ordinal)
            .context("scheduler counter overflow")?;
        ensure!(
            epoch == Some(number(e, "epoch")?) && e.clock.tick >= self.frontier,
            "MD callback epoch or native tick regression"
        );
        self.frontier = e.clock.tick;
        if e.class == EVENT {
            return self.bus.access(e, next, guest);
        }
        let closing = e.payload["closing"]
            .as_bool()
            .context("missing MD bus fence phase")?;
        let (count, bits) = self.bus.fence(e, next, closing)?;
        if !closing {
            let start = self
                .start
                .as_mut()
                .context("missing MD opening scheduler fence")?;
            ensure!(
                e.sequence == 2
                    && start.m68k.tick.checked_mul(7) == Some(e.clock.tick)
                    && start.bus_requested == (bits & 1 != 0)
                    && start.reset_asserted == (bits & 2 == 0),
                "MD opening bus and scheduler fences disagree"
            );
            start.bus_callbacks = Some(count);
        }
        Ok(())
    }

    pub(super) fn observe_fm(
        &mut self,
        e: &EventEnvelope,
        epoch: Option<u64>,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        if e.class == "md_scheduler_instruction_fence" && e.payload["closing"] == true {
            let (seq, tick) = self.fm.close.context("missing closing YM2612 fence")?;
            ensure!(
                seq.checked_add(1) == Some(e.sequence) && tick == e.clock.tick,
                "YM2612 scheduler closing fence differs"
            );
            self.end
                .as_mut()
                .context("missing closing scheduler fence")?
                .fm_writes = self.fm.cursor;
            return Ok(());
        }
        if e.class != md_fm::EVENT && e.class != md_fm::FENCE {
            return Ok(());
        }
        let [main, z80] = self
            .cursor
            .context("missing scheduler counters for YM2612 write")?;
        let next = main
            .ordinal
            .checked_add(z80.ordinal)
            .context("scheduler count overflow")?;
        ensure!(
            epoch == Some(number(e, "epoch")?) && e.clock.tick >= self.frontier,
            "YM2612 epoch or scheduler time differs"
        );
        self.frontier = e.clock.tick;
        if e.class == md_fm::EVENT {
            return self.fm.access(e, next, guest);
        }
        let closing = e.payload["closing"]
            .as_bool()
            .context("missing YM2612 fence phase")?;
        let count = self.fm.fence(e, next, closing)?;
        if !closing {
            let start = self
                .start
                .as_mut()
                .context("missing opening scheduler fence")?;
            ensure!(
                e.sequence == 2 && start.m68k.tick.checked_mul(7) == Some(e.clock.tick),
                "YM2612 opening scheduler fence differs"
            );
            start.fm_writes = Some(count);
        }
        Ok(())
    }
    pub(super) fn observe(&mut self, event: &EventEnvelope, fence: bool) -> Result<()> {
        let tick = event.clock.tick;
        ensure!(
            tick >= self.frontier && tick.is_multiple_of(7),
            "invalid MD scheduler frontier"
        );
        self.frontier = tick;
        if fence {
            let flag = |name: &str| {
                event.payload[name]
                    .as_bool()
                    .context("missing MD fence flag")
            };
            let position = MdSchedulerPosition {
                m68k: DispatchPosition {
                    ordinal: number(event, "m68k_ordinal")?,
                    tick: number(event, "m68k_tick")?,
                },
                z80: DispatchPosition {
                    ordinal: number(event, "z80_ordinal")?,
                    tick: number(event, "z80_tick")?,
                },
                halt_refreshes: number(event, "halt_refreshes")?,
                irq_entries: number(event, "irq_entries")?,
                reset_asserted: flag("reset_asserted")?,
                bus_requested: flag("bus_requested")?,
                halted: flag("halted")?,
                bus_callbacks: None,
                fm_writes: None,
            };
            ensure!(
                position.m68k.ordinal.checked_add(position.z80.ordinal)
                    == Some(number(event, "ordinal")?)
                    && position.m68k.tick.checked_mul(7) == Some(tick),
                "MD fence clocks or counts disagree"
            );
            if flag("closing")? {
                let cursor = self.cursor.context("missing MD opening fence")?;
                let start = self.start.context("missing MD opening state")?;
                ensure!(
                    cursor[0].ordinal == position.m68k.ordinal
                        && cursor[1].ordinal == position.z80.ordinal
                        && cursor[0].tick <= position.m68k.tick
                        && cursor[1].tick <= position.z80.tick
                        && start.halt_refreshes <= position.halt_refreshes
                        && start.irq_entries <= position.irq_entries,
                    "MD scheduler closing fence differs from CPU streams"
                );
                self.end = Some(position);
            } else {
                self.start = Some(position);
                self.cursor = Some([position.m68k, position.z80]);
            }
            return Ok(());
        }
        let cpu = usize::try_from(number(event, "cpu_id")?)?;
        let lanes = self.cursor.as_mut().context("missing MD dispatch fences")?;
        let local = lanes.get_mut(cpu).context("unknown MD CPU")?;
        let cpu_tick = number(event, "cpu_tick")?;
        ensure!(
            local.ordinal == number(event, "local_ordinal")? && local.tick <= cpu_tick,
            "MD local dispatch gap or clock regression"
        );
        local.ordinal = local
            .ordinal
            .checked_add(1)
            .context("MD local ordinal overflow")?;
        local.tick = cpu_tick;
        let state = event.payload["state_le"]
            .as_str()
            .context("missing MD register state")?;
        self.fm.owner = if cpu == 1 {
            Some([
                number(event, "ordinal")?,
                number(event, "local_ordinal")?,
                cpu_tick,
                number(event, "pc")?,
                number(event, "opcode")?,
            ])
        } else {
            None
        };
        if cpu == 0 {
            self.bus.owner = Some((
                number(event, "local_ordinal")?,
                number(event, "pc")?,
                number(event, "opcode")?,
            ));
            ensure!(
                state.len() == 148 && cpu_tick <= tick / 7,
                "invalid MD 68K state or scheduler target"
            );
        } else {
            let raw = hex::decode(state)?;
            ensure!(
                raw.len() == 31
                    && raw[24] <= 2
                    && raw[25] <= 1
                    && raw[26] <= 1
                    && raw[27] == 0
                    && raw[28] & 0x7f == 0
                    && raw[30] == 0
                    && number(event, "opcode")? <= 255
                    && number(event, "pc")? <= 65535,
                "invalid MD Z80 M1 or bank/register state"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "md_scheduler_interval_tests.rs"]
mod tests;
