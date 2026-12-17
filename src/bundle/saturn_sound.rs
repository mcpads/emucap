//! The MC68000's native dispatch, power latches and clock at each VDP field.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::{RecordingOrigin, RecordingRequest, RuntimeIdentity};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) const OP: &str = "saturn_sound_m68k_instruction";
pub(crate) const FENCE: &str = "saturn_sound_m68k_instruction_fence";

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    req: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let has = |id| req.event_classes.iter().any(|c| c.id == id);
    if !has(OP) && !has(FENCE) {
        return Ok(());
    }
    ensure!(
        runtime.system == "saturn"
            && runtime.adapter_id == "mednafen"
            && origin == RecordingOrigin::NextFrameBoundary,
        "sound 68000 requires a Saturn native field park"
    );
    ensure!(
        req.event_classes.len() == 4
            && ["frame_boundary", OP, FENCE, "frame_completed"]
                .into_iter()
                .all(has),
        "select the complete Saturn sound CPU field profile"
    );
    ensure!(
        req.event_filters.is_empty()
            && req.event_arming.is_empty()
            && req.save_start.is_none()
            && req.initial_state.is_none()
            && req.input_movie.is_none()
            && req.poll_replay.is_none()
            && req.start_on.is_none()
            && req.stop_on.is_none()
            && req.warmup_frames == 0,
        "sound CPU requires whole neutral fields"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Power {
    pub enabled: bool,
    pub stopped: bool,
    pub reset_pending: bool,
    pub enables: u64,
    pub disables: u64,
    pub resets: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Position {
    pub ordinal: u64,
    pub tick: u64,
    pub epoch: u64,
    #[serde(flatten)]
    pub power: Power,
}
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Interval {
    pub start: Position,
    pub end: Position,
}

#[derive(Default, PartialEq)]
enum Phase {
    #[default]
    Boundary,
    Opening,
    Dispatch,
    Completion,
}

#[derive(Default)]
pub(super) struct Fields {
    phase: Phase,
    frame: u64,
    start: Option<Position>,
    open: Option<Position>,
    pub previous: Option<Position>,
}
impl Fields {
    pub fn new(first_frame: u64, previous: Option<Position>) -> Self {
        Self {
            frame: first_frame,
            previous,
            ..Default::default()
        }
    }

    pub fn observe(
        &mut self,
        e: &EventEnvelope,
        next: u64,
        epoch: Option<u64>,
        hash: Option<&mut Sha256>,
    ) -> Result<()> {
        ensure!(self.frame == e.frame, "unexpected sound field number");
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(
                    self.phase == Phase::Boundary,
                    "missing sound field completion"
                );
                self.phase = Phase::Opening;
            }
            "frame_completed" => {
                ensure!(
                    self.phase == Phase::Completion,
                    "missing sound field closing fence"
                );
                self.phase = Phase::Boundary;
                self.frame = self.frame.checked_add(1).context("sound field overflow")?;
            }
            FENCE => {
                let closing = e.payload["closing"]
                    .as_bool()
                    .context("sound fence closing flag")?;
                let p = Position {
                    ordinal: number(e, "ordinal")?,
                    tick: e.clock.tick,
                    epoch: number(e, "epoch")?,
                    power: serde_json::from_value(e.payload.clone())?,
                };
                ensure!(p.epoch > 0, "invalid Saturn native generation zero");
                if let Some(active_epoch) = epoch {
                    ensure!(
                        active_epoch == p.epoch && p.ordinal == next,
                        "sound epoch or field ordinal mismatch"
                    );
                }
                if closing {
                    ensure!(
                        self.phase == Phase::Dispatch,
                        "unexpected sound closing fence"
                    );
                    let open = self.open.take().context("missing sound opening fence")?;
                    let ons = p
                        .power
                        .enables
                        .checked_sub(open.power.enables)
                        .context("sound enable count regressed")?;
                    let offs = p
                        .power
                        .disables
                        .checked_sub(open.power.disables)
                        .context("sound disable count regressed")?;
                    ensure!(
                        p.power.resets >= open.power.resets
                            && p.tick >= open.tick
                            && p.ordinal >= open.ordinal,
                        "sound reset counter, tick or ordinal regressed"
                    );
                    ensure!(
                        i128::from(ons) - i128::from(offs)
                            == i128::from(p.power.enabled) - i128::from(open.power.enabled),
                        "sound power transitions disagree with enable latch"
                    );
                    ensure!(
                        open.power.enabled || ons != 0 || p.ordinal == open.ordinal,
                        "disabled sound CPU dispatched"
                    );
                    self.previous = Some(p);
                    self.phase = Phase::Completion;
                } else {
                    ensure!(
                        self.phase == Phase::Opening && self.previous.is_none_or(|last| last == p),
                        "sound opening fence differs at seam"
                    );
                    self.start.get_or_insert(p);
                    self.open = Some(p);
                    self.phase = Phase::Dispatch;
                }
                if let Some(hash) = hash {
                    hash.update(b"saturn_sound_m68k_field_v1\0");
                    hash.update(e.frame.to_le_bytes());
                    hash.update(p.tick.to_le_bytes());
                    hash.update(p.ordinal.to_le_bytes());
                    hash.update([u8::from(closing)]);
                    hash.update(serde_json::to_vec(&p.power)?);
                }
            }
            OP => {
                ensure!(
                    self.phase == Phase::Dispatch,
                    "sound instruction outside its field fences"
                );
                let supervisor = number(e, "sr")? & 0x2000 != 0;
                ensure!(
                    number(e, "a7")? == number(e, if supervisor { "ssp" } else { "usp" })?,
                    "MC68000 active stack pointer differs"
                );
            }
            _ => anyhow::bail!("unexpected Saturn sound class"),
        }
        Ok(())
    }
    pub fn finish(&self, end: u64) -> Result<Interval> {
        ensure!(
            self.frame == end && self.phase == Phase::Boundary,
            "incomplete sound field interval"
        );
        Ok(Interval {
            start: self.start.context("missing sound opening")?,
            end: self.previous.context("missing sound closing")?,
        })
    }
}

#[cfg(test)]
#[path = "saturn_sound_tests.rs"]
mod tests;
