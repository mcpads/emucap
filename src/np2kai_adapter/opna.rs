//! Correlate actual board86 register-14 reads with the guest IA-32 decoder.
use super::*;
use crate::bundle::{
    np2kai_opna::{CLOCK, FENCE, READ},
    recording_manifest::PollReplayFormat,
};
use crate::live::{
    dispatch_recording::{self as archive, DispatchSideEvent, Fence, ResponsePosition},
    recording_capability::{
        RecordingCapability, RecordingCapabilityOrigin as Origin, RecordingEventCapability,
    },
};

pub(super) fn extend_capability(cap: &mut RecordingCapability) -> Np2kaiResult<()> {
    let bad = |e: crate::event_contracts::EventContractError| Np2kaiError::Core(e.to_string());
    let registry = crate::event_contracts::EventContractRegistry::builtin().map_err(bad)?;
    for id in [READ, FENCE] {
        let c = registry.get(id).map_err(bad)?;
        cap.event_classes.push(RecordingEventCapability {
            id: id.into(),
            contract_sha256: c.contract_sha256.clone(),
            clock_domains: vec![CLOCK.into()],
            exact: true,
            stoppable: false,
            startable: false,
            filterable_fields: vec![],
        });
    }
    cap.poll_replay = Some(PollReplayFormat::Np2kaiOpnaV1);
    cap.poll_replay_origins = vec![Origin::ExternalSaveAlignment, Origin::NextFrameBoundary];
    cap.revision = cap
        .computed_revision()
        .map_err(|e| Np2kaiError::Core(e.to_string()))?;
    cap.validate(&registry)
        .map_err(|e| Np2kaiError::Core(e.to_string()))
}

pub(super) struct Recording {
    api: OpnaApi,
    plan: Option<Vec<u8>>,
    consumed: usize,
    pub acquired_replay: bool,
}

