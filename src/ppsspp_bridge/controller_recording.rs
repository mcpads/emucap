//! Controller publications and HLE guest copies between parked Allegrex fences.
use super::{PpssppBridge, WsTransport};
use crate::bundle::psp_controller::{CLOCK, EVENT, FENCE, MASK};
use crate::bundle::recording_manifest::{ControllerPollReplay, ControllerPollWord};
use crate::live::dispatch_recording::{
    self as archive, protocol, DispatchSideEvent, Fence, ResponsePosition,
};
use serde_json::{json, Value};
use std::{collections::VecDeque, fmt::Write};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cursor {
    cpu: Fence,
    events: u64,
    samples: u64,
}

fn decimal(v: &Value, key: &str) -> archive::Result<u64> {
    v[key]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| protocol(format!("invalid PSP controller {key}")))
}
fn word(v: &Value, key: &str) -> archive::Result<u32> {
    v[key]
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .ok_or_else(|| protocol(format!("invalid PSP controller {key}")))
}
fn flag(v: &Value, key: &str) -> archive::Result<bool> {
    v[key]
        .as_bool()
        .ok_or_else(|| protocol(format!("invalid PSP controller {key}")))
}
impl Cursor {
    fn parse(v: &Value, cpu: Fence, prefixed: bool) -> archive::Result<Self> {
        let events = decimal(
            v,
            if prefixed {
                "controller_events"
            } else {
                "events"
            },
        )?;
        let samples = decimal(
            v,
            if prefixed {
                "controller_samples"
            } else {
                "samples"
            },
        )?;
        if samples > events || decimal(v, "epoch")? != cpu.epoch {
            return Err(protocol("inconsistent controller cursor"));
        }
        Ok(Self {
            cpu,
            events,
            samples,
        })
    }
    fn matches(&self, cpu: Fence, pos: ResponsePosition) -> bool {
        self.cpu == cpu
            && pos.epoch == cpu.epoch
            && pos.tick == cpu.tick
            && pos.count == self.events
    }
    fn marker(&self, closing: bool) -> DispatchSideEvent {
        DispatchSideEvent {
            class: FENCE,
            domain: CLOCK,
            tick: self.cpu.tick,
            next_ordinal: self.cpu.ordinal,
            payload: json!({"epoch":self.cpu.epoch,"ordinal":self.cpu.ordinal,"sequence":self.events,"samples":self.samples,"closing":closing}),
        }
    }
}

pub(super) struct ControllerRecording {
    plan: Option<ControllerPollReplay>,
    used: usize,
    cursor: Option<Cursor>,
    opening: Option<Cursor>,
    pub(super) acquired: bool,
}
impl ControllerRecording {
    pub(super) fn new(plan: Option<ControllerPollReplay>) -> Self {
        Self {
            plan,
            used: 0,
            cursor: None,
            opening: None,
            acquired: false,
        }
    }
    pub(super) fn observe_position(&mut self, cpu: Fence, v: &Value) -> archive::Result<()> {
        self.cursor = Some(Cursor::parse(v, cpu, true)?);
        Ok(())
    }
    pub(super) fn response_cursor(&self) -> Option<ResponsePosition> {
        let c = self.cursor?;
        Some(ResponsePosition {
            count: c.events,
            epoch: c.cpu.epoch,
            tick: c.cpu.tick,
        })
    }
    fn suffix(&self) -> Option<&[ControllerPollWord]> {
        self.plan.as_ref().map(|p| &p.entries[self.used..])
    }
    pub(super) fn complete_inputs(&self) -> archive::Result<()> {
        if self.suffix().is_some_and(|p| !p.is_empty()) {
            return Err(archive::Error::Loss(
                "unused PSP controller replay entries".into(),
            ));
        }
        Ok(())
    }
}

