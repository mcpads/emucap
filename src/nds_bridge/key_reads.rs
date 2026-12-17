//! NDK1 frame-bounded input history and exact-cursor replay.
use super::*;
use crate::bundle::nds_key_input::{selector_mask, CLOCK, FENCE, READ};
use crate::live::dispatch_recording::{
    self as archive, DispatchSideEvent, Fence, ResponsePosition,
};
use serde::Deserialize;
use std::collections::VecDeque;
use std::fmt::Write;

fn numbers<const N: usize>(s: &str) -> NdsResult<[u64; N]> {
    s.split_ascii_whitespace()
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| NdsBridgeError::BadState("invalid NDK1 native coordinates".into()))
}

pub(super) fn capability(
    cap: &mut crate::live::recording_capability::RecordingCapability,
) -> NdsResult<()> {
    add_classes(cap, [READ, FENCE])
}
pub(super) fn add_classes<const N: usize>(
    cap: &mut crate::live::recording_capability::RecordingCapability,
    ids: [&str; N],
) -> NdsResult<()> {
    let bad = |e: String| NdsBridgeError::BadState(e);
    let registry =
        crate::event_contracts::EventContractRegistry::builtin().map_err(|e| bad(e.to_string()))?;
    for id in ids {
        let c = registry.get(id).map_err(|e| bad(e.to_string()))?;
        cap.event_classes.push(serde_json::from_value(json!({"id":id,"contract_sha256":c.contract_sha256,"clock_domains":[CLOCK],"exact":true})).map_err(|e|bad(e.to_string()))?);
    }
    cap.revision = cap.computed_revision().map_err(|e| bad(e.to_string()))?;
    cap.validate(&registry).map_err(|e| bad(e.to_string()))
}
pub(super) fn description() -> Value {
    json!({"port":0,"domain":"nds_guest_key_register_reads","clock_domain":CLOCK,
       "encoding":"aligned_complete_bus_word","selector_encoding":"cpu_id<<8 | byte_width<<4 | (address&7)",
       "trace_method":"read_input_polls","replay_method":"queue_input_poll_replay","max_replay":1024,
       "scope":"last_joint_recorded_frame","replay_scope":"next_joint_frame","trace_capacity":16384,
       "boundary":"interpreter_data_read","counter":"generation_monotonic"})
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    generation: String,
    clock_epoch: u64,
    after_sequence: u64,
    entries: Vec<Word>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Word {
    selector: u16,
    controller_word: u32,
}

#[derive(Default)]
pub(super) struct State {
    pub available: bool,
    plan: Option<([u64; 3], String)>,
    pub last: Vec<Value>,
    pub epoch: Option<u64>,
}
impl<G: GdbTransport> NdsBridge<G> {
    pub(super) fn queued_keys(&self) -> bool {
        self.keys.plan.is_some()
    }
    pub(super) fn key_cursor(&mut self) -> NdsResult<[u64; 3]> {
        numbers(&self.owned_exchange("qEmucap,keysCursor")?)
    }
    pub(super) fn read_keys(&mut self, p: &Value) -> NdsResult<Value> {
        let [count, _, epoch] = self.key_cursor()?;
        let after = p.get("after_sequence").and_then(Value::as_u64).unwrap_or(0);
        let limit = p.get("limit").and_then(Value::as_u64).unwrap_or(128);
        if after > count || !(1..=1024).contains(&limit) {
            return Err(NdsBridgeError::BadParams("invalid keypad page".into()));
        }
        let history = if self.keys.epoch == Some(epoch) {
            self.keys.last.as_slice()
        } else {
            &[]
        };
        let first = history
            .first()
            .and_then(|e| e["sequence"].as_u64())
            .unwrap_or(count.saturating_add(1));
        let entries: Vec<_> = history
            .iter()
            .filter(|r| r["sequence"].as_u64().is_some_and(|n| n > after))
            .take(limit as usize)
            .collect();
        let last_retained = history.last().and_then(|r| r["sequence"].as_u64());
        Ok(
            json!({"generation":self.env.launch_id,"clock_epoch":epoch,"last_sequence":count,
            "first_available":first,"last_retained":last_retained,
            "unretained_after_last":last_retained.map_or(0,|last|count.saturating_sub(last)),
            "dropped_before_cursor":first.saturating_sub(after.saturating_add(1)),
            "next_sequence":entries.last().map(|r|r["sequence"].clone()).unwrap_or(json!(after)),
            "entries":entries,"domain":"nds_guest_key_register_reads","port":0}),
        )
    }
    pub(super) fn queue_keys(&mut self, p: &Value) -> NdsResult<Value> {
        let bad = |s: &str| NdsBridgeError::BadParams(s.into());
        let q: Plan = serde_json::from_value(p.clone()).map_err(|e| bad(&e.to_string()))?;
        let position = self.key_cursor()?;
        if self.env.launch_id.as_deref() != Some(q.generation.as_str())
            || (q.clock_epoch, q.after_sequence) != (position[2], position[0])
            || q.entries.len() > 1024
        {
            return Err(bad("stale generation, keypad epoch, cursor or plan size"));
        }
        if q.entries.is_empty() {
            self.keys.plan = None;
            return Ok(json!({"queued":0}));
        }
        if self.keys.plan.is_some() {
            return Err(bad("cancel the previous keypad replay before replacing it"));
        }
        let mut packet = "qEmucap,keysPlan:".to_owned();
        for w in &q.entries {
            let (cpu, address, width) =
                crate::bundle::nds_key_input::selector_parts(w.selector, w.controller_word)
                    .ok_or_else(|| bad("invalid DS keypad selector or response width"))?;
            write!(packet, "{cpu},{address},{width},{};", w.controller_word).unwrap();
        }
        self.keys.plan = Some((position, packet));
        Ok(json!({"queued":q.entries.len(),"after_sequence":position[0],"clock_epoch":position[2]}))
    }

    pub(super) fn arm_keys(
        &mut self,
        open: Fence,
        cursor: ResponsePosition,
    ) -> archive::Result<bool> {
        let plan = self.keys.plan.take();
        if plan
            .as_ref()
            .is_some_and(|(p, _)| *p != [cursor.count, open.ordinal, open.epoch])
        {
            return Err(archive::protocol(
                "keypad replay no longer at the queued scheduler fence",
            ));
        }
        let arm = format!(
            "qEmucap,keysArm:{},{},{}",
            open.frame, open.epoch, cursor.count
        );
        if self.owned_exchange(&arm).map_err(archive::protocol)? != "OK" {
            return Err(archive::protocol("NDK1 arm refused"));
        }
        let replaying = plan.is_some();
        if let Some((_, plan)) = plan {
            if self.owned_exchange(&plan).map_err(archive::protocol)? != "OK" {
                return Err(archive::protocol("NDK1 plan refused"));
            }
        }
        Ok(replaying)
    }

    pub(super) fn finish_keys(&mut self, end: ResponsePosition) -> archive::Result<()> {
        let result = self
            .owned_exchange("qEmucap,keysFinish")
            .map_err(archive::protocol)?;
        if result == "PLAN_DIFFERS" {
            return Err(archive::protocol(
                "DS keypad replay differs from the actual guest reads",
            ));
        }
        self.keys.last.clear();
        self.keys.epoch = None;
        if result == "TRACE_LOST" {
            return Err(archive::Error::Loss(
                "native keypad cursor, replay or buffer diverged".into(),
            ));
        }
        let [size] = numbers(&result).map_err(archive::protocol)?;
        if size > 16384 || size > end.count {
            return Err(archive::protocol("invalid NDK1 retained count"));
        }
        let mut rows = Vec::with_capacity(size as usize);
        for offset in (0..size).step_by(256) {
            let n = (size - offset).min(256);
            let reply = self
                .owned_exchange(&format!("qEmucap,keysPart:{offset},{n}"))
                .map_err(archive::protocol)?;
            let numbers = reply
                .split_ascii_whitespace()
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(archive::protocol)?;
            if numbers.len() != n as usize * 13 {
                return Err(archive::protocol("short NDK1 page"));
            }
            for row in numbers.as_chunks::<13>().0 {
                let [seq, global, local, tick, cpu, pc, op, addr, width, original, mask, applied, replay] =
                    *row;
                let (selector, trusted) = selector_mask(cpu, addr, width)
                    .ok_or_else(|| archive::protocol("invalid NDK1 address"))?;
                if seq != end.count - size + rows.len() as u64
                    || global >= end.tick
                    || original > u32::MAX.into()
                    || applied > u32::MAX.into()
                    || replay > 1
                    || (original ^ applied) & !mask != 0
                    || mask != u64::from(trusted)
                    || (replay == 0 && original != applied)
                {
                    return Err(archive::protocol("invalid native keypad read"));
                }
                rows.push(json!({"sequence":seq+1,"epoch":end.epoch,"dispatch_ordinal":global,"local_ordinal":local,"cpu_tick":tick,"cpu_id":cpu,"pc":pc,"opcode":op,"address":addr,"width":width,"selector":selector,"native_word":original,"replay_mask":mask,"controller_word":applied,"replayed":replay!=0}));
            }
        }
        self.keys.last = rows;
        self.keys.epoch = Some(end.epoch);
        Ok(())
    }
}
pub(super) fn events(
    rows: &[Value],
    open: Fence,
    close: Fence,
    first: ResponsePosition,
    last: ResponsePosition,
) -> archive::Result<VecDeque<DispatchSideEvent>> {
    if (first.tick, first.epoch) != (open.ordinal, open.epoch)
        || (last.tick, last.epoch) != (close.ordinal, close.epoch)
        || first.count.checked_add(rows.len() as u64) != Some(last.count)
    {
        return Err(archive::protocol("inconsistent NDK1 frame fences"));
    }
    let fence = |p: ResponsePosition, closing| DispatchSideEvent {
        next_ordinal: p.tick,
        class: FENCE,
        domain: CLOCK,
        tick: p.tick,
        payload: json!({"native_count":p.count,"epoch":p.epoch,"dispatch_ordinal":p.tick,"closing":closing}),
    };
    let mut result = VecDeque::from([fence(first, false)]);
    for row in rows {
        let owner = row["dispatch_ordinal"]
            .as_u64()
            .ok_or_else(|| archive::protocol("missing DS key read owner"))?;
        if owner < open.ordinal || owner >= close.ordinal {
            return Err(archive::protocol("DS key owner outside VBlank"));
        }
        result.push_back(DispatchSideEvent {
            next_ordinal: owner + 1,
            class: READ,
            domain: CLOCK,
            tick: owner,
            payload: row.clone(),
        });
    }
    result.push_back(fence(last, true));
    Ok(result)
}
