//! Main 68000 controller bus reads between independently sampled native fences.
use super::{GdbTransport, NeoGeoBridge};
use crate::bundle::neogeo_controller as pad;
use crate::bundle::recording_manifest::ControllerPollReplay;
use crate::live::dispatch_recording::{
    self as archive, protocol, DispatchSideEvent, Fence, ResponsePosition,
};
use serde_json::json;
use std::{collections::VecDeque, fmt::Write};

const MAX_READS: u64 = 8192;

pub(super) struct ControllerRecording {
    plan: Option<ControllerPollReplay>,
    used: usize,
    opening: Option<u64>,
    pub(super) cursor: Option<ResponsePosition>,
    pub(super) acquired: bool,
}

impl ControllerRecording {
    pub(super) fn new(plan: Option<ControllerPollReplay>) -> Self {
        Self {
            plan,
            used: 0,
            opening: None,
            cursor: None,
            acquired: false,
        }
    }
    fn packet_plan(&self) -> String {
        let Some(plan) = &self.plan else {
            return "-".into();
        };
        let mut packet = String::new();
        for entry in &plan.entries[self.used..] {
            write!(packet, "{:x}{:04x}", entry.selector, entry.controller_word).unwrap();
        }
        packet
    }
    pub(super) fn complete_inputs(&self) -> archive::Result<()> {
        if self
            .plan
            .as_ref()
            .is_some_and(|p| p.entries.len() != self.used)
        {
            return Err(archive::Error::Loss(
                "unused Neo Geo controller replay entries".into(),
            ));
        }
        Ok(())
    }
}

fn position(
    packet: &str,
    f: Fence,
    finished: bool,
) -> archive::Result<(ResponsePosition, u64, u64)> {
    if packet == "TRACE_LOST" {
        return Err(archive::Error::Loss(
            "incomplete Neo Geo controller read interval".into(),
        ));
    }
    let fields: Vec<u64> = packet
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(protocol)?;
    if fields.len() != if finished { 7 } else { 5 }
        || fields[0] != f.frame
        || fields[2] != f.tick
        || fields[3] != f.epoch
        || fields[4] != f.ordinal
    {
        return Err(protocol("controller and CPU native fences differ"));
    }
    Ok((
        ResponsePosition {
            count: fields[1],
            tick: f.tick,
            epoch: f.epoch,
        },
        fields.get(5).copied().unwrap_or_default(),
        fields.get(6).copied().unwrap_or_default(),
    ))
}

fn marker(cpu: Fence, count: u64, closing: bool) -> DispatchSideEvent {
    DispatchSideEvent {
        next_ordinal: cpu.ordinal,
        tick: cpu.tick,
        class: pad::FENCE,
        domain: pad::CLOCK,
        payload: json!({"epoch":cpu.epoch,"ordinal":count,"next_cpu_ordinal":cpu.ordinal,"closing":closing}),
    }
}