impl<T: WsTransport> PpssppBridge<T> {
    pub(super) fn arm_controller(&mut self, cpu: Fence, restored: bool) -> archive::Result<()> {
        let Some(c) = self.controller_recording.as_ref() else {
            return Ok(());
        };
        let mut packet = String::new();
        let replay = c.plan.is_some();
        for r in c.suffix().unwrap_or_default() {
            write!(packet, "{}{:04x}", r.selector, r.controller_word).unwrap();
        }
        let r = self.trace_call(
            "controller_window_start",
            json!({"replay":replay,"plan":packet}),
        )?;
        if r["result"] != "ok" {
            return Err(protocol("PSP controller window failed to arm"));
        }
        let opening = Cursor::parse(&r, cpu, false)?;
        let c = self.controller_recording.as_mut().unwrap();
        if (restored && (opening.samples != 0 || opening.events != 0))
            || (!restored && c.cursor != Some(opening))
        {
            return Err(protocol("PSP controller opening moved"));
        }
        c.acquired = replay;
        c.opening = Some(opening);
        c.cursor = Some(opening);
        Ok(())
    }
    pub(super) fn finish_controller(&mut self, cpu: Fence) -> archive::Result<()> {
        let Some(c) = self.controller_recording.as_ref() else {
            return Ok(());
        };
        let opening = c
            .opening
            .ok_or_else(|| protocol("missing PSP controller opening"))?;
        let replay = c.plan.is_some();
        let observed = c.cursor;
        let r = self.trace_call("controller_window_finish", json!({}))?;
        if r["result"] == "lost" {
            return Err(archive::Error::Loss(
                "incomplete PSP controller interval or replay mismatch".into(),
            ));
        }
        if r["result"] != "ok" {
            return Err(protocol("invalid PSP controller finish"));
        }
        let closing = Cursor::parse(&r, cpu, false)?;
        let count = word(&r, "count")?;
        let consumed = word(&r, "consumed")?;
        if Some(closing) != observed
            || count > 65536
            || opening.events.checked_add(count.into()) != Some(closing.events)
            || closing.samples < opening.samples
            || closing.samples - opening.samples > u64::from(count)
            || u64::from(consumed)
                != if replay {
                    closing.samples - opening.samples
                } else {
                    0
                }
        {
            return Err(protocol(
                "PSP controller retained rows and parked counters disagree",
            ));
        }
        Ok(())
    }
    pub(super) fn controller_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: ResponsePosition,
        last: ResponsePosition,
    ) -> archive::Result<VecDeque<DispatchSideEvent>> {
        let c = self
            .controller_recording
            .as_ref()
            .ok_or_else(|| protocol("missing PSP controller capture"))?;
        let opening = c
            .opening
            .filter(|c| c.matches(open, first))
            .ok_or_else(|| protocol("controller opening fence mismatch"))?;
        let closing = c
            .cursor
            .filter(|c| c.matches(close, last))
            .ok_or_else(|| protocol("controller closing fence mismatch"))?;
        let count = closing.events - opening.events;
        let mut rows = VecDeque::with_capacity(count as usize + 2);
        rows.push_back(opening.marker(false));
        let mut samples = opening.samples;
        let mut offset = 0;
        let mut ordinal = open.ordinal;
        let mut tick = open.tick;
        while offset < count {
            if self
                .request_cancellation
                .as_ref()
                .is_some_and(|c| c.is_cancelled())
            {
                return Err(archive::Error::Cancelled);
            }
            let size = (count - offset).min(128);
            let page = self.trace_call(
                "controller_window_part",
                json!({"offset":offset,"count":size}),
            )?;
            let entries = page["entries"]
                .as_array()
                .filter(|e| page["result"] == "ok" && e.len() as u64 == size)
                .ok_or_else(|| protocol("incomplete PSP controller page"))?;
            for entry in entries {
                let state = self.controller_recording.as_mut().unwrap();
                let row = decode(
                    entry,
                    open.epoch,
                    opening.events + offset,
                    &mut samples,
                    state,
                )?;
                if !(ordinal..=close.ordinal).contains(&row.next_ordinal)
                    || !(tick..=close.tick).contains(&row.tick)
                {
                    return Err(protocol(
                        "controller publication or guest copy outside native interval",
                    ));
                }
                ordinal = row.next_ordinal;
                tick = row.tick;
                rows.push_back(row);
                offset += 1;
            }
        }
        if samples != closing.samples {
            return Err(protocol("controller publication count mismatch"));
        }
        rows.push_back(closing.marker(true));
        Ok(rows)
    }
}

