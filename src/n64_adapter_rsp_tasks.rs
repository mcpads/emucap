//! Transfer native cxd4 task spans in RSP dispatch order while the R4300 is parked.
use super::*;
use crate::bundle::n64_rsp_clock::Position;
use archive::{DispatchSideEvent, ResponsePosition};
use std::collections::VecDeque;

pub(super) use crate::bundle::n64_rsp_tasks::{BOUNDARY, ROW};
#[derive(Clone, Copy)]
pub(super) struct Api {
    pub(super) start: unsafe extern "C" fn(u32, *mut u64, u32) -> c_int,
    read: unsafe extern "C" fn(u32, *mut u64, u32) -> c_int,
}
impl Api {
    pub(super) unsafe fn load(plugin: *mut c_void, core: *mut c_void) -> Option<Self> {
        symbol::<unsafe extern "C" fn(*mut u64, u32) -> c_int>(
            core,
            b"DebugEmucapRspTaskContext\0",
        )
        .ok()?;
        Some(Self {
            start: symbol(plugin, b"DebugEmucapRspStartTasks\0").ok()?,
            read: symbol(plugin, b"DebugEmucapRspReadTask\0").ok()?,
        })
    }
}
fn boundary(
    class: &'static str,
    cursor: ResponsePosition,
    parent: Position,
    closing: bool,
) -> archive::Result<DispatchSideEvent> {
    if parent.lle_tasks != cursor.count {
        return Err(archive::protocol(
            "RSP task counter moved at rendered boundary",
        ));
    }
    let mut payload = json!({"ordinal":cursor.tick,"epoch":cursor.epoch,"closing":closing,"lle_tasks":cursor.count,"gfx_bypasses":0,"audio_bypasses":0});
    parent.write(&mut payload);
    Ok(DispatchSideEvent {
        next_ordinal: cursor.tick,
        class,
        domain: PROFILE.clock,
        tick: cursor.tick,
        payload,
    })
}
pub(super) fn events(
    src: &WindowSource<'_>,
    opening: Fence,
    closing: Fence,
    first: ResponsePosition,
    last: ResponsePosition,
) -> archive::Result<VecDeque<DispatchSideEvent>> {
    let boundary_class = if src.host.trace_on_vi {
        crate::bundle::n64_rsp_tasks::VI_BOUNDARY
    } else {
        BOUNDARY
    };
    let api = src
        .api
        .tasks
        .ok_or_else(|| archive::protocol("missing RSP task ABI"))?;
    let open = src
        .open_parent
        .ok_or_else(|| archive::protocol("missing RSP task opening park"))?;
    let end = src
        .parent
        .ok_or_else(|| archive::protocol("missing RSP task closing park"))?;
    let count = last
        .count
        .checked_sub(first.count)
        .filter(|n| *n <= PROFILE.rows)
        .ok_or_else(|| archive::protocol("invalid native RSP task count"))?;
    let mut events = VecDeque::new();
    events.push_back(boundary(boundary_class, first, open, false)?);
    let mut next = opening.ordinal;
    for i in 0..count {
        let mut values = [0; 13];
        if unsafe { (api.read)(i as u32, values.as_mut_ptr(), 13) } != 1 {
            return Err(archive::protocol("missing native RSP task span"));
        }
        let [task, start, stop, epoch, ordinal, tick, pc, physical, opcode, slot, status, invocation, kind] =
            values;
        if task != first.count + i
            || start != next
            || stop < start
            || stop > closing.ordinal
            || epoch != open.epoch
        {
            return Err(archive::protocol(
                "RSP task range disagrees with native counters",
            ));
        }
        events.push_back(DispatchSideEvent {next_ordinal:stop, class:ROW,domain:PROFILE.clock,tick:stop,
            payload:json!({"epoch":first.epoch,"task":task,"first_ordinal":start,"end_ordinal":stop,
                "r4300_epoch":epoch,"r4300_ordinal":ordinal,"r4300_dispatch_tick":tick,"r4300_count_tick":invocation,
                "r4300_pc":pc,"r4300_physical":physical,"r4300_opcode":opcode,"r4300_delay_slot":slot,
                "r4300_status":status,"task_type":kind})});
        next = stop;
    }
    if next != closing.ordinal {
        return Err(archive::protocol(
            "RSP dispatches missing their native task",
        ));
    }
    events.push_back(boundary(boundary_class, last, end, true)?);
    Ok(events)
}
