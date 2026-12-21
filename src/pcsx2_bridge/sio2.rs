//! Completed SIO2 DualShock2 button responses, recorded at output FIFO publication.
use super::*;
use crate::live::dispatch_recording::{
    self as archive, DispatchSideEvent, Fence, ResponsePosition,
};
use std::collections::VecDeque;

pub(super) const READ: &str = "ps2_sio2_pad_response";
pub(super) const FENCE: &str = "ps2_sio2_pad_fence";

#[derive(Default)]
pub(super) struct Recording {
    pub plan: Option<Vec<u16>>,
    pub consumed: usize,
    pub cursor: Option<ResponsePosition>,
    pub acquired: bool,
}

fn words<const N: usize>(raw: &[u8]) -> archive::Result<[u64; N]> {
    let (chunks, rem) = raw.as_chunks::<8>();
    if !rem.is_empty() || chunks.len() != N {
        return Err(archive::protocol("invalid native SIO2 tuple size"));
    }
    Ok(std::array::from_fn(|i| u64::from_le_bytes(chunks[i])))
}

impl<T: PineTransport> Pcsx2Bridge<T> {
    pub(super) fn sio2_eligible(&mut self) -> BridgeResult<bool> {
        if self.host_api < 14 {
            return Ok(false);
        }
        Ok(self.record_call(0xaa, &[])?.is_some())
    }

    fn sio2_call(&mut self, cmd: u8, args: &[u8]) -> archive::Result<Vec<u8>> {
        self.record_call(cmd, args)
            .map_err(archive::protocol)?
            .ok_or_else(|| archive::protocol("native SIO2 recording operation refused"))
    }

    pub(super) fn sio2_cursor(&mut self, cpu: Fence) -> archive::Result<()> {
        if self.sio2.is_none() {
            return Ok(());
        }
        let [frame, epoch, next, tick, count] = words(&self.sio2_call(0xab, &[])?)?;
        if (frame, epoch, next, tick) != (cpu.frame, cpu.epoch, cpu.ordinal, cpu.tick) {
            return Err(archive::protocol("SIO2 cursor disagrees with EE fence"));
        }
        self.sio2.as_mut().unwrap().cursor = Some(ResponsePosition { epoch, count, tick });
        Ok(())
    }

    pub(super) fn sio2_start(&mut self, cpu: Fence) -> archive::Result<()> {
        let Some(side) = &self.sio2 else {
            return Ok(());
        };
        let cursor = side
            .cursor
            .ok_or_else(|| archive::protocol("missing SIO2 opening cursor"))?;
        let plan = side.plan.as_ref().map_or(&[][..], |p| &p[side.consumed..]);
        let replay = side.plan.is_some();
        let mut args = cpu.frame.to_le_bytes().to_vec();
        args.extend(u32::from(replay).to_le_bytes());
        args.extend((plan.len() as u32).to_le_bytes());
        for v in plan {
            args.extend(v.to_le_bytes());
        }
        let returned: [u64; 5] = words(&self.sio2_call(0xac, &args)?)?;
        if returned != [cpu.frame, cpu.epoch, cpu.ordinal, cpu.tick, cursor.count] {
            return Err(archive::protocol("SIO2 cursor moved when armed"));
        }
        self.sio2.as_mut().unwrap().acquired |= replay;
        Ok(())
    }

    pub(super) fn sio2_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: ResponsePosition,
        last: ResponsePosition,
    ) -> archive::Result<VecDeque<DispatchSideEvent>> {
        let [frame, epoch, next, tick, end, count, lost] = words(&self.sio2_call(0xad, &[])?)?;
        if lost != 0 {
            return Err(archive::Error::Loss(
                "SIO2 buffer overflow, topology change or insufficient replay".into(),
            ));
        }
        if [frame, epoch, next, tick, end]
            != [
                close.frame,
                close.epoch,
                close.ordinal,
                close.tick,
                last.count,
            ]
            || first.count.checked_add(count) != Some(end)
            || count > 8192
            || first.epoch != open.epoch
            || last.epoch != close.epoch
            || first.tick != open.tick
            || last.tick != close.tick
        {
            return Err(archive::protocol(
                "SIO2 native count or closing fence differs",
            ));
        }
        let fence = |cpu: Fence, n: u64, closing: bool| DispatchSideEvent {
            next_ordinal: cpu.ordinal,
            class: FENCE,
            domain: EE_CLOCK_DOMAIN,
            tick: cpu.tick,
            payload: json!({"epoch":cpu.epoch,"ordinal":n,"next_cpu_ordinal":cpu.ordinal,"closing":closing}),
        };
        let mut events = VecDeque::from([fence(open, first.count, false)]);
        let mut offset = 0;
        let mut last_next = open.ordinal;
        let mut last_tick = open.tick;
        while offset < count {
            let n = (count - offset).min(128) as u32;
            let mut args = (offset as u32).to_le_bytes().to_vec();
            args.extend(n.to_le_bytes());
            let page = self.sio2_call(0xae, &args)?;
            if page.len() != n as usize * 96 {
                return Err(archive::protocol("truncated SIO2 response page"));
            }
            for bytes in page.as_chunks::<96>().0 {
                let [ep, ord, owner, t, iop, mode, length, dma, native, applied, supplied, replayed] =
                    words(bytes)?;
                let side = self.sio2.as_mut().unwrap();
                let expected = side
                    .plan
                    .as_ref()
                    .and_then(|p| p.get(side.consumed))
                    .copied();
                if ep != epoch
                    || ord != first.count + offset
                    || !(last_next..=close.ordinal).contains(&owner)
                    || !(last_tick..=close.tick).contains(&t)
                    || !matches!(mode, 0x41 | 0x73 | 0x79)
                    || length < 5
                    || dma > 1
                    || native > 0xffff
                    || applied > 0xffff
                    || supplied > 0xffff
                    || replayed != u64::from(side.plan.is_some())
                    || (side.plan.is_some()
                        && (expected.map(u64::from) != Some(supplied) || applied != supplied))
                    || (side.plan.is_none() && (supplied != 0 || applied != native))
                {
                    return Err(archive::protocol(
                        "SIO2 native guest response or replay mismatch",
                    ));
                }
                side.consumed += usize::from(replayed != 0);
                events.push_back(DispatchSideEvent{next_ordinal:owner, class:READ,domain:EE_CLOCK_DOMAIN,tick:t,
                    payload:json!({"epoch":ep,"ordinal":ord,"next_cpu_ordinal":owner,"iop_cycle":iop,
                        "port":0,"slot":0,"mode":mode,"command":0x42,"tx_bytes":length,"via_dma":dma!=0,
                        "native_word":native,"applied_word":applied,"supplied_word":supplied,"replayed":replayed!=0})});
                last_next = owner;
                last_tick = t;
                offset += 1;
            }
        }
        events.push_back(fence(close, last.count, true));
        Ok(events)
    }
}
