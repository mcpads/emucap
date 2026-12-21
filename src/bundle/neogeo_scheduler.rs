//! Verify the actual MAME callback sequence, local CPU counters, and both sound latch channels.
use super::event::EventEnvelope;
use super::instruction_trace::{number, DispatchPosition, InstructionProfile};
use super::recording_manifest::{RecordingManifest, RecordingOrigin};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(super) const CLASS: &str = "neogeo_scheduler_instruction";
const FENCE: &str = "neogeo_scheduler_instruction_fence";
pub(super) const LATCH: &str = "neogeo_sound_latch";
const LATCH_FENCE: &str = "neogeo_sound_latch_fence";
pub(super) fn profile(m: &RecordingManifest) -> Result<Option<InstructionProfile>> {
    let strong = m
        .request
        .event_classes
        .iter()
        .any(|c| c.id == super::neogeo_transfer::CLASS);
    let all = [
        "frame_boundary",
        "frame_completed",
        CLASS,
        FENCE,
        if strong {
            super::neogeo_transfer::CLASS
        } else {
            LATCH
        },
        LATCH_FENCE,
    ];
    let selected = |id: &str| m.request.event_classes.iter().any(|c| c.id == id);
    if !all[2..].iter().any(|id| selected(id)) {
        return Ok(None);
    }
    ensure!(
        (!strong
            || m.runtime.emulator_patchset_sha256 == super::neogeo_transfer::PATCH
                && m.runtime.firmware_manifest_sha256.is_some()
                && m.runtime.loaded_rom_regions_sha256.is_some()
                && matches!(
                    m.runtime.system.as_str(),
                    "neogeo_mvs" | "neogeo_aes" | "neogeo_cd"
                ))
            && m.runtime.adapter_id == "mame-neogeo-rust-gdb"
            && m.scope.origin == RecordingOrigin::NextFrameBoundary
            && all[2..].iter().all(|id| selected(id))
            && m.request
                .event_classes
                .iter()
                .all(|c| all.contains(&c.id.as_str())),
        "incomplete Neo Geo joint scheduler/latch profile"
    );
    Ok(Some(InstructionProfile {
        cpu: "scheduler",
        class: CLASS,
        fence: Some(FENCE),
    }))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Position {
    pub m68k: DispatchPosition,
    pub z80: DispatchPosition,
    pub m68k_epoch: u64,
    pub z80_epoch: u64,
    pub latch_count: u64,
    pub halt_refreshes: u64,
    pub irq_entries: u64,
    pub nmi_entries: u64,
    pub resets: u64,
    pub external_halt: bool,
    pub external_reset: bool,
    pub instruction_halt: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub start: Position,
    pub end: Position,
}
impl Position {
    fn read(e: &EventEnvelope) -> Result<Self> {
        let d = |ord, tick| -> Result<_> {
            Ok(DispatchPosition {
                ordinal: number(e, ord)?,
                tick: number(e, tick)?,
            })
        };
        let flag = |k: &str| {
            e.payload[k]
                .as_bool()
                .context("missing Neo Geo halt/reset flag")
        };
        Ok(Self {
            m68k: d("m68k_ordinal", "m68k_tick")?,
            z80: d("z80_ordinal", "z80_tick")?,
            m68k_epoch: number(e, "m68k_epoch")?,
            z80_epoch: number(e, "z80_epoch")?,
            latch_count: number(e, "latch_count")?,
            halt_refreshes: number(e, "halt_refreshes")?,
            irq_entries: number(e, "irq_entries")?,
            nmi_entries: number(e, "nmi_entries")?,
            resets: number(e, "resets")?,
            external_halt: flag("external_halt")?,
            external_reset: flag("external_reset")?,
            instruction_halt: flag("instruction_halt")?,
        })
    }
}
#[derive(Default)]
pub(super) struct Observed {
    start: Option<Position>,
    end: Option<Position>,
    cpus: Option<[DispatchPosition; 2]>,
    next: u64,
    epoch: u64,
    count: u64,
    latch_frame: Option<u64>,
    latch_values: [Option<u8>; 2],
    closed_frame: Option<u64>,
}
impl Observed {
    pub(super) fn interval(&self) -> Option<Interval> {
        Some(Interval {
            start: self.start?,
            end: self.end?,
        })
    }
    pub(super) fn observe_hashed(
        &mut self,
        event: &EventEnvelope,
        cd: bool,
        hasher: Option<&mut Sha256>,
    ) -> Result<()> {
        self.observe(event, cd)?;
        if event.class == super::neogeo_transfer::CLASS {
            if let Some(hash) = hasher {
                hash.update(serde_json::to_vec(&(
                    "native-sound-transfer",
                    event.frame,
                    event.clock.tick,
                    &event.payload,
                ))?);
                hash.update(b"\n");
            }
        } else if event.class == LATCH {
            if let Some(hash) = hasher {
                hash.update(serde_json::to_vec(&(
                    "latch",
                    event.frame,
                    event.clock.tick,
                    number(event, "sequence")?,
                    number(event, "channel")?,
                    number(event, "actor")?,
                    number(event, "operation")?,
                    number(event, "value")?,
                ))?);
                hash.update(b"\n");
            }
        }
        Ok(())
    }
    pub(super) fn observe(&mut self, e: &EventEnvelope, cd: bool) -> Result<()> {
        match e.class.as_str() {
            FENCE => {
                let pos = Position::read(e)?;
                ensure!(
                    e.clock.tick == number(e, "ordinal")?
                        && pos.m68k_epoch > 0
                        && pos.z80_epoch > 0,
                    "invalid Neo Geo next-dispatch fence"
                );
                let Some(a) = self.start else {
                    self.start = Some(pos);
                    self.cpus = Some([pos.m68k, pos.z80]);
                    self.next = e.clock.tick;
                    self.epoch = number(e, "epoch")?;
                    self.count = pos.latch_count;
                    return Ok(());
                };
                let [m, z] = self.cpus.unwrap();
                ensure!(
                    self.closed_frame == Some(e.frame)
                        && self.latch_frame.is_none()
                        && pos.latch_count == self.count
                        && self.next == e.clock.tick
                        && (m.ordinal, z.ordinal) == (pos.m68k.ordinal, pos.z80.ordinal)
                        && m.tick <= pos.m68k.tick
                        && z.tick <= pos.z80.tick
                        && (pos.m68k_epoch, pos.z80_epoch) == (a.m68k_epoch, a.z80_epoch)
                        && pos.halt_refreshes >= a.halt_refreshes
                        && pos.irq_entries >= a.irq_entries
                        && pos.nmi_entries >= a.nmi_entries
                        && pos.resets >= a.resets,
                    "native Neo Geo CPU or latch endpoint differs from stream"
                );
                self.end = Some(pos);
            }
            CLASS => {
                ensure!(
                    self.latch_frame == Some(e.frame)
                        && self.next == e.clock.tick
                        && number(e, "ordinal")? == self.next,
                    "dispatch outside native Neo Geo interval"
                );
                self.next = self
                    .next
                    .checked_add(1)
                    .context("Neo Geo dispatch overflow")?;
                let cpu = number(e, "cpu_id")?;
                let state = hex::decode(
                    e.payload["state_le"]
                        .as_str()
                        .context("missing native CPU state")?,
                )?;
                let pc = number(e, "pc")?;
                let opcode = number(e, "opcode")?;
                if cpu == 0 {
                    ensure!(
                        state.len() == 74
                            && pc <= u64::from(u32::MAX)
                            && pc % 2 == 0
                            && opcode <= 65535,
                        "invalid 68k pipeline word"
                    );
                    let sr = u16::from_le_bytes(state[..2].try_into().unwrap());
                    let active = if sr & 0x2000 != 0 { 70 } else { 66 };
                    ensure!(
                        state[62..66] == state[active..active + 4],
                        "inconsistent 68k A7"
                    );
                } else {
                    ensure!(
                        cpu == 1
                            && state.len() == 42
                            && pc <= 65535
                            && opcode <= 255
                            && state[26] <= 2
                            && state[27] <= 1
                            && state[28] <= 1,
                        "invalid Z80 fetched state"
                    );
                    let mut r = e.clone();
                    r.payload = serde_json::json!({"pc":pc,"im":state[26],"map_kind":state[31],"map_offset":u32::from_le_bytes(state[32..36].try_into().unwrap()),"bank_main":u16::from_le_bytes(state[36..38].try_into().unwrap()),"bank_f000":state[38],"bank_e000":state[39],"bank_c000":state[40],"bank_8000":state[41]});
                    super::neogeo_sound_state::validate(&r, cd)?;
                }
                let lane =
                    &mut self.cpus.as_mut().context("missing Neo Geo opening")?[cpu as usize];
                let local = number(e, "local_ordinal")?;
                let tick = number(e, "cpu_tick")?;
                ensure!(
                    lane.ordinal == local && lane.tick <= tick,
                    "Neo Geo CPU ordinal or tick gap"
                );
                lane.ordinal = local.checked_add(1).context("local ordinal overflow")?;
                lane.tick = tick;
            }
            LATCH_FENCE => {
                ensure!(
                    e.clock.tick == self.next
                        && number(e, "next_ordinal")? == self.next
                        && number(e, "native_count")? == self.count
                        && number(e, "epoch")? == self.epoch,
                    "invalid Neo Geo latch count or dispatch fence"
                );
                if e.payload["closing"] == true {
                    ensure!(
                        self.latch_frame.take() == Some(e.frame),
                        "incorrect Neo Geo latch closing frame"
                    );
                    self.closed_frame = Some(e.frame);
                } else {
                    ensure!(
                        self.start.is_some()
                            && self.latch_frame.is_none()
                            && self
                                .closed_frame
                                .is_none_or(|f| f.checked_add(1) == Some(e.frame)),
                        "incorrect Neo Geo latch opening"
                    );
                    self.latch_frame = Some(e.frame);
                }
            }
            LATCH | super::neogeo_transfer::CLASS => {
                ensure!(
                    self.latch_frame == Some(e.frame)
                        && e.clock.tick == self.next
                        && number(e, "next_ordinal")? == self.next
                        && number(e, "sequence")? == self.count
                        && number(e, "epoch")? == self.epoch
                        && number(e, "channel")? <= 1
                        && number(e, "actor")? <= 3
                        && number(e, "operation")? <= 4
                        && number(e, "value")? <= 255,
                    "gapped or reordered Neo Geo latch event"
                );
                let channel = number(e, "channel")? as usize;
                let value = number(e, "value")? as u8;
                let last = &mut self.latch_values[channel];
                match number(e, "operation")? {
                    0 => {} // Submission queues a future scheduler callback.
                    1 => {
                        ensure!(
                            number(e, "actor")? == 0,
                            "a CPU is active in the latch synchronization callback"
                        );
                        *last = Some(value);
                    }
                    2 => {
                        ensure!(
                            last.is_none_or(|old| old == value),
                            "latch read differs from its latest observed value"
                        );
                        *last = Some(value);
                    }
                    3 => {
                        ensure!(value == 0, "latch clear must write zero");
                        *last = Some(value);
                    }
                    4 => *last = Some(value),
                    _ => unreachable!(),
                }
                self.count = self
                    .count
                    .checked_add(1)
                    .context("latch sequence overflow")?;
            }
            "frame_completed" => ensure!(
                self.closed_frame == Some(e.frame),
                "Neo Geo frame missing latch fence"
            ),
            _ => {}
        }
        Ok(())
    }
}
