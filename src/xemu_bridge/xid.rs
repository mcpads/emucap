//! Coordinate XID control/interrupt IN report publication with the native x86 interval.
use super::*;
use crate::bundle::{recording_manifest::ControllerPollReplay, xbox_xid};
use crate::live::dispatch_recording::{
    self as archive, DispatchSideEvent, Fence, ResponsePosition,
};
use std::collections::VecDeque;

pub(super) struct Capture {
    pub plan: Option<ControllerPollReplay>,
    pub cursor: Option<ResponsePosition>,
    pub consumed: usize,
}

impl<Q: QmpTransport, G: GdbTransport> XemuBridge<Q, G> {
    fn xid_cmd(&mut self, op: &str, a: u64, b: u64) -> archive::Result<String> {
        self.trace_cmd(op, a, b).map_err(archive::protocol)
    }
    fn xid_require(&mut self, op: &str, a: u64, b: u64) -> archive::Result<()> {
        if self.xid_cmd(op, a, b)? != "ok" {
            return Err(archive::protocol("native Xbox input operation refused"));
        }
        Ok(())
    }
    pub(super) fn xid_open(&mut self, f: Fence) -> archive::Result<()> {
        let Some(c) = &self.xid else { return Ok(()) };
        if c.cursor.is_some() {
            return Ok(());
        }
        let plan = c.plan.clone();
        self.xid_require("xid-arm", f.epoch, u64::from(plan.is_some()))?;
        if let Some(plan) = plan {
            for entry in &plan.entries {
                let (method, len, data) = xbox_xid::report(entry)
                    .ok_or_else(|| archive::protocol("invalid Xbox report plan"))?;
                self.xid_require(&format!("xid-plan:{}", hex::encode(data)), method, len)?;
            }
        }
        self.xid_cursor_at(f, false)
    }
    pub(super) fn xid_cursor_at(&mut self, f: Fence, closing: bool) -> archive::Result<()> {
        if self.xid.is_none() {
            return Ok(());
        }
        let status = self.xid_cmd("xid-status", 0, 0)?;
        let [epoch, count, cpu, rows, used, failed] = super::recording::words::<6>(&status)?;
        let c = self.xid.as_mut().unwrap();
        if cpu != f.ordinal
            || epoch != f.epoch
            || failed != 0
            || rows > 8192
            || closing
                && c.cursor
                    .is_none_or(|p| p.count.checked_add(rows) != Some(count))
            || !closing && (rows != 0 || used != 0)
        {
            return Err(archive::protocol(
                "Xbox USB report counters or replay differ at the native frame fence",
            ));
        }
        c.cursor = Some(ResponsePosition {
            count,
            epoch,
            tick: f.tick,
        });
        c.consumed = usize::try_from(used).map_err(archive::protocol)?;
        Ok(())
    }
    pub(super) fn xid_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: ResponsePosition,
        last: ResponsePosition,
    ) -> archive::Result<VecDeque<DispatchSideEvent>> {
        let delta = last
            .count
            .checked_sub(first.count)
            .filter(|n| *n <= 8192)
            .ok_or_else(|| archive::protocol("Xbox input counter regressed or overflowed"))?;
        let seal = |f: Fence, pos: ResponsePosition, closing| DispatchSideEvent {
            next_ordinal: f.ordinal,
            class: xbox_xid::FENCE,
            domain: xbox_xid::CLOCK,
            tick: f.tick,
            payload: json!({"ordinal":pos.count,"epoch":f.epoch,"next_cpu_ordinal":f.ordinal,"closing":closing}),
        };
        let mut out = VecDeque::from([seal(open, first, false)]);
        for i in 0..delta {
            let value = self.xid_cmd("xid-row", i, 0)?;
            let parts: Vec<_> = value.split_ascii_whitespace().collect();
            let [ordinal, frontier, tick, method, len, replayed, native, applied] =
                parts.as_slice()
            else {
                return Err(archive::protocol("invalid native Xbox USB report"));
            };
            let parse = |s: &str| s.parse::<u64>().map_err(archive::protocol);
            let (ordinal, frontier, tick, method, len, replayed) = (
                parse(ordinal)?,
                parse(frontier)?,
                parse(tick)?,
                parse(method)?,
                parse(len)?,
                parse(replayed)?,
            );
            if ordinal != first.count + i
                || !(open.ordinal..=close.ordinal).contains(&frontier)
                || !(open.tick..=close.tick).contains(&tick)
                || !(method == 0 && (1..=20).contains(&len) || method == 1 && len == 20)
                || replayed > 1
                || [native, applied].iter().any(|s| {
                    s.len() != 40
                        || !s.starts_with("0014")
                        || !s.bytes().all(|c| c.is_ascii_hexdigit())
                })
            {
                return Err(archive::protocol(
                    "invalid Xbox USB publication coordinates or report bytes",
                ));
            }
            out.push_back(DispatchSideEvent {next_ordinal:frontier,class:xbox_xid::REPORT,domain:xbox_xid::CLOCK,tick,
                payload:json!({"ordinal":ordinal,"epoch":first.epoch,"next_cpu_ordinal":frontier,"transfer":method,"length":len,"native":native,"applied":applied,"replayed":replayed==1})});
        }
        out.push_back(seal(close, last, true));
        Ok(out)
    }
    pub(super) fn xid_release(&mut self) -> archive::Result<()> {
        if self.xid.is_some() {
            self.xid_require("xid-clear", 0, 0)?;
        }
        Ok(())
    }
}