impl Recording {
    pub fn select(api: Option<OpnaApi>, req: &archive::Window) -> Np2kaiResult<Option<Self>> {
        let joint = req.selects(READ);
        if joint != req.selects(FENCE)
            || (joint
                && ![
                    "frame_boundary",
                    "frame_completed",
                    "pc98_np2kai_ia32_instruction",
                ]
                .iter()
                .all(|id| req.selects(id)))
            || (!joint && req.poll_replay.is_some())
        {
            return Err(Np2kaiError::BadParams(
                "OPNA reads require paired CPU and port fences plus both frame events".into(),
            ));
        }
        if !joint {
            return Ok(None);
        }
        let api = api
            .filter(|api| unsafe { (api.eligible)() } == 1)
            .ok_or_else(|| {
                Np2kaiError::BadState("PC-9801-86 is not the active sound board".into())
            })?;
        let plan = req
            .poll_replay
            .as_ref()
            .map(|p| {
                if p.format != PollReplayFormat::Np2kaiOpnaV1 || !p.valid() {
                    return Err(Np2kaiError::BadParams(
                        "invalid OPNA port-1 replay plan".into(),
                    ));
                }
                Ok(p.entries
                    .iter()
                    .map(|row| row.controller_word as u8)
                    .collect::<Vec<_>>())
            })
            .transpose()?;
        Ok(Some(Self {
            api,
            plan,
            consumed: 0,
            acquired_replay: false,
        }))
    }
    pub fn replayed(&self) -> bool {
        self.plan.is_some()
    }
    fn pos(&self) -> Option<[u64; 4]> {
        let mut pos = [0; 4];
        (unsafe { (self.api.position)(pos.as_mut_ptr(), 4) } == 1).then_some(pos)
    }
    pub fn cursor(&self) -> Option<ResponsePosition> {
        self.pos()
            .map(|[_, epoch, count, tick]| ResponsePosition { epoch, tick, count })
    }
    pub fn start(&mut self, open: Fence) -> archive::Result<()> {
        let pos = self
            .pos()
            .ok_or_else(|| archive::protocol("no OPNA cursor at CPU opening fence"))?;
        if (pos[0], pos[1], pos[3]) != (open.frame, open.epoch, open.tick) {
            return Err(archive::protocol(
                "OPNA frame/epoch/tick differs from CPU opening",
            ));
        }
        let remaining = self.plan.as_ref().map_or(&[][..], |p| &p[self.consumed..]);
        let mode = if self.replayed() { 2 } else { 0 };
        if unsafe { (self.api.start)(remaining.as_ptr(), remaining.len() as u32, mode) } != 1 {
            return Err(archive::protocol("OPNA native arm failed at CPU fence"));
        }
        self.acquired_replay |= self.replayed();
        Ok(())
    }
    pub fn events(
        &mut self,
        open: Fence,
        close: Fence,
        first: ResponsePosition,
        last: ResponsePosition,
    ) -> archive::Result<VecDeque<DispatchSideEvent>> {
        let mut native = [0; 5];
        if unsafe { (self.api.finish)(native.as_mut_ptr(), 5) } != 1 {
            return Err(archive::Error::Loss(
                "OPNA read overflow, invalid decode or insufficient replay entries".into(),
            ));
        }
        let count = native[4];
        if count > 8192
            || native[..4] != [close.frame, close.epoch, last.count, close.tick]
            || first.count.checked_add(count) != Some(last.count)
            || first.epoch != open.epoch
            || last.epoch != close.epoch
            || first.tick != open.tick
            || last.tick != close.tick
        {
            return Err(archive::protocol(
                "OPNA read fences or independent count disagree",
            ));
        }
        let fence = |f: Fence, cursor: ResponsePosition, closing| DispatchSideEvent {
            next_ordinal: f.ordinal,
            class: FENCE,
            domain: CLOCK,
            tick: f.tick,
            payload: json!({"epoch":f.epoch,"ordinal":cursor.count,"next_cpu_ordinal":f.ordinal,"closing":closing}),
        };
        let mut events = VecDeque::with_capacity(count as usize + 2);
        events.push_back(fence(open, first, false));
        let mut offset = 0;
        let mut prior = (open.ordinal, open.tick);
        while offset < count {
            let n = (count - offset).min(256) as usize;
            let mut bytes = vec![0; n * 40];
            if unsafe {
                (self.api.part)(
                    offset as u32,
                    n as u32,
                    bytes.as_mut_ptr(),
                    bytes.len() as u32,
                )
            } != n as i32
            {
                return Err(archive::protocol("incomplete native OPNA page"));
            }
            for row in bytes.as_chunks::<40>().0 {
                let u64_at = |off: usize| u64::from_le_bytes(row[off..off + 8].try_into().unwrap());
                let u32_at = |off: usize| u32::from_le_bytes(row[off..off + 4].try_into().unwrap());
                let (ordinal, owner, tick) = (u64_at(0), u64_at(8), u64_at(16));
                let (pc, port, reg15) = (u32_at(24), u32_at(28), u32_at(32));
                let (native, applied, replayed) = (row[36], row[37], self.replayed());
                let supplied = match &self.plan {
                    Some(p) => *p.get(self.consumed).ok_or_else(|| {
                        archive::protocol("unexpected OPNA read beyond supplied plan")
                    })?,
                    None => 0,
                };
                if ordinal != first.count + offset
                    || owner < prior.0
                    || owner >= close.ordinal
                    || tick < prior.1
                    || tick > close.tick
                    || port > 0xffff
                    || !matches!(port & 0xfff, 0x18a | 0x28a)
                    || reg15 > 255
                    || reg15 & 0x40 != 0
                    || row[38] != u8::from(replayed)
                    || row[39] != 0
                    || applied
                        != if replayed {
                            native & 0xc0 | supplied
                        } else {
                            native
                        }
                {
                    return Err(archive::protocol(
                        "invalid OPNA read ordering, port, replay or protected bits",
                    ));
                }
                events.push_back(DispatchSideEvent{next_ordinal:owner+1,class:READ,domain:CLOCK,tick,payload:json!({"epoch":open.epoch,"ordinal":ordinal,"owner_ordinal":owner,"pc":pc,"port":port,"reg15":reg15,"native":native,"applied":applied,"supplied_word":supplied,"replayed":replayed})});
                prior = (owner, tick);
                if replayed {
                    self.consumed += 1;
                }
                offset += 1;
            }
        }
        events.push_back(fence(close, last, true));
        Ok(events)
    }
    pub fn complete(&self) -> archive::Result<()> {
        if self.plan.as_ref().is_some_and(|p| p.len() != self.consumed) {
            return Err(archive::protocol(
                "OPNA replay ended with unconsumed entries",
            ));
        }
        Ok(())
    }
}
