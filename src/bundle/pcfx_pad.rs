//! PC-FX port 0 gamepad responses at transfer completion and subsequent guest bus reads.
use super::{
    event::EventEnvelope,
    instruction_trace::number,
    pcfx_save_boundary as master,
    publish::VerifiedPublishedRecording,
    recording_manifest::{
        ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin,
        RecordingRequest, RuntimeIdentity,
    },
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(crate) const INPUT_HASH_DOMAIN: &[u8] = b"pcfx-pad-transfer-input-v1\0";
pub(crate) const EVENT: &str = "pcfx_pad_transfer";
pub(crate) const FENCE: &str = "pcfx_pad_fence";
const NORMAL: &str = "pcfx_instruction_fence";

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        master::CPU,
        if saved { master::FENCE } else { NORMAL },
        EVENT,
        FENCE,
    ]
}
pub(crate) fn profile(ids: &[EventClassIdentity], saved: bool) -> bool {
    ids.len() == 6
        && classes(saved)
            .iter()
            .all(|id| ids.iter().any(|c| c.id == *id))
}
pub(crate) fn word_valid(s: u32, w: u32) -> bool {
    s == 0 && w <= 0xfff
}
pub(crate) fn valid_input(plan: Option<&ControllerPollReplay>) -> bool {
    plan.is_none_or(|p| p.format == PollReplayFormat::PcfxPadTransferV1 && p.valid())
}

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    req: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let saved = origin == RecordingOrigin::ExternalSaveAlignment;
    if !req
        .event_classes
        .iter()
        .any(|c| matches!(c.id.as_str(), EVENT | FENCE))
        && !req
            .poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::PcfxPadTransferV1)
    {
        return Ok(());
    }
    ensure!(
        runtime.adapter_id == "mednafen"
            && runtime.system == "pcfx"
            && runtime.content.bytes > 0
            && runtime
                .content
                .sha256
                .as_deref()
                .is_some_and(|digest| super::publish::valid_hex_digest(digest, 32))
            && (saved || origin == RecordingOrigin::NextFrameBoundary)
            && profile(&req.event_classes, saved)
            && valid_input(req.poll_replay.as_ref())
            && req.input_movie.is_none()
            && req.initial_state.is_none()
            && req.warmup_frames == 0
            && req.event_arming.is_empty()
            && req.event_filters.is_empty()
            && req.start_on.is_none()
            && req.stop_on.is_none()
            && if saved {
                matches!(
                    req.save_start.as_ref().map(|s| &s.alignment),
                    Some(super::save_start::InstructionBoundary::Pcfx(_))
                )
            } else {
                req.save_start.is_none()
            },
        "PC-FX pad requires a complete unfiltered optical V810 interval"
    );
    Ok(())
}