fn decode(
    raw: &Value,
    epoch: u64,
    sequence: u64,
    samples: &mut u64,
    state: &mut ControllerRecording,
) -> archive::Result<DispatchSideEvent> {
    let kind = match raw["kind"].as_str() {
        Some("vblank_sample") => 0,
        Some("timer_sample") => 1,
        Some("peek") => 2,
        Some("read") => 3,
        Some("wake_read") => 4,
        _ => return Err(protocol("unknown PSP controller event")),
    };
    let tick = decimal(raw, "service_tick")?;
    let next_ordinal = decimal(raw, "next_cpu_ordinal")?;
    let sample_sequence = if raw.get("sample_sequence") == Some(&Value::Null) {
        0
    } else {
        decimal(raw, "sample_sequence")?
    };
    let slot = word(raw, "slot")?;
    let buttons = word(raw, "buttons")?;
    if decimal(raw, "index")? != sequence || slot >= 64 {
        return Err(protocol("invalid PSP controller event index or slot"));
    }
    let (native_word, replayed, guest_address, negative) = if kind < 2 {
        let native = word(raw, "native_word")?;
        let replayed = flag(raw, "replayed")?;
        *samples = samples
            .checked_add(1)
            .ok_or_else(|| protocol("PSP sample sequence overflow"))?;
        let applied = if let Some(suffix) = state.suffix() {
            let replay = suffix
                .first()
                .filter(|r| r.selector == kind)
                .ok_or_else(|| protocol("unmatched PSP controller replay selector"))?;
            (native & !MASK) | replay.controller_word
        } else {
            native
        };
        if sample_sequence != *samples || buttons != applied || replayed != state.plan.is_some() {
            return Err(protocol("PSP ring publication differs from replay plan"));
        }
        state.used += usize::from(replayed);
        (native, replayed, 0, false)
    } else {
        let dest = word(raw, "guest_address")?;
        if dest == 0 || sample_sequence > *samples {
            return Err(protocol("invalid PSP guest controller copy"));
        }
        (0, false, dest, flag(raw, "negative")?)
    };
    let (has_syscall, syscall_ordinal, syscall_pc, syscall_opcode, syscall_tick) =
        if let Some(c) = raw.get("syscall") {
            let owner = decimal(c, "ordinal")?;
            let pc = word(c, "pc")?;
            let opcode = word(c, "opcode")?;
            if !(2..=3).contains(&kind)
                || owner.checked_add(1) != Some(next_ordinal)
                || pc & 3 != 0
                || opcode & 0xfc00_003f != 12
            {
                return Err(protocol("invalid PSP copy syscall owner"));
            }
            (true, owner, pc, opcode, decimal(c, "dispatch_tick")?)
        } else {
            (false, 0, 0, 0, 0)
        };
    Ok(DispatchSideEvent {
        next_ordinal,
        class: EVENT,
        domain: CLOCK,
        tick,
        payload: json!({
            "epoch":epoch, "sequence":sequence, "kind":kind,"next_cpu_ordinal":next_ordinal,
            "sample_sequence":sample_sequence,"slot":slot,"buttons":buttons,"analog_le":word(raw,"analog_le")?,
            "sample_us_low":word(raw,"sample_us_low")?,"native_word":native_word,"replayed":replayed,
            "guest_address":guest_address,"negative":negative,"has_syscall":has_syscall,
            "syscall_ordinal":syscall_ordinal,"syscall_pc":syscall_pc,"syscall_opcode":syscall_opcode,"syscall_tick":syscall_tick
        }),
    })
}
