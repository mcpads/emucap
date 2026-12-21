//! Port A digital INTBACK samples and the SMPC result written after four nibbles.
use super::{
    event::EventEnvelope,
    instruction_trace::number,
    publish::VerifiedPublishedRecording,
    recording_manifest::{
        ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin,
        RecordingRequest, RuntimeIdentity,
    },
    saturn_save_boundary as master,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(crate) const EVENT: &str = "saturn_smpc_pad_event";
pub(crate) const FENCE: &str = "saturn_smpc_pad_fence";
const NORMAL: &str = "saturn_master_instruction_fence";
const SELECTORS: [u64; 4] = [3, 1, 2, 0];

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
    s < 4 && w < 16 && (s != 3 || w & 7 == 4) && (s != 1 || (w & 3 != 0 && w & 12 != 0))
}
pub(crate) fn valid_input(plan: Option<&ControllerPollReplay>) -> bool {
    plan.is_none_or(|p| p.format == PollReplayFormat::SaturnIntbackV1 && p.valid())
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
            .is_some_and(|p| p.format == PollReplayFormat::SaturnIntbackV1)
    {
        return Ok(());
    }
    ensure!(
        runtime.adapter_id == "mednafen"
            && runtime.system == "saturn"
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
                    Some(super::save_start::InstructionBoundary::Saturn(_))
                )
            } else {
                req.save_start.is_none()
            },
        "Saturn INTBACK requires a complete unfiltered optical master interval"
    );
    Ok(())
}