impl<G: GdbTransport> NeoGeoBridge<G> {
    pub(super) fn observe_controller(&mut self, cpu: Fence, saved: bool) -> archive::Result<()> {
        if self.controller_recording.is_none() {
            return Ok(());
        }
        let cmd = if saved {
            "neopadtracesavedposition"
        } else {
            "neopadtraceposition"
        };
        let packet = self.recording_packet(cmd, "").map_err(protocol)?;
        let pos = position(&packet, cpu, false)?.0;
        self.controller_recording.as_mut().unwrap().cursor = Some(pos);
        Ok(())
    }
    pub(super) fn arm_controller(&mut self, cpu: Fence, saved: bool) -> archive::Result<()> {
        let Some(state) = &self.controller_recording else {
            return Ok(());
        };
        let suffix = state.packet_plan();
        let cmd = if saved {
            "neopadtracesavedstart"
        } else {
            "neopadtracestart"
        };
        let packet = self
            .recording_packet(cmd, &format!("{},{MAX_READS},{suffix}", cpu.frame))
            .map_err(protocol)?;
        let pos = position(&packet, cpu, false)?.0;
        let state = self.controller_recording.as_mut().unwrap();
        state.acquired |= state.plan.is_some();
        if saved && pos.count != 0
            || state
                .cursor
                .is_some_and(|v| v.count != pos.count || v.tick != pos.tick || v.epoch != pos.epoch)
        {
            return Err(protocol("controller read cursor moved before arming"));
        }
        state.opening = Some(pos.count);
        state.cursor = Some(pos);
        Ok(())
    }
    pub(super) fn finish_controller(&mut self, cpu: Fence) -> archive::Result<()> {
        if self.controller_recording.is_none() {
            return Ok(());
        }
        let packet = self
            .recording_packet("neopadtracefinish", "")
            .map_err(protocol)?;
        let (pos, count, consumed) = position(&packet, cpu, true)?;
        let state = self.controller_recording.as_ref().unwrap();
        if state.cursor.is_none_or(|v| v.count != pos.count)
            || state.opening.and_then(|n| n.checked_add(count)) != Some(pos.count)
            || count > MAX_READS
            || consumed != if state.plan.is_some() { count } else { 0 }
        {
            return Err(protocol(
                "invalid sealed controller read count or replay consumption",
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
        let count = last
            .count
            .checked_sub(first.count)
            .filter(|n| *n <= MAX_READS)
            .ok_or_else(|| protocol("invalid controller interval length"))?;
        if first.tick != open.tick
            || last.tick != close.tick
            || first.epoch != open.epoch
            || last.epoch != close.epoch
        {
            return Err(protocol("controller interval differs from CPU interval"));
        }
        let mut events = VecDeque::from([marker(open, first.count, false)]);
        let mut ordinal = open.ordinal;
        let mut tick = open.tick;
        let mut offset = 0;
        while offset < count {
            if self
                .request_cancellation
                .as_ref()
                .is_some_and(|v| v.is_cancelled())
            {
                return Err(archive::Error::Cancelled);
            }
            let size = (count - offset).min(256);
            let packet = self
                .recording_packet("neopadtracepart", &format!("{offset},{size}"))
                .map_err(protocol)?;
            let bytes = hex::decode(packet).map_err(protocol)?;
            if bytes.len() != size as usize * 40 {
                return Err(protocol("invalid native Neo Geo controller page length"));
            }
            for row in bytes.as_chunks::<40>().0 {
                let state = self.controller_recording.as_mut().unwrap();
                let event = decode(row, &self.system, open.epoch, first.count + offset, state)?;
                if !(ordinal..=close.ordinal).contains(&event.next_ordinal)
                    || !(tick..=close.tick).contains(&event.tick)
                {
                    return Err(protocol("controller read outside its native frame"));
                }
                ordinal = event.next_ordinal;
                tick = event.tick;
                events.push_back(event);
                offset += 1;
            }
        }
        events.push_back(marker(close, last.count, true));
        Ok(events)
    }
}

fn decode(
    row: &[u8; 40],
    system: &str,
    epoch: u64,
    index: u64,
    state: &mut ControllerRecording,
) -> archive::Result<DispatchSideEvent> {
    let wide = |i| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
    let short = |i| u16::from_le_bytes(row[i..i + 2].try_into().unwrap());
    if wide(0) != index || row[39] != u8::from(state.plan.is_some()) {
        return Err(protocol(
            "unexpected Neo Geo controller read index or replay status",
        ));
    }
    let read = pad::Read {
        epoch,
        index,
        next_cpu_ordinal: wide(8),
        address: u32::from_le_bytes(row[24..28].try_into().unwrap()),
        mem_mask: short(28),
        replay_mask: short(30),
        native_word: short(32),
        supplied_word: short(34),
        applied_word: short(36),
        selector: u16::from(row[38]),
        replayed: row[39] != 0,
    };
    let entry = state.plan.as_ref().and_then(|p| p.entries.get(state.used));
    read.validate(system, entry).map_err(protocol)?;
    state.used += usize::from(read.replayed);
    Ok(DispatchSideEvent {
        next_ordinal: read.next_cpu_ordinal,
        class: pad::READ,
        domain: pad::CLOCK,
        tick: wide(16),
        payload: serde_json::to_value(read).map_err(protocol)?,
    })
}
