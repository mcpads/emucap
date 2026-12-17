//! Generation-owned successful controller responses and bounded provenance.
use super::*;
use crate::live::dispatch_recording as archive;
use std::sync::{Mutex, OnceLock};
pub(super) static POLL_COUNT: AtomicU64 = AtomicU64::new(0);
const CAPACITY: usize = 4096;
#[derive(Clone)]
struct Poll {
    next_dispatch: Option<u64>,
    sequence: u64,
    epoch: u64,
    tick: u64,
    replay: Option<(u64, usize)>,
    word: u32,
    frame: u64,
    vi: u64,
}
const MAX_REPLAY: usize = 1024;
const SELECTOR: u64 = 1; // Joybus JCMD_CONTROLLER_READ

#[derive(Default)]
struct PollHistory {
    dispatch_probe: Option<DispatchProbe>,
    ring: VecDeque<Poll>,
    replay_id: u64,
    replay_epoch: u64,
    replay: VecDeque<u32>,
    consumed: usize,
    recording_plan: Option<(u64, usize)>,
    disposition: &'static str,
    position: (u64, u64),
}

impl PollHistory {
    fn check_epoch(&mut self, epoch: u64) {
        if !self.replay.is_empty() && self.replay_epoch != epoch {
            self.replay.clear();
            self.disposition = "epoch_changed";
        }
    }
    fn queue(&mut self, epoch: u64, entries: VecDeque<u32>) -> N64Result<()> {
        self.check_epoch(epoch);
        if entries.is_empty() {
            if !self.replay.is_empty() {
                self.replay.clear();
                self.disposition = "cancelled";
            }
            return Ok(());
        }
        if !self.replay.is_empty() {
            return Err(N64Error::BadState(
                "cancel the pending N64 replay before replacing it".into(),
            ));
        }
        self.replay_id = self
            .replay_id
            .checked_add(1)
            .ok_or_else(|| N64Error::BadState("poll replay id exhausted".into()))?;
        self.replay_epoch = epoch;
        self.replay = entries;
        self.consumed = 0;
        self.disposition = "queued";
        Ok(())
    }
    fn select_word(&mut self, word: u32, epoch: u64, tick: u64) -> u32 {
        self.check_epoch(epoch);
        self.position = (epoch, tick);
        self.replay.front().copied().unwrap_or(word)
    }
    fn commit_word(&mut self, word: u32) -> Option<(u64, usize)> {
        let expected = self.replay.front().copied()?;
        if expected != word {
            self.replay.clear();
            self.disposition = "response_mismatch";
            return None;
        }
        self.replay.pop_front();
        let index = self.consumed;
        self.consumed += 1;
        self.disposition = if self.replay.is_empty() {
            "completed"
        } else {
            "consuming"
        };
        Some((self.replay_id, index))
    }
}
fn history() -> &'static Mutex<PollHistory> {
    static HISTORY: OnceLock<Mutex<PollHistory>> = OnceLock::new();
    HISTORY.get_or_init(|| Mutex::new(PollHistory::default()))
}
pub(super) fn reset() {
    POLL_COUNT.store(0, Ordering::Release);
    *history().lock().unwrap_or_else(|e| e.into_inner()) = PollHistory::default();
}
pub(super) extern "C" fn select_word(word: u32, epoch: u64, tick: u64) -> u32 {
    history()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .select_word(word, epoch, tick)
}
pub(super) extern "C" fn completed(word: u32) {
    let sequence = POLL_COUNT.load(Ordering::Acquire) + 1;
    {
        let mut h = history().lock().unwrap_or_else(|e| e.into_inner());
        let (epoch, tick) = h.position;
        let replay = h.commit_word(word);
        if h.ring.len() == CAPACITY {
            h.ring.pop_front();
        }
        // Native completion is synchronous on the interpreter thread after the four PIF
        // bytes were written. Reading its last dispatch here requires no cross-thread sample.
        let next_dispatch = h.dispatch_probe.and_then(|probe| {
            let mut v = [0; 8];
            let mut committed_tick = 0;
            let sampled_epoch = unsafe { (probe.clock)(&mut committed_tick) };
            (sampled_epoch == epoch
                && committed_tick == tick
                && unsafe { (probe.dispatch)(v.as_mut_ptr(), 8) } == 1
                && v[0] == epoch)
                .then(|| v[1].checked_add(1))
                .flatten()
        });
        h.ring.push_back(Poll {
            next_dispatch,
            sequence,
            word,
            epoch,
            tick,
            replay,
            frame: FRAME_COUNT.load(Ordering::Acquire),
            vi: VI_COUNT.load(Ordering::Acquire),
        });
        POLL_COUNT.store(sequence, Ordering::Release);
    }
    frame::poll_callback(sequence);
}
pub(super) fn begin_recording_replay(
    plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    epoch: u64,
) -> archive::Result<()> {
    if let Some(plan) = plan.filter(|p| !p.entries.is_empty()) {
        let mut h = history().lock().unwrap_or_else(|e| e.into_inner());
        h.queue(
            epoch,
            plan.entries.iter().map(|w| w.controller_word).collect(),
        )
        .map_err(archive::protocol)?;
        h.recording_plan = Some((h.replay_id, plan.entries.len()));
    }
    Ok(())
}
pub(super) fn complete_recording_replay() -> archive::Result<()> {
    let h = history().lock().unwrap_or_else(|e| e.into_inner());
    if h.recording_plan.is_some_and(|(id, len)| {
        h.replay_id != id || h.consumed != len || h.disposition != "completed"
    }) {
        return Err(archive::protocol(
            "declared N64 replay was not fully consumed at the closing fence",
        ));
    }
    Ok(())
}
pub(super) fn clear_recording_replay() {
    let mut h = history().lock().unwrap_or_else(|e| e.into_inner());
    if h.recording_plan.take().is_some() && !h.replay.is_empty() {
        h.replay.clear();
        h.disposition = "cancelled";
    }
}
pub(super) fn capability() -> Value {
    json!({"port":0,"domain":"port0_successful_controller_read_response","counter":"generation_monotonic",
        "boundary":"pif_response_written_before_si_dma_and_guest_copy","trace_capacity":CAPACITY,
        "trace_method":"read_input_polls","step_method":"step_input_polls",
        "replay_method":"queue_input_poll_replay","max_replay":MAX_REPLAY,"selector":SELECTOR,
        "clock_domain":"mupen64plus.committed_count","clock_unit":"modeled_count_tick",
        "word_bits":32,"valid_word_mask":0xffff3fff_u32})
}
impl Mupen64PlusHost {
    fn frozen_poll_epoch(&self) -> u64 {
        let mut tick = 0;
        unsafe { (self.api.core_poll_position)(&mut tick) }
    }
    pub(super) fn require_no_pending_poll_replay(&self) -> N64Result<()> {
        let mut h = history().lock().unwrap_or_else(|e| e.into_inner());
        if self.is_frozen_boundary() {
            h.check_epoch(self.frozen_poll_epoch());
        }
        if !h.replay.is_empty() {
            return Err(N64Error::BadState(
                "controller input belongs to pending N64 poll replay".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn queue_input_poll_replay(&self, params: &Value) -> N64Result<Value> {
        self.require_frozen("queue_input_poll_replay")?;
        let generation = params
            .get("generation")
            .and_then(Value::as_str)
            .ok_or_else(|| N64Error::BadParams("generation is required".into()))?;
        let cursor = required_num(params, "after_sequence")?;
        let requested_epoch = required_num(params, "clock_epoch")?;
        let epoch = self.frozen_poll_epoch();
        if self.launch_id.as_deref() != Some(generation)
            || epoch == 0
            || requested_epoch != epoch
            || cursor != POLL_COUNT.load(Ordering::Acquire)
        {
            return Err(N64Error::BadState(
                "poll replay generation, epoch or cursor differs from the frozen producer".into(),
            ));
        }
        let entries = params
            .get("entries")
            .and_then(Value::as_array)
            .filter(|a| a.len() <= MAX_REPLAY)
            .ok_or_else(|| N64Error::BadParams("poll replay requires up to 1024 entries".into()))?;
        if !entries.is_empty() && self.input_baseline.is_some() {
            return Err(N64Error::BadState(
                "a scoped N64 input operation is active".into(),
            ));
        }
        let words = entries.iter().map(|entry| {
            let selector = required_num(entry,"selector")?;
            let word = required_num(entry,"controller_word")?;
            if selector != SELECTOR || word > u32::MAX as u64 || word & 0xc000 != 0 {
                return Err(N64Error::BadParams("expected selector 1 and a 32-bit N64 controller word with reserved buttons clear".into()));
            }
            Ok(word as u32)
        }).collect::<N64Result<VecDeque<_>>>()?;
        let mut h = history().lock().unwrap_or_else(|e| e.into_inner());
        h.queue(epoch, words)?;
        Ok(
            json!({"generation":generation,"clock_epoch":epoch,"after_sequence":cursor,
            "replay_id":h.replay_id,"queued":h.replay.len()}),
        )
    }
    pub(super) fn read_input_polls(&self, params: &Value) -> N64Result<Value> {
        self.require_connected()?;
        let after = optional_num(params, "after_sequence")?.unwrap_or(0);
        let limit = optional_num(params, "limit")?.unwrap_or(128);
        if !(1..=CAPACITY as u64).contains(&limit) {
            return Err(N64Error::BadParams(
                "poll trace limit must be 1..4096".into(),
            ));
        }
        let epoch = self.is_frozen_boundary().then(|| self.frozen_poll_epoch());
        let mut h = history().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(epoch) = epoch {
            h.check_epoch(epoch);
        }
        let (first, last, selected) = select(&h.ring, after, limit as usize)?;
        let (id, consumed, remaining, disposition) =
            (h.replay_id, h.consumed, h.replay.len(), h.disposition);
        drop(h);
        let entries = selected
            .iter()
            .map(|p| {
                json!({
            "sequence":p.sequence,"port":0,"controller_word":p.word,"bytes":p.word.to_le_bytes(),
            "selector":SELECTOR,"next_dispatch_ordinal":p.next_dispatch,"clock_epoch":p.epoch,"clock":{"domain":"mupen64plus.committed_count",
            "unit":"modeled_count_tick","valid":p.epoch!=0,"value":p.tick},
            "replayed":p.replay.is_some(),"replay_id":p.replay.map(|r| r.0),"replay_index":p.replay.map(|r| r.1),
            "rendered_frame":p.frame,"vi_count":p.vi})
            })
            .collect::<Vec<_>>();
        let next = entries
            .last()
            .and_then(|p| p["sequence"].as_u64())
            .unwrap_or(after);
        Ok(
            json!({"generation":self.launch_id,"domain":"port0_successful_controller_read_response",
            "clock_epoch":epoch,"replay_id":id,"replay_consumed":consumed,"replay_remaining":remaining,
            "replay_status":if disposition.is_empty() {"idle"} else {disposition},
            "encoding":"mupen64plus-controller-word-le","first_available":first,"last_sequence":last,
            "next_sequence":next,"dropped_before_cursor":first.saturating_sub(after.saturating_add(1)),"entries":entries}),
        )
    }
}

fn select(ring: &VecDeque<Poll>, after: u64, limit: usize) -> N64Result<(u64, u64, Vec<Poll>)> {
    let last = ring.back().map_or(0, |p| p.sequence);
    if after > last {
        return Err(N64Error::BadParams(
            "poll cursor is ahead of this generation".into(),
        ));
    }
    let first = ring.front().map_or(1, |p| p.sequence);
    Ok((
        first,
        last,
        ring.iter()
            .filter(|p| p.sequence > after)
            .take(limit)
            .cloned()
            .collect(),
    ))
}
#[cfg(test)]
#[path = "n64_adapter_poll_tests.rs"]
mod tests;

#[derive(Clone, Copy)]
struct DispatchProbe {
    dispatch: unsafe extern "C" fn(*mut u64, u32) -> c_int,
    clock: unsafe extern "C" fn(*mut u64) -> u64,
}
pub(super) struct CaptureProbe;
impl CaptureProbe {
    pub(super) fn arm(
        dispatch: unsafe extern "C" fn(*mut u64, u32) -> c_int,
        clock: unsafe extern "C" fn(*mut u64) -> u64,
    ) -> Self {
        let probe = DispatchProbe { dispatch, clock };
        history()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dispatch_probe = Some(probe);
        Self
    }
}
impl Drop for CaptureProbe {
    fn drop(&mut self) {
        history()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dispatch_probe = None;
    }
}
pub(super) fn capture_cursor() -> Option<u64> {
    history()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .dispatch_probe
        .map(|_| POLL_COUNT.load(Ordering::Acquire))
}
pub(super) fn capture_events(
    open: crate::live::dispatch_recording::Fence,
    close: crate::live::dispatch_recording::Fence,
    start: crate::live::dispatch_recording::ResponsePosition,
    end: crate::live::dispatch_recording::ResponsePosition,
) -> crate::live::dispatch_recording::Result<
    VecDeque<crate::live::dispatch_recording::DispatchSideEvent>,
> {
    let h = history().lock().unwrap_or_else(|e| e.into_inner());
    retained_events(&h.ring, open, close, start, end)
}
fn retained_events(
    ring: &VecDeque<Poll>,
    open: crate::live::dispatch_recording::Fence,
    close: crate::live::dispatch_recording::Fence,
    start: crate::live::dispatch_recording::ResponsePosition,
    end: crate::live::dispatch_recording::ResponsePosition,
) -> crate::live::dispatch_recording::Result<
    VecDeque<crate::live::dispatch_recording::DispatchSideEvent>,
> {
    use crate::live::dispatch_recording::{protocol, DispatchSideEvent as Event, Error, Fence};
    if start.epoch != open.epoch || end.epoch != close.epoch || end.tick < start.tick {
        return Err(protocol("Joybus fence clock or epoch differs"));
    }
    let (first, last) = (start.count, end.count);
    let fence = |position: Fence, sequence, tick, closing| Event {
        next_ordinal: position.ordinal,
        class: "n64_joybus_fence",
        domain: "mupen64plus.committed_count",
        tick,
        payload: json!({"sequence":sequence,"epoch":position.epoch,"next_dispatch_ordinal":position.ordinal,"closing":closing}),
    };
    let mut events = VecDeque::from([fence(open, first, start.tick, false)]);
    let mut sequence = first;
    for p in ring
        .iter()
        .filter(|p| p.sequence > first && p.sequence <= last)
    {
        if sequence.checked_add(1) != Some(p.sequence) {
            return Err(Error::Loss("port 0 response history overwritten".into()));
        }
        let next = p
            .next_dispatch
            .ok_or_else(|| protocol("port 0 response lacks native CPU coordinate"))?;
        if p.epoch != open.epoch
            || !(open.ordinal..=close.ordinal).contains(&next)
            || !(start.tick..=end.tick).contains(&p.tick)
        {
            return Err(protocol(
                "port 0 response outside R4300 epoch or dispatch interval",
            ));
        }
        let (id, index) = p.replay.unwrap_or((0, 0));
        events.push_back(Event{next_ordinal:next,class:"n64_joybus_response",domain:"mupen64plus.committed_count",tick:p.tick,
             payload:json!({"sequence":p.sequence,"epoch":p.epoch,"next_dispatch_ordinal":next,"controller_word":p.word,
                            "replayed":p.replay.is_some(),"replay_id":id,"replay_index":index})});
        sequence = p.sequence;
    }
    if sequence != last {
        return Err(Error::Loss("port 0 response history incomplete".into()));
    }
    events.push_back(fence(close, last, end.tick, true));
    Ok(events)
}
