//! Bounded completed cartridge-copy observations from the parked pure interpreter.
use super::*;
use crate::live::dispatch_recording::{
    self as archive, DispatchSideEvent, Fence, ResponsePosition,
};
pub(super) const COPY: &str = "n64_pi_rom_dma";
pub(super) const FENCE: &str = "n64_pi_rom_dma_fence";
const DOMAIN: &str = "mupen64plus.committed_count";

#[derive(Clone, Copy)]
pub(super) struct Exports {
    enable: unsafe extern "C" fn(c_int) -> c_int,
    position: unsafe extern "C" fn(*mut u64, u32) -> c_int,
    read: unsafe extern "C" fn(u64, *mut u64, u32, *mut u8, *mut u8, u32) -> c_int,
}
pub(super) struct Probe(Exports);
impl Drop for Probe {
    fn drop(&mut self) {
        unsafe {
            (self.0.enable)(0);
        }
    }
}
impl Exports {
    pub(super) unsafe fn load(handle: *mut c_void) -> Option<Self> {
        Some(Self {
            enable: symbol(handle, b"DebugEmucapPiDmaEnable\0").ok()?,
            position: symbol(handle, b"DebugEmucapPiDmaPosition\0").ok()?,
            read: symbol(handle, b"DebugEmucapPiDmaRead\0").ok()?,
        })
    }
    pub(super) fn arm(self) -> N64Result<Probe> {
        if unsafe { (self.enable)(1) } != 1 {
            return Err(N64Error::BadState(
                "native PI DMA observation unavailable".into(),
            ));
        }
        Ok(Probe(self))
    }
    pub(super) fn cursor(self) -> ResponsePosition {
        let mut v = [0; 3];
        if unsafe { (self.position)(v.as_mut_ptr(), 3) } != 1 {
            v = [0; 3];
        }
        ResponsePosition {
            epoch: v[0],
            tick: v[1],
            count: v[2],
        }
    }
    pub(super) fn events(
        self,
        open: Fence,
        close: Fence,
        first: ResponsePosition,
        last: ResponsePosition,
    ) -> archive::Result<VecDeque<DispatchSideEvent>> {
        if first.epoch == 0
            || first.epoch != open.epoch
            || last.epoch != close.epoch
            || last.tick < first.tick
            || last.count < first.count
        {
            return Err(archive::protocol("PI DMA fence coordinate differs"));
        }
        if last.count - first.count > 128 {
            return Err(archive::Error::Loss(
                "native PI DMA history overwritten".into(),
            ));
        }
        let fence = |pos: Fence, p: ResponsePosition, closing| DispatchSideEvent {
            next_ordinal: pos.ordinal,
            class: FENCE,
            domain: DOMAIN,
            tick: p.tick,
            payload: json!({"sequence":p.count,"epoch":p.epoch,"next_dispatch_ordinal":pos.ordinal,"closing":closing}),
        };
        let mut events = VecDeque::from([fence(open, first, false)]);
        let (mut prev_tick, mut prev_next) = (first.tick, open.ordinal);
        for n in first.count..last.count {
            let seq = n + 1;
            let mut v = [0; 10];
            let mut rom = [0; 64];
            let mut ram = [0; 64];
            if unsafe {
                (self.read)(
                    seq,
                    v.as_mut_ptr(),
                    10,
                    rom.as_mut_ptr(),
                    ram.as_mut_ptr(),
                    64,
                )
            } != 1
            {
                return Err(archive::Error::Loss("missing native PI DMA copy".into()));
            }
            let [sequence, epoch, next, tick, bus, offset, address, length, backed, sampled] = v;
            if sequence != seq
                || epoch != first.epoch
                || !(prev_next..=close.ordinal).contains(&next)
                || !(prev_tick..=last.tick).contains(&tick)
                || backed > length
                || sampled != backed.min(64)
                || bus < 0x1000_0000
                || !bus.is_multiple_of(2)
                || bus & 0x03ff_ffff != offset
            {
                return Err(archive::protocol("invalid native PI DMA copy"));
            }
            let size = sampled as usize;
            events.push_back(DispatchSideEvent{next_ordinal:next,domain:DOMAIN,class:COPY,tick,payload:json!({"sequence":seq,"epoch":epoch,"next_dispatch_ordinal":next,"cart_address":bus,"rom_offset":offset,"rdram_address":address,"length":length,"backed_length":backed,"rom_prefix":hex::encode(&rom[..size]),"rdram_prefix":hex::encode(&ram[..size])})});
            prev_next = next;
            prev_tick = tick;
        }
        events.push_back(fence(close, last, true));
        Ok(events)
    }
}