pub(super) struct Profile {
    plan: Option<ControllerPollReplay>,
    saved: Option<(u64, u64)>,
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
        let f = super::mednafen_saved_fields::NativeFields::read(&b, &[b"EMUCAP-SSPAD0", b"SMPC"])?;
        let section = b"EMUCAP-SSPAD0";
        let stage = f.scalar(section, b"PadStage", 1)?;
        let packed = f.scalar(section, b"PadPacked", 2)?;
        ensure!(
            valid_partial(stage, packed),
            "invalid saved Saturn INTBACK phase"
        );
        if stage > 0 {
            let work = f.field(b"SMPC", b"JRS.work")?;
            ensure!(
                work.len() == 8
                    && (0..stage as usize)
                        .all(|i| (work[i] & 15) as u64 == ((packed >> (i * 4)) & 15)),
                "saved Saturn INTBACK phase differs from the SMPC input buffer"
            );
        }
        Some((stage, packed))
    } else {
        None
    };
    Ok(Some(Profile {
        plan: m.request.poll_replay.clone(),
        saved,
    }))
}
fn valid_partial(stage: u64, packed: u64) -> bool {
    stage <= 4
        && packed < (1u64 << (stage * 4))
        && (0..stage as usize)
            .all(|i| word_valid(SELECTORS[i] as u32, ((packed >> (4 * i)) & 15) as u32))
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Position {
    pub epoch: u64,
    pub tick: u64,
    pub next_cpu_ordinal: u64,
    pub ordinal: u64,
    pub samples: u64,
    pub reports: u64,
    pub aborts: u64,
    pub stage: u64,
    pub packed: u64,
}
impl Position {
    fn read(e: &EventEnvelope) -> Result<Self> {
        let n = |k| number(e, k);
        let p = Self {
            epoch: n("epoch")?,
            tick: e.clock.tick,
            next_cpu_ordinal: n("next_cpu_ordinal")?,
            ordinal: n("ordinal")?,
            samples: n("samples")?,
            reports: n("reports")?,
            aborts: n("aborts")?,
            stage: n("stage")?,
            packed: n("packed")?,
        };
        ensure!(
            p.samples
                .checked_add(p.reports)
                .and_then(|v| v.checked_add(p.aborts))
                == Some(p.ordinal)
                && valid_partial(p.stage, p.packed),
            "invalid Saturn INTBACK fence counters or sampled phase"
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
            "Saturn INTBACK phase or native counters differ at campaign seam"
        );
        self.closing = rhs.closing;
        self.replayed = self
            .replayed
            .checked_add(rhs.replayed)
            .context("Saturn replay count overflow")?;
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Observed {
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
            NORMAL | master::FENCE => {
                let clock = (n("epoch")?, e.clock.tick, n("ordinal")?);
                if e.payload["closing"] == true {
                    let c = self
                        .closing
                        .context("missing closing Saturn INTBACK fence")?;
                    ensure!(
                        !self.cpu_closed && (c.epoch, c.tick, c.next_cpu_ordinal) == clock,
                        "Saturn INTBACK closing CPU frontier differs"
                    );
                    self.cpu_closed = true;
                } else {
                    ensure!(
                        self.cpu.replace(clock).is_none(),
                        "duplicate Saturn master opening fence"
                    );
                }
            }
            master::CPU => {
                let c = self
                    .current
                    .as_mut()
                    .context("Saturn opcode outside the INTBACK fences")?;
                ensure!(
                    self.closing.is_none()
                        && c.epoch == n("epoch")?
                        && c.next_cpu_ordinal == n("ordinal")?,
                    "Saturn opcode and INTBACK frontier differ"
                );
                c.next_cpu_ordinal = c
                    .next_cpu_ordinal
                    .checked_add(1)
                    .context("Saturn CPU frontier overflow")?;
            }
            FENCE => {
                let p = Position::read(e)?;
                if e.payload["closing"] == true {
                    let c = self
                        .current
                        .as_mut()
                        .context("missing Saturn opening INTBACK fence")?;
                    ensure!(p.tick >= c.tick, "Saturn closing sample clock regressed");
                    c.tick = p.tick;
                    ensure!(
                        *c == p && self.closing.replace(p).is_none(),
                        "Saturn closing sampled phase or native counters differ"
                    );
                } else {
                    ensure!(
                        self.cpu == Some((p.epoch, p.tick, p.next_cpu_ordinal))
                            && self.opening.replace(p).is_none(),
                        "Saturn INTBACK opening CPU frontier differs"
                    );
                    if let Some(start) = profile.saved {
                        ensure!(
                            p.ordinal == 0 && (p.stage, p.packed) == start,
                            "Saturn saved input phase or native origin differs"
                        )
                    }
                    self.current = Some(p);
                }
            }
            EVENT => {
                let c = self
                    .current
                    .as_mut()
                    .context("Saturn input before opening fence")?;
                ensure!(
                    self.closing.is_none()
                        && n("epoch")? == c.epoch
                        && n("index")? == c.ordinal
                        && n("next_cpu_ordinal")? == c.next_cpu_ordinal
                        && e.clock.tick >= c.tick,
                    "Saturn INTBACK sample has a different owner, index or clock"
                );
                c.tick = e.clock.tick;
                c.ordinal = c
                    .ordinal
                    .checked_add(1)
                    .context("Saturn sample count overflow")?;
                let kind = n("kind")?;
                let sel = n("selector")?;
                let b = n("native_bus")?;
                let a = n("applied_bus")?;
                let w = n("supplied_word")?;
                let rep = e.payload["replayed"]
                    .as_bool()
                    .context("missing replay flag")?;
                if kind == 0 {
                    ensure!(
                        SELECTORS.get(c.stage as usize) == Some(&sel)
                            && b < 128
                            && b >> 5 == sel
                            && b & 16 != 0
                            && (a & !15) == (b & !15)
                            && word_valid(sel as u32, (b & 15) as u32)
                            && n("report_high")? == 0
                            && n("report_low")? == 0
                            && n("last_oreg")? == 0,
                        "invalid Saturn INTBACK physical selector, phase or native bus"
                    );
                    if let Some(plan) = &profile.plan {
                        let entry = plan
                            .entries
                            .get(self.replayed as usize)
                            .context("excess Saturn INTBACK samples")?;
                        ensure!(
                            rep && sel == u64::from(entry.selector)
                                && w == u64::from(entry.controller_word)
                                && a == (b & !15) | w,
                            "Saturn applied bus differs from requested replay"
                        );
                        self.replayed += 1;
                    } else {
                        ensure!(!rep && w == 0 && a == b, "unplanned Saturn INTBACK replay");
                    }
                    c.packed |= (a & 15) << (4 * c.stage);
                    c.stage += 1;
                    c.samples += 1;
                } else {
                    ensure!(
                        sel == 0 && b == 0 && a == 0 && w == 0 && !rep,
                        "non-sampling Saturn event contains controller data"
                    );
                    match kind {
                        1 => {
                            let nib = |i: u32| (c.packed >> (4 * i)) & 15u64;
                            // Port A is processed first after OWP resets to zero. F1 02 occupies
                            // OREG[0..2], then the two digital data bytes occupy OREG[2] and [3].
                            let high = (nib(1) << 4) | nib(2);
                            let low = (nib(3) << 4) | nib(0) | 7;
                            ensure!(
                                c.stage == 4 && n("last_oreg")? == 3
                                    && n("report_high")? == high && n("report_low")? == low,
                                "Saturn published OREG bytes differ from the four native pad samples"
                            );
                            c.reports += 1;
                        }
                        2 => {
                            ensure!(
                                c.stage > 0
                                    && n("report_high")? == 0
                                    && n("report_low")? == 0
                                    && n("last_oreg")? == 0,
                                "invalid Saturn INTBACK abort"
                            );
                            c.aborts += 1;
                        }
                        _ => anyhow::bail!("unknown Saturn INTBACK event kind"),
                    }
                    c.stage = 0;
                    c.packed = 0;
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
                && p.plan
                    .as_ref()
                    .is_none_or(|plan| self.replayed == plan.entries.len() as u64),
            "incomplete Saturn INTBACK fences or replay"
        );
        Ok(Interval {
            opening: self.opening.context("no Saturn opening fence")?,
            closing: self.closing.context("no Saturn closing fence")?,
            replayed: self.replayed,
        })
    }
}

pub(super) fn hash_event(event: &EventEnvelope, hash: &mut Sha256) -> Result<()> {
    hash.update(b"saturn-intback-v1\0");
    hash.update(event.clock.tick.to_le_bytes());
    for field in [
        "next_cpu_ordinal",
        "index",
        "kind",
        "selector",
        "native_bus",
        "applied_bus",
        "supplied_word",
    ] {
        hash.update(number(event, field)?.to_le_bytes());
    }
    let replayed = event.payload["replayed"]
        .as_bool()
        .context("missing Saturn replay flag")?;
    hash.update(u64::from(replayed).to_le_bytes());
    for field in ["report_high", "report_low", "last_oreg"] {
        hash.update(number(event, field)?.to_le_bytes());
    }
    Ok(())
}

#[cfg(test)]
#[path = "saturn_pad_tests.rs"]
mod tests;