pub(super) struct Profile {
    plan: Option<ControllerPollReplay>,
    saved: Option<(u64, bool)>,
}
pub(super) fn selected(bundle: &VerifiedPublishedRecording) -> Result<Option<Profile>> {
    let m = &bundle.manifest;
    validate_request(&m.runtime, &m.request, m.scope.origin)?;
    if !m.request.event_classes.iter().any(|c| c.id == EVENT) {
        return Ok(None);
    }
    let saved = if let Some(save) = &m.request.save_start {
        let b = crate::path_safety::read_bounded_regular_member(
            &bundle.bundle_path,
            super::publish_state::INITIAL_STATE_MEMBER,
            save.bytes,
        )?;
        let raw = master::native_save(&b)?;
        let f = super::mednafen_saved_fields::NativeFields::read(raw, &[b"INPUT"])?;
        let latch = f.field(b"INPUT", b"data_latch")?;
        let ready = f.field(b"INPUT", b"latched")?;
        ensure!(
            latch.len() == 8 && ready.len() == 2 && ready[0] <= 1,
            "invalid saved PC-FX pad latches"
        );
        let first = latch[..4].try_into()?;
        let word = if f.big_endian {
            u32::from_be_bytes(first)
        } else {
            u32::from_le_bytes(first)
        };
        Some((u64::from(word), ready[0] == 1))
    } else {
        None
    };
    Ok(Some(Profile {
        plan: m.request.poll_replay.clone(),
        saved,
    }))
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Position {
    pub epoch: u64,
    pub tick: u64,
    pub next_cpu_ordinal: u64,
    pub ordinal: u64,
    pub publications: u64,
    pub reads: u64,
    pub latch_word: u64,
    pub ready: bool,
}
impl Position {
    fn read(e: &EventEnvelope) -> Result<Self> {
        let n = |k| number(e, k);
        let p = Self {
            epoch: n("epoch")?,
            tick: e.clock.tick,
            next_cpu_ordinal: n("next_cpu_ordinal")?,
            ordinal: n("ordinal")?,
            publications: n("publications")?,
            reads: n("reads")?,
            latch_word: n("latch_word")?,
            ready: e.payload["ready"]
                .as_bool()
                .context("missing PC-FX ready bit")?,
        };
        ensure!(
            p.publications.checked_add(p.reads) == Some(p.ordinal)
                && p.latch_word <= u64::from(u32::MAX),
            "invalid PC-FX pad fence counters or latch"
        );
        Ok(p)
    }
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Interval {
    pub opening: Position,
    pub closing: Position,
    pub replayed: u64,
}
impl Interval {
    pub(super) fn start(self) -> Self {
        Self {
            closing: self.opening,
            replayed: 0,
            ..self
        }
    }
    pub(super) fn extend(&mut self, rhs: Self) -> Result<()> {
        ensure!(
            self.closing == rhs.opening,
            "PC-FX pad phase or native counters differ at campaign seam"
        );
        self.closing = rhs.closing;
        self.replayed = self
            .replayed
            .checked_add(rhs.replayed)
            .context("PC-FX replay count overflow")?;
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Observed {
    frame: Option<u64>,
    cpu: Option<(u64, u64, u64)>,
    opening: Option<Position>,
    current: Option<Position>,
    closing: Option<Position>,
    cpu_closed: bool,
    replayed: u64,
}
impl Observed {
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        profile: &Profile,
        stream: Option<&mut Sha256>,
    ) -> Result<()> {
        let n = |k| number(e, k);
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(
                    self.frame.replace(e.frame).is_none(),
                    "overlapping PC-FX fields"
                );
                return Ok(());
            }
            "frame_completed" => {
                ensure!(
                    self.frame.take() == Some(e.frame),
                    "PC-FX field completion mismatch"
                );
                return Ok(());
            }
            _ => ensure!(
                self.frame == Some(e.frame),
                "PC-FX event outside its declared field"
            ),
        }
        match e.class.as_str() {
            NORMAL | master::FENCE => {
                let clock = (n("epoch")?, e.clock.tick, n("ordinal")?);
                if e.payload["closing"] == true {
                    let c = self.closing.context("missing closing PC-FX pad fence")?;
                    ensure!(
                        !self.cpu_closed && (c.epoch, c.tick, c.next_cpu_ordinal) == clock,
                        "PC-FX pad closing CPU frontier differs"
                    );
                    self.cpu_closed = true;
                } else {
                    ensure!(
                        self.cpu.replace(clock).is_none(),
                        "duplicate PC-FX master opening fence"
                    );
                }
            }
            master::CPU => {
                let c = self
                    .current
                    .as_mut()
                    .context("PC-FX opcode outside the INTBACK fences")?;
                ensure!(
                    self.closing.is_none()
                        && c.epoch == n("epoch")?
                        && c.next_cpu_ordinal == n("ordinal")?,
                    "PC-FX opcode and INTBACK frontier differ"
                );
                c.next_cpu_ordinal = c
                    .next_cpu_ordinal
                    .checked_add(1)
                    .context("PC-FX CPU frontier overflow")?;
            }
            FENCE => {
                let p = Position::read(e)?;
                if e.payload["closing"] == true {
                    let c = self
                        .current
                        .as_mut()
                        .context("missing PC-FX opening INTBACK fence")?;
                    ensure!(p.tick >= c.tick, "PC-FX closing sample clock regressed");
                    c.tick = p.tick;
                    ensure!(
                        *c == p && self.closing.replace(p).is_none(),
                        "PC-FX closing latch or native counters differ"
                    );
                } else {
                    ensure!(
                        self.cpu == Some((p.epoch, p.tick, p.next_cpu_ordinal))
                            && self.opening.replace(p).is_none(),
                        "PC-FX pad opening CPU frontier differs"
                    );
                    if let Some(start) = profile.saved {
                        ensure!(
                            p.ordinal == 0 && (p.latch_word, p.ready) == start,
                            "PC-FX saved input phase or native origin differs"
                        )
                    }
                    self.current = Some(p);
                }
            }
            EVENT => {
                let c = self
                    .current
                    .as_mut()
                    .context("PC-FX input before opening fence")?;
                ensure!(
                    self.closing.is_none()
                        && n("epoch")? == c.epoch
                        && n("index")? == c.ordinal
                        && n("next_cpu_ordinal")? == c.next_cpu_ordinal
                        && e.clock.tick >= c.tick,
                    "PC-FX pad sample has a different owner, index or clock"
                );
                c.tick = e.clock.tick;
                c.ordinal = c
                    .ordinal
                    .checked_add(1)
                    .context("PC-FX sample count overflow")?;
                let kind = n("kind")?;
                let width = n("width")?;
                let address = n("address")?;
                let native = n("native_word")?;
                let applied = n("applied_word")?;
                let supplied = n("supplied_word")?;
                let value = n("value")?;
                let replay = e.payload["replayed"]
                    .as_bool()
                    .context("missing PC-FX replay bit")?;
                ensure!(
                    e.payload["ready_before"].as_bool() == Some(c.ready),
                    "PC-FX ready bit changed outside the native port"
                );
                match kind {
                    0 => {
                        ensure!(
                            width == 0 && address == 0 && value == 0 && native >> 28 == 15,
                            "invalid PC-FX port 0 gamepad transfer"
                        );
                        if let Some(plan) = &profile.plan {
                            let entry = plan
                                .entries
                                .get(self.replayed as usize)
                                .context("unplanned PC-FX transfer")?;
                            ensure!(
                                replay
                                    && entry.selector == 0
                                    && supplied == u64::from(entry.controller_word)
                                    && applied == (native & !0xfff) | supplied,
                                "incorrect PC-FX response or protected mode bits"
                            );
                            self.replayed += 1;
                        } else {
                            ensure!(
                                !replay && supplied == 0 && applied == native,
                                "undeclared PC-FX input"
                            );
                        }
                        c.ready = true;
                        c.latch_word = applied;
                        c.publications += 1;
                    }
                    1 => {
                        ensure!(
                            matches!(width, 1 | 2)
                                && address < 128
                                && address & 0x42 != 0
                                && (width == 1 || address & 1 == 0)
                                && native == c.latch_word
                                && applied == native
                                && !replay
                                && supplied == 0,
                            "PC-FX guest read differs from its published or inherited latch"
                        );
                        let half = (native >> ((address & 2) * 8)) & 0xffff;
                        let expected = if width == 1 {
                            (half >> ((address & 1) * 8)) & 255
                        } else {
                            half
                        };
                        ensure!(
                            expected == value,
                            "PC-FX guest data lane differs from the returned bus value"
                        );
                        if address & 2 == 0 {
                            c.ready = false;
                        }
                        c.reads += 1;
                    }
                    _ => anyhow::bail!("unknown PC-FX input edge"),
                }
                if let Some(hash) = stream {
                    hash_event(e, hash)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub(super) fn result(&self, p: &Profile) -> Result<Interval> {
        ensure!(
            self.cpu_closed
                && self.frame.is_none()
                && p.plan
                    .as_ref()
                    .is_none_or(|plan| self.replayed == plan.entries.len() as u64),
            "incomplete PC-FX pad fences or replay"
        );
        Ok(Interval {
            opening: self.opening.context("no PC-FX opening fence")?,
            closing: self.closing.context("no PC-FX closing fence")?,
            replayed: self.replayed,
        })
    }
}

pub(super) fn hash_event(event: &EventEnvelope, hash: &mut Sha256) -> Result<()> {
    hash.update(b"pcfx-pad-transfer-v1\0");
    hash.update(event.frame.to_le_bytes());
    hash.update(event.clock.tick.to_le_bytes());
    for field in [
        "next_cpu_ordinal",
        "index",
        "kind",
        "width",
        "address",
        "native_word",
        "applied_word",
        "supplied_word",
        "value",
    ] {
        hash.update(number(event, field)?.to_le_bytes());
    }
    for field in ["replayed", "ready_before"] {
        let bit = event.payload[field]
            .as_bool()
            .context("missing PC-FX transfer flag")?;
        hash.update([u8::from(bit)]);
    }
    Ok(())
}

#[cfg(test)]
#[path = "pcfx_pad_tests.rs"]
mod tests;
