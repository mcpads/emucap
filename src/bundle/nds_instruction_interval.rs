//! Cross-check the DS scheduler invocation order with each CPU's dispatch counter and clock.
use super::instruction_trace::{number, DispatchPosition, InstructionProfile};
use super::recording_manifest::{RecordingManifest, RecordingOrigin};
use crate::bundle::event::EventEnvelope;
use anyhow::{ensure, Context, Result};
use serde::Serialize;

const LAUNCH: &str = "nds_scheduler_launch_fence";
const JOINT: &str = "nds_scheduler_instruction";

pub(super) fn profile(
    manifest: &RecordingManifest,
    selected: impl Fn(&str) -> bool,
) -> Result<InstructionProfile> {
    if manifest.scope.origin == RecordingOrigin::LaunchFirstInstruction || selected(LAUNCH) {
        let classes = ["frame_boundary", JOINT, LAUNCH, "frame_completed"];
        ensure!(
            manifest.scope.origin == RecordingOrigin::LaunchFirstInstruction
                && manifest.scope.f_start == 0
                && manifest.scope.f_end > 0
                && manifest.scope.f_origin.unwrap_or(0) == 0
                && manifest.runtime.adapter_id == "desmume-nds-rust-gdb"
                && manifest.request.event_classes.len() == classes.len()
                && classes.iter().all(|c| selected(c))
                && manifest.request.event_filters.is_empty(),
            "DS direct entry requires both CPUs, its launch fence and complete frames from zero"
        );
        return Ok(InstructionProfile {
            cpu: "arm9+arm7",
            class: JOINT,
            fence: Some(LAUNCH),
        });
    }
    ensure!(
        manifest.scope.origin == RecordingOrigin::NextFrameBoundary
            || (manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                && manifest
                    .request
                    .save_start
                    .as_ref()
                    .is_some_and(|s| matches!(
                        s.alignment,
                        super::save_start::InstructionBoundary::Nds(_)
                    ))
                && super::nds_save_boundary::profile(&manifest.request.event_classes)),
        "DS instruction recording requires a native VBlank boundary"
    );
    let profiles = [
        ("arm9", "nds_arm9_instruction", "nds_arm9_instruction_fence"),
        ("arm7", "nds_arm7_instruction", "nds_arm7_instruction_fence"),
        (
            "arm9+arm7",
            "nds_scheduler_instruction",
            "nds_scheduler_instruction_fence",
        ),
    ];
    let mut active = profiles
        .into_iter()
        .filter(|(_, class, fence)| selected(class) || selected(fence));
    let (cpu, class, fence) = active
        .next()
        .context("DS recording has no instruction view")?;
    ensure!(
        active.next().is_none() && selected(class) && selected(fence),
        "DS recording must select one complete instruction view"
    );
    Ok(InstructionProfile {
        cpu,
        class,
        fence: Some(fence),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct EntryOpcode {
    pub pc: u32,
    pub opcode: u32,
    pub width: u8,
}

impl EntryOpcode {
    fn read(pc: u64, opcode: u64, width: u64) -> Result<Self> {
        ensure!(
            matches!(width, 2 | 4)
                && pc.is_multiple_of(width)
                && (width == 4 || opcode <= u16::MAX.into()),
            "invalid DS direct-entry opcode or width"
        );
        Ok(Self {
            pc: u32::try_from(pc)?,
            opcode: u32::try_from(opcode)?,
            width: u8::try_from(width)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DirectEntry {
    pub arm9: EntryOpcode,
    pub arm7: EntryOpcode,
}
impl DirectEntry {
    fn from_fence(e: &EventEnvelope) -> Result<Self> {
        let cpu = |pc, opcode, width| {
            EntryOpcode::read(number(e, pc)?, number(e, opcode)?, number(e, width)?)
        };
        Ok(Self {
            arm9: cpu("arm9_entry_pc", "arm9_entry_opcode", "arm9_entry_width")?,
            arm7: cpu("arm7_entry_pc", "arm7_entry_opcode", "arm7_entry_width")?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SchedulerPosition {
    pub global_ordinal: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arm9: Option<DispatchPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arm7: Option<DispatchPosition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SchedulerInterval {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_entry: Option<DirectEntry>,
    pub start: SchedulerPosition,
    pub end: SchedulerPosition,
}

#[derive(Default)]
pub(super) struct ObservedScheduler {
    entry: Option<DirectEntry>,
    start: Option<SchedulerPosition>,
    cursor: Option<SchedulerPosition>,
    end: Option<SchedulerPosition>,
}

impl ObservedScheduler {
    pub(super) fn interval(&self) -> Option<SchedulerInterval> {
        self.start
            .zip(self.end)
            .map(|(start, end)| SchedulerInterval {
                start,
                end,
                direct_entry: self.entry,
            })
    }

    pub(super) fn observe(&mut self, cpu: &str, event: &EventEnvelope, fence: bool) -> Result<()> {
        let joint = cpu == "arm9+arm7";
        let local = DispatchPosition {
            ordinal: number(event, "ordinal")?,
            tick: event.clock.tick,
        };
        if fence {
            let position = if joint {
                let arm9 = number(event, "arm9_ordinal")?;
                let arm7 = number(event, "arm7_ordinal")?;
                ensure!(
                    local.ordinal == local.tick && arm9.checked_add(arm7) == Some(local.ordinal),
                    "DS scheduler fence differs from the combined CPU dispatch counters"
                );
                SchedulerPosition {
                    global_ordinal: local.ordinal,
                    arm9: Some(DispatchPosition {
                        ordinal: arm9,
                        tick: number(event, "arm9_tick")?,
                    }),
                    arm7: Some(DispatchPosition {
                        ordinal: arm7,
                        tick: number(event, "arm7_tick")?,
                    }),
                }
            } else {
                let global_ordinal = number(event, "global_ordinal")?;
                ensure!(
                    local.ordinal <= global_ordinal,
                    "DS selected CPU exceeds scheduler counter"
                );
                SchedulerPosition {
                    global_ordinal,
                    arm9: (cpu == "arm9").then_some(local),
                    arm7: (cpu == "arm7").then_some(local),
                }
            };
            let closing = event.payload["closing"]
                .as_bool()
                .context("DS fence lacks closing flag")?;
            if event.class == LAUNCH {
                ensure!(joint, "DS direct entry requires a joint fence");
                let claimed = DirectEntry::from_fence(event)?;
                if closing {
                    ensure!(
                        self.entry == Some(claimed)
                            && position.arm9.is_some_and(|p| p.ordinal > 0)
                            && position.arm7.is_some_and(|p| p.ordinal > 0),
                        "DS launch fence changed or missing a CPU's first dispatch"
                    );
                } else {
                    ensure!(
                        event.frame == 0
                            && local.ordinal == 0
                            && number(event, "epoch")? != 0
                            && self.start.is_none(),
                        "DS direct entry requires first frame and absolute zero counters"
                    );
                    self.entry = Some(claimed);
                }
            } else {
                ensure!(
                    self.entry.is_none(),
                    "DS direct-entry interval must close with its launch fence"
                );
            }
            if closing {
                let cursor = self.cursor.context("DS closing fence has no opening")?;
                ensure!(
                    cursor.global_ordinal <= position.global_ordinal
                        && (!joint || cursor.global_ordinal == position.global_ordinal),
                    "DS global counter differs at the closing fence"
                );
                for (observed, endpoint) in
                    [(cursor.arm9, position.arm9), (cursor.arm7, position.arm7)]
                {
                    if let (Some(row), Some(end)) = (observed, endpoint) {
                        ensure!(
                            row.ordinal == end.ordinal && row.tick <= end.tick,
                            "DS per-CPU row count or final tick differs from native fence"
                        );
                    }
                }
                self.end = Some(position);
            } else {
                self.start = Some(position);
                self.cursor = Some(position);
            }
            return Ok(());
        }

        let cursor = self
            .cursor
            .as_mut()
            .context("DS instruction has no opening fence")?;
        let (arm9, global_ordinal, cpu_ordinal, cpu_tick) = if joint {
            let id = number(event, "cpu_id")?;
            ensure!(
                id <= 1 && local.ordinal == local.tick && cursor.global_ordinal == local.ordinal,
                "DS guest dispatch order or CPU ID differs"
            );
            (
                id == 0,
                local.ordinal,
                number(event, "local_ordinal")?,
                number(event, "cpu_tick")?,
            )
        } else {
            (
                cpu == "arm9",
                number(event, "global_ordinal")?,
                local.ordinal,
                local.tick,
            )
        };
        ensure!(
            global_ordinal >= cursor.global_ordinal,
            "DS global ordinal repeats or moves backwards"
        );
        if let Some(entry) = self.entry.filter(|_| cpu_ordinal == 0) {
            let actual = EntryOpcode::read(
                number(event, "pc")?,
                number(event, "opcode")?,
                number(event, "width")?,
            )?;
            ensure!(
                actual == if arm9 { entry.arm9 } else { entry.arm7 },
                "first DS dispatch differs from that CPU's launch opcode"
            );
        }
        let lane = if arm9 {
            &mut cursor.arm9
        } else {
            &mut cursor.arm7
        };
        let lane = lane
            .as_mut()
            .context("DS instruction belongs to an unselected CPU")?;
        ensure!(
            lane.ordinal == cpu_ordinal && lane.tick <= cpu_tick,
            "DS per-CPU dispatch order or clock differs"
        );
        lane.ordinal = cpu_ordinal
            .checked_add(1)
            .context("DS CPU counter overflow")?;
        lane.tick = cpu_tick;
        cursor.global_ordinal = global_ordinal
            .checked_add(1)
            .context("DS global counter overflow")?;
        let cpsr = number(event, "cpsr")?;
        let thumb = cpsr & 0x20 != 0;
        ensure!(
            number(event, "width")? == if thumb { 2 } else { 4 }
                && (!thumb || number(event, "opcode")? <= u16::MAX.into()),
            "DS decoder mode and opcode width disagree"
        );
        let spsr_valid = event.payload["spsr_valid"]
            .as_bool()
            .context("DS instruction lacks SPSR validity")?;
        ensure!(
            spsr_valid == matches!(cpsr & 31, 0x11 | 0x12 | 0x13 | 0x17 | 0x1b)
                && (spsr_valid || number(event, "spsr")? == 0),
            "DS SPSR validity disagrees with CPU mode"
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "nds_instruction_interval_tests.rs"]
mod tests;
