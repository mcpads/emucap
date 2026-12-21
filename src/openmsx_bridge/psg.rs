use super::*;
use crate::bundle::msx_psg::{valid_sample, CLOCK, FENCE, READ};
use crate::bundle::recording_manifest::ControllerPollReplay;
use crate::live::dispatch_recording::{DispatchSideEvent, Fence, ResponsePosition};

pub(super) struct Capture {
    plan: Option<ControllerPollReplay>,
    consumed: usize,
    pub(super) cursor: Option<ResponsePosition>,
    pub(super) acquired: bool,
}

impl Capture {
    pub(super) fn new(plan: Option<&ControllerPollReplay>) -> Self {
        Self {
            plan: plan.cloned(),
            consumed: 0,
            cursor: None,
            acquired: false,
        }
    }
    pub(super) fn remaining(&self) -> usize {
        self.plan
            .as_ref()
            .map_or(0, |p| p.entries.len() - self.consumed)
    }
}
fn invalid() -> OpenMsxBridgeError {
    OpenMsxBridgeError::Protocol("invalid native PSG interval".into())
}

fn numbers<const N: usize>(s: &str) -> BridgeResult<[u64; N]> {
    let mut fields = s.split_whitespace();
    let mut out = [0; N];
    for v in &mut out {
        *v = fields
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(invalid)?;
    }
    if fields.next().is_some() {
        return Err(invalid());
    }
    Ok(out)
}
fn fence(f: Fence, count: u64, closing: bool) -> DispatchSideEvent {
    DispatchSideEvent {
        next_ordinal: f.ordinal,
        class: FENCE,
        domain: CLOCK,
        tick: f.tick,
        payload: json!({"sequence":count,"epoch":f.epoch,"ordinal":f.ordinal,"closing":closing}),
    }
}
impl<C: OpenMsxControl> OpenMsxBridge<C> {
    pub(super) fn psg_position(&mut self, f: Fence) -> BridgeResult<()> {
        if self.psg.is_some() {
            let [count] = numbers(&self.trace("psg_position")?)?;
            self.psg.as_mut().unwrap().cursor = Some(ResponsePosition {
                count,
                tick: f.tick,
                epoch: f.epoch,
            });
        }
        Ok(())
    }
    pub(super) fn arm_psg(&mut self, f: Fence) -> BridgeResult<()> {
        let Some(cap) = &self.psg else { return Ok(()) };
        let mut command = String::from("psg_arm 1024 ");
        if let Some(plan) = &cap.plan {
            use std::fmt::Write;
            command.push_str("replay");
            for word in &plan.entries[cap.consumed..] {
                write!(
                    command,
                    " {}",
                    u32::from(word.selector) << 6 | word.controller_word
                )
                .unwrap();
            }
        } else {
            command.push_str("observe");
        }
        let [count] = numbers(&self.trace(&command)?)?;
        let cap = self.psg.as_mut().unwrap();
        cap.acquired = cap.plan.is_some();
        if cap
            .cursor
            .is_some_and(|p| (p.count, p.tick, p.epoch) != (count, f.tick, f.epoch))
        {
            return Err(invalid());
        }
        cap.cursor = Some(ResponsePosition {
            count,
            tick: f.tick,
            epoch: f.epoch,
        });
        Ok(())
    }
    pub(super) fn psg_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: ResponsePosition,
        last: ResponsePosition,
    ) -> BridgeResult<VecDeque<DispatchSideEvent>> {
        let [lo, hi, left] = numbers(&self.trace("psg_finish more")?)?;
        let count = hi
            .checked_sub(lo)
            .filter(|n| *n <= 1024)
            .ok_or_else(invalid)?;
        if (lo, open.tick, open.epoch) != (first.count, first.tick, first.epoch)
            || (hi, close.tick, close.epoch) != (last.count, last.tick, last.epoch)
        {
            return Err(invalid());
        }
        let mut rows = VecDeque::with_capacity(count as usize + 2);
        rows.push_back(fence(open, lo, false));
        let mut offset = 0;
        let mut tick = open.tick;
        let mut next = open.ordinal;
        while offset < count {
            let n = (count - offset).min(128);
            let page = self.trace(&format!("psg_part {offset} {n}"))?;
            if page.trim().lines().count() != n as usize {
                return Err(invalid());
            }
            for line in page.trim().lines() {
                let [sequence, owner, time, address, selector, pins, word, fixed, response, mode] =
                    numbers(line)?;
                let cap = self.psg.as_mut().ok_or_else(invalid)?;
                if sequence != lo + offset
                    || !(tick..=close.tick).contains(&time)
                    || !(open.ordinal..close.ordinal).contains(&owner)
                    || owner + 1 < next
                    || mode > 2
                    || !valid_sample(address, selector, pins, word, fixed, response)
                {
                    return Err(invalid());
                }
                tick = time;
                next = owner + 1;
                if let Some(plan) = &cap.plan {
                    let input = plan.entries.get(cap.consumed).ok_or_else(invalid)?;
                    if u64::from(input.selector) != selector
                        || u64::from(input.controller_word) != word
                    {
                        return Err(invalid());
                    }
                    cap.consumed += 1;
                } else if pins & 63 != word {
                    return Err(invalid());
                }
                rows.push_back(DispatchSideEvent {
                    next_ordinal: next,
                    class: READ,
                    domain: CLOCK,
                    tick: time,
                    payload: json!({
                        "sequence": sequence, "epoch": open.epoch, "owner": owner,
                        "io_address": address, "address_mode": mode, "selector": selector,
                        "pins": pins, "controller_word": word, "fixed_bits": fixed,
                        "response": response, "replayed": cap.plan.is_some()
                    }),
                });
                offset += 1;
            }
        }
        if left != self.psg.as_ref().ok_or_else(invalid)?.remaining() as u64 {
            return Err(invalid());
        }
        rows.push_back(fence(close, hi, true));
        Ok(rows)
    }
}
