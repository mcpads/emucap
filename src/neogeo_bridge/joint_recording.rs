//! MAME's actual host dispatch order with independent CPU clocks and sound-latch traffic.
use super::*;
use crate::live::dispatch_recording::{
    self as archive, DispatchSideEvent, Fence, Profile, ResponsePosition, Source,
};
use std::{collections::VecDeque, time::Instant};

pub(super) const PROFILE: Profile = Profile {
    opcode: "neogeo_scheduler_instruction",
    fence: "neogeo_scheduler_instruction_fence",
    clock: "mame.neogeo.dispatch_order",
    page: 128,
    rows: 262144,
};
pub(super) const SIDE: [&str; 2] = ["neogeo_sound_latch", "neogeo_sound_latch_fence"];
pub(super) const TRANSFER: &str = "neogeo_sound_transfer";
type Result<T> = archive::Result<T>;
#[derive(Clone, Copy)]
struct Position {
    joint: Fence,
    main: Fence,
    sound: Fence,
    latch: Fence,
    flags: [u64; 7],
}
pub(super) struct Joint<'a, G: GdbTransport> {
    host: &'a mut NeoGeoBridge<G>,
    position: Option<Position>,
    open: Option<Position>,
    transfer: bool,
    latch_rows: Vec<u8>,
}
impl<'a, G: GdbTransport> Joint<'a, G> {
    pub fn new(host: &'a mut NeoGeoBridge<G>, transfer: bool) -> Self {
        Self {
            host,
            position: None,
            open: None,
            transfer,
            latch_rows: Vec::new(),
        }
    }
    fn packet(&mut self, name: &str, args: &str) -> Result<String> {
        self.host
            .recording_packet(name, args)
            .map_err(archive::protocol)
    }
    fn native_fence(&mut self, name: &str, args: &str, finish: bool) -> Result<(Fence, u64)> {
        let reply = self.packet(name, args)?;
        if reply == "TRACE_LOST" {
            return Err(archive::Error::Loss(
                "native Neo Geo joint interval lost".into(),
            ));
        }
        archive::position(&reply, finish)
    }
    fn latch_cmd(&self, op: &str) -> String {
        format!(
            "{}{op}",
            if self.transfer {
                "neotransfertrace"
            } else {
                "neolatchtrace"
            }
        )
    }
    fn read_position(&mut self) -> Result<Option<Position>> {
        let latch_position = self.latch_cmd("position");
        let gather = [
            ("neojointtraceposition", true),
            ("m68ktraceposition", false),
            ("neoz80traceposition", false),
            (latch_position.as_str(), true),
        ];
        let mut fences = Vec::with_capacity(4);
        for (name, is_order) in gather {
            let raw = self.packet(name, "")?;
            if raw == "OFF_FENCE" {
                return Ok(None);
            }
            let f = archive::position(&raw, false)?.0;
            if is_order && f.tick != f.ordinal {
                return Err(archive::protocol("invalid native order fence"));
            }
            fences.push(f);
        }
        let [joint, main, sound, latch] = fences[..] else {
            unreachable!()
        };
        if [main, sound, latch].iter().any(|f| f.frame != joint.frame) || latch.epoch != joint.epoch
        {
            return Err(archive::protocol("unaligned native Neo Geo fences"));
        }
        let raw = self.packet("neoz80tracestatus", "")?;
        let flags: [u64; 7] = raw
            .split_whitespace()
            .map(str::parse)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(archive::protocol)?
            .try_into()
            .map_err(|_| archive::protocol("invalid audio endpoint"))?;
        if flags[4..].iter().any(|v| *v > 1) {
            return Err(archive::protocol("invalid halt/reset flags"));
        }
        Ok(Some(Position {
            joint,
            main,
            sound,
            latch,
            flags,
        }))
    }
}
impl<G: GdbTransport> Source<105> for Joint<'_, G> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn frame(&mut self) -> Result<u64> {
        self.host.frame()
    }
    fn position(&mut self) -> Result<Option<Fence>> {
        self.position = self.read_position()?;
        Ok(self.position.map(|p| p.joint))
    }
    fn start(&mut self, open: Fence) -> Result<Fence> {
        let p = self
            .position
            .filter(|p| p.joint == open)
            .ok_or_else(|| archive::protocol("unmeasured opening fence"))?;
        let (j, _) = self.native_fence(
            "neojointtracestart",
            &format!("{},{}", open.frame, PROFILE.rows),
            false,
        )?;
        let (l, _) = self.native_fence(
            &self.latch_cmd("start"),
            &format!("{},131072", open.frame),
            false,
        )?;
        if j != open || l != p.latch {
            return Err(archive::protocol("native recorder moved during arm"));
        }
        self.open = Some(p);
        Ok(j)
    }
    fn step(&mut self) -> Result<()> {
        Source::<96>::step(self.host)
    }
    fn finish(&mut self) -> Result<(Fence, u64)> {
        let end = self
            .position
            .ok_or_else(|| archive::protocol("missing closing fence"))?;
        let start = self
            .open
            .ok_or_else(|| archive::protocol("missing opening fence"))?;
        let (j, rows) = self.native_fence("neojointtracefinish", "", true)?;
        let (l, count) = self.native_fence(&self.latch_cmd("finish"), "", true)?;
        let main = end.main.ordinal.checked_sub(start.main.ordinal);
        let sound = end.sound.ordinal.checked_sub(start.sound.ordinal);
        if end.joint != j
            || end.latch != l
            || start.latch.ordinal.checked_add(count) != Some(l.ordinal)
            || count > 131072
            || main.zip(sound).and_then(|(a, b)| a.checked_add(b)) != Some(rows)
            || end.main.epoch != start.main.epoch
            || end.sound.epoch != start.sound.epoch
        {
            return Err(archive::protocol(
                "native per-device or latch counts differ from retained interval",
            ));
        }
        self.latch_rows.clear();
        for offset in (0..count).step_by(256) {
            let size = (count - offset).min(256);
            let data =
                hex::decode(self.packet(&self.latch_cmd("part"), &format!("{offset},{size}"))?)
                    .map_err(archive::protocol)?;
            let width = if self.transfer { 43 } else { 19 };
            if data.len() != width * size as usize {
                return Err(archive::protocol("short native latch page"));
            }
            self.latch_rows.extend_from_slice(&data);
        }
        Ok((j, rows))
    }
    fn response_cursor(&self) -> Option<ResponsePosition> {
        self.position.map(|p| ResponsePosition {
            count: p.latch.ordinal,
            tick: p.joint.ordinal,
            epoch: p.joint.epoch,
        })
    }
    fn response_events(
        &mut self,
        opening: Fence,
        closing: Fence,
        first: ResponsePosition,
        last: ResponsePosition,
    ) -> Result<VecDeque<DispatchSideEvent>> {
        let marker = |p: ResponsePosition, closing: bool| DispatchSideEvent {
            next_ordinal: p.tick,
            class: SIDE[1],
            domain: PROFILE.clock,
            tick: p.tick,
            payload: json!({"epoch":p.epoch,"native_count":p.count,"next_ordinal":p.tick,"closing":closing}),
        };
        let mut events = VecDeque::from([marker(first, false)]);
        let mut next = opening.ordinal;
        let width = if self.transfer { 43 } else { 19 };
        for (i, row) in self.latch_rows.chunks_exact(width).enumerate() {
            let seq = u64::from_le_bytes(row[..8].try_into().unwrap());
            let before = u64::from_le_bytes(row[8..16].try_into().unwrap());
            if seq != first.count + i as u64
                || !(next..=closing.ordinal).contains(&before)
                || row[16] > 7
                || row[17] > 4
            {
                return Err(archive::protocol("invalid native latch order"));
            }
            next = before;
            let mut payload = json!({"epoch":opening.epoch,"sequence":seq,"next_ordinal":before,
                "channel":row[16]&1,"actor":row[16]>>1,"operation":row[17],"value":row[18]});
            if self.transfer {
                for (key, bytes) in ["submit_sequence", "apply_sequence", "actor_dispatch"]
                    .into_iter()
                    .zip(row[19..].as_chunks::<8>().0)
                {
                    payload[key] = json!(u64::from_le_bytes(*bytes));
                }
            }
            events.push_back(DispatchSideEvent {
                next_ordinal: before,
                class: if self.transfer { TRANSFER } else { SIDE[0] },
                domain: PROFILE.clock,
                tick: before,
                payload,
            });
        }
        events.push_back(marker(last, true));
        Ok(events)
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> Result<Value> {
        let p = self
            .position
            .filter(|p| p.joint == f)
            .ok_or_else(|| archive::protocol("missing joint endpoint"))?;
        let s = p.flags;
        Ok(
            json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing,"m68k_ordinal":p.main.ordinal,"m68k_tick":p.main.tick,"m68k_epoch":p.main.epoch,
          "z80_ordinal":p.sound.ordinal,"z80_tick":p.sound.tick,"z80_epoch":p.sound.epoch,"latch_count":p.latch.ordinal,"halt_refreshes":s[0],"irq_entries":s[1],"nmi_entries":s[2],"resets":s[3],"external_halt":s[4]!=0,"external_reset":s[5]!=0,"instruction_halt":s[6]!=0}),
        )
    }
    fn page(&mut self, offset: u64, count: u64) -> Result<Vec<u8>> {
        hex::decode(self.packet("neojointtracepart", &format!("{offset},{count}"))?)
            .map_err(archive::protocol)
    }
    fn decode(row: &[u8; 105], epoch: u64, ordinal: u64) -> Result<(u64, Value)> {
        let seq = u64::from_le_bytes(row[..8].try_into().unwrap());
        let cpu = row[8];
        let r = &row[9..];
        let local = u64::from_le_bytes(r[..8].try_into().unwrap());
        let (tick, state, tail) = match cpu {
            0 => {
                let (t, s) =
                    <NeoGeoBridge<G> as Source<96>>::decode(r.try_into().unwrap(), epoch, local)?;
                (t, s, &r[22..96])
            }
            1 if r[61..].iter().all(|v| *v == 0) => {
                let (t, s) = <sound_recording::Sound<G> as Source<61>>::decode(
                    r[..61].try_into().unwrap(),
                    epoch,
                    local,
                )?;
                (t, s, &r[19..61])
            }
            _ => return Err(archive::protocol("invalid joint CPU tag or padding")),
        };
        if seq != ordinal {
            return Err(archive::protocol("wrong native joint ordinal"));
        }
        Ok((
            seq,
            json!({"ordinal":seq,"epoch":epoch,"cpu_id":cpu,"local_ordinal":local,"cpu_tick":tick,"pc":state["pc"],"opcode":state["opcode"],"state_le":hex::encode(tail)}),
        ))
    }
    fn clear(&mut self) -> Result<()> {
        let a = self.host.release_native_trace(&self.latch_cmd("clear"));
        let b = self.host.release_native_trace("neojointtraceclear");
        a.and(b)
    }
    fn set_deadline(&mut self, deadline: Instant) {
        self.host.recording_deadline = Some(deadline)
    }
    fn cleanup(&mut self) -> Result<u64> {
        let a = self.host.cleanup_native_trace(&self.latch_cmd("clear"));
        let b = self.host.cleanup_native_trace("neojointtraceclear");
        a.and(b)
    }
}
