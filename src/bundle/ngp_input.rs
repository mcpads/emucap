//! NGP frame publication to writable input RAM and TLCS-900/H data operands that cover it.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::publish::VerifiedPublishedRecording;
use super::recording_manifest::{RecordingOrigin, RecordingRequest, RuntimeIdentity};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(super) const CPU: &str = "ngp_cpu_instruction";
const CPU_FENCE: &str = "ngp_instruction_fence";
const SHADOW: &str = "ngp_input_shadow";
const FENCE: &str = "ngp_input_shadow_fence";
const ADDRESS: u32 = 0x6f82;

pub(crate) fn saved_profile(classes: &[super::recording_manifest::EventClassIdentity]) -> bool {
    classes.len() == 6
        && [
            CPU,
            super::ngp_saved_state::FENCE,
            SHADOW,
            FENCE,
            "frame_boundary",
            "frame_completed",
        ]
        .iter()
        .all(|id| classes.iter().any(|c| c.id == *id))
}

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    req: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    if super::ngp_port::selected(runtime, req, origin)? {
        return Ok(());
    }
    let has = |id| req.event_classes.iter().any(|c| c.id == id);
    if !has(SHADOW) && !has(FENCE) && !has(super::ngp_saved_state::FENCE) {
        return Ok(());
    }
    ensure!(
        runtime.system == "ngp"
            && runtime.adapter_id == "mednafen"
            && (if origin == RecordingOrigin::ExternalSaveAlignment {
                saved_profile(&req.event_classes) && req.input_movie.is_some() &&
                matches!(req.save_start.as_ref().map(|s|&s.alignment),Some(super::save_start::InstructionBoundary::Tlcs(_)))
            } else {
                matches!(origin, RecordingOrigin::ResetRelease | RecordingOrigin::NextFrameBoundary)
                && req.save_start.is_none() && req.event_classes.len()==6 &&
                [CPU,CPU_FENCE,SHADOW,FENCE,"frame_boundary","frame_completed"].into_iter().all(has)
            })
            && req.warmup_frames == 0
            && req.event_arming.is_empty()
            && req.event_filters.is_empty()
            && req.poll_replay.is_none()
            && req.start_on.is_none()
            && req.stop_on.is_none()
            && req.initial_state.is_none(),
        "NGP input requires unfiltered TLCS and shadow coverage from reset, a frame boundary or a declared save"
    );
    Ok(())
}

pub(super) struct Profile {
    movie: Option<Vec<u8>>,
    held_pad: Option<u8>,
}

pub(super) fn selected(bundle: &VerifiedPublishedRecording) -> Result<Option<Profile>> {
    let m = &bundle.manifest;
    validate_request(&m.runtime, &m.request, m.scope.origin)?;
    if !m.request.event_classes.iter().any(|c| c.id == SHADOW) {
        return Ok(None);
    }
    let movie = super::publish_movie::validate_input_movie_member(&bundle.bundle_path, &m.request)?
        .map(|movie| {
            movie
                .frames
                .iter()
                .map(|frame| {
                    let mut mask = 0;
                    for button in &frame.buttons {
                        mask |= 1
                            << match button.as_str() {
                                "up" => 0,
                                "down" => 1,
                                "left" => 2,
                                "right" => 3,
                                "a" => 4,
                                "b" => 5,
                                "option" | "start" | "enter" | "return" => 6,
                                _ => bail!("unknown NGP movie button {button}"),
                            };
                    }
                    Ok(mask)
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    let mut held_pad = None;
    if let Some(super::save_start::InstructionBoundary::Tlcs(a)) =
        m.request.save_start.as_ref().map(|s| &s.alignment)
    {
        ensure!(
            movie.as_ref().and_then(|v| v.first()) == Some(&a.pad),
            "first NGP movie row differs from declared pad"
        );
        if a.source_phase == "cpu" {
            held_pad = Some(a.pad);
        }
    }
    Ok(Some(Profile { movie, held_pad }))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
pub struct Position {
    pub epoch: u64,
    pub tick: u64,
    pub next_cpu_ordinal: u64,
    pub samples: u64,
    pub reads: u64,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
pub struct Interval {
    pub opening: Position,
    pub closing: Position,
    pub reads_differing_from_sample: u64,
}
impl Interval {
    pub(super) fn start(self) -> Self {
        Self {
            closing: self.opening,
            reads_differing_from_sample: 0,
            ..self
        }
    }
    pub(super) fn extend(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.closing == other.opening,
            "NGP input native counters differ at campaign seam"
        );
        self.closing = other.closing;
        self.reads_differing_from_sample += other.reads_differing_from_sample;
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Observed {
    opening: Option<Position>,
    closing: Option<Position>,
    cpu_fence: Option<(u64, u64, u64)>,
    closed_cpu: bool,
    next: u64,
    samples: u64,
    reads: u64,
    differing: u64,
    frame: Option<u64>,
    sample: Option<(u8, u64)>,
    owner: Option<(u32, u8, u64)>,
    digest: Sha256,
}
impl Observed {
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        start: u64,
        profile: &Profile,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        let n = |k| number(e, k);
        let flag = |k: &str| e.payload[k].as_bool().context("missing NGP boolean field");
        let tick = e.clock.tick;
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(
                    self.frame.replace(e.frame).is_none() && self.closing.is_none(),
                    "unexpected NGP frame boundary"
                );
                self.sample = None;
                self.owner = None;
            }
            "frame_completed" => {
                ensure!(
                    self.frame.take() == Some(e.frame)
                        && self.sample.is_some()
                        && self.owner.is_some(),
                    "incomplete NGP frame"
                );
            }
            CPU_FENCE | super::ngp_saved_state::FENCE => {
                let cursor = (n("epoch")?, tick, n("ordinal")?);
                if flag("closing")? {
                    let end = self.closing.context("missing NGP closing input fence")?;
                    ensure!(
                        !self.closed_cpu && cursor == (end.epoch, end.tick, end.next_cpu_ordinal),
                        "NGP closing CPU fence differs"
                    );
                    self.closed_cpu = true;
                } else {
                    ensure!(
                        self.cpu_fence.replace(cursor).is_none() && self.frame == Some(start),
                        "duplicate or misplaced NGP opening CPU fence"
                    );
                }
            }
            FENCE => {
                let p = Position {
                    epoch: n("epoch")?,
                    tick,
                    next_cpu_ordinal: n("next_cpu_ordinal")?,
                    samples: n("samples")?,
                    reads: n("reads")?,
                };
                ensure!(
                    e.payload["native_sha256"].as_str()
                        == Some(&hex::encode(self.digest.clone().finalize())),
                    "NGP native input digest differs"
                );
                if flag("closing")? {
                    let open = self.opening.context("missing NGP opening input fence")?;
                    ensure!(
                        self.closing.replace(p).is_none()
                            && self.frame == Some(e.frame)
                            && self.owner.is_some()
                            && (p.epoch, p.next_cpu_ordinal, p.samples, p.reads)
                                == (open.epoch, self.next, self.samples, self.reads),
                        "NGP closing input counters differ"
                    );
                } else {
                    ensure!(
                        self.opening.replace(p).is_none()
                            && self.cpu_fence == Some((p.epoch, tick, p.next_cpu_ordinal))
                            && self.frame == Some(e.frame),
                        "NGP opening input and CPU fences differ"
                    );
                    if let Some(pad) = profile.held_pad {
                        self.sample = Some((pad, tick));
                    }
                    self.next = p.next_cpu_ordinal;
                    self.samples = p.samples;
                    self.reads = p.reads;
                }
            }
            CPU | SHADOW => {
                let open = self
                    .opening
                    .context("missing NGP input fence before data")?;
                ensure!(
                    self.closing.is_none()
                        && self.frame == Some(e.frame)
                        && open.epoch == n("epoch")?,
                    "NGP event outside CPU interval"
                );
                let pc = u32::try_from(n("pc")?)?;
                let opcode = u8::try_from(n("opcode")?)?;
                if e.class == CPU {
                    let (_, sample_tick) =
                        self.sample.context("NGP opcode before input publication")?;
                    ensure!(
                        n("ordinal")? == self.next && (self.owner.is_some() || sample_tick == tick),
                        "NGP dispatch or frame sample clock differs"
                    );
                    self.next = self.next.checked_add(1).context("NGP dispatch overflow")?;
                    self.owner = Some((pc, opcode, tick));
                    return Ok(());
                }
                let sample = flag("frame_sample")?;
                let address = u32::try_from(n("address")?)?;
                let width = u8::try_from(n("width")?)?;
                let value = u32::try_from(n("value")?)?;
                ensure!(
                    (n("next_cpu_ordinal")?, n("samples")?, n("reads")?)
                        == (self.next, self.samples, self.reads),
                    "NGP input counters differ"
                );
                let mut row = Vec::with_capacity(47);
                for v in [self.next, tick, self.samples, self.reads] {
                    row.extend(v.to_le_bytes());
                }
                row.push(u8::from(sample));
                row.extend(address.to_le_bytes());
                row.push(width);
                row.extend(value.to_le_bytes());
                row.extend(pc.to_le_bytes());
                row.push(opcode);
                self.digest.update(&row);
                if let Some(hash) = guest {
                    hash.update(b"ngp-input\0");
                    hash.update(row);
                }
                if sample {
                    let byte = u8::try_from(value)?;
                    ensure!(
                        (address, width, pc, opcode) == (ADDRESS, 1, 0, 0)
                            && self.sample.replace((byte, tick)).is_none()
                            && self.owner.is_none()
                            && (e.frame != start || tick == open.tick),
                        "invalid NGP frame publication"
                    );
                    if let Some(movie) = &profile.movie {
                        let offset = e
                            .frame
                            .checked_sub(start)
                            .context("NGP movie frame precedes recording")?;
                        ensure!(
                            movie.get(usize::try_from(offset)?) == Some(&byte),
                            "NGP publication differs from movie"
                        );
                    }
                    self.samples = self.samples.checked_add(1).context("NGP sample overflow")?;
                } else {
                    let (byte, _) = self.sample.context("NGP read before frame publication")?;
                    let lane = ADDRESS
                        .checked_sub(address)
                        .context("NGP operand misses input RAM")?;
                    ensure!(
                        self.owner == Some((pc, opcode, tick))
                            && matches!(width, 1 | 2 | 4)
                            && lane < u32::from(width)
                            && (width == 4 || value < 1 << (8 * width)),
                        "NGP data operand or owning instruction differs"
                    );
                    self.differing += u64::from((value >> (lane * 8)) as u8 != byte);
                    self.reads = self.reads.checked_add(1).context("NGP read overflow")?;
                }
            }
            id => bail!("unexpected NGP input event {id}"),
        }
        Ok(())
    }
    pub(super) fn result(&self, origin: RecordingOrigin) -> Result<Interval> {
        let opening = self.opening.context("missing NGP opening fence")?;
        let closing = self.closing.context("missing NGP closing fence")?;
        ensure!(
            self.closed_cpu
                && self.frame.is_none()
                && (origin != RecordingOrigin::ResetRelease
                    || (
                        opening.tick,
                        opening.next_cpu_ordinal,
                        opening.samples,
                        opening.reads
                    ) == (0, 0, 0, 0)),
            "incomplete NGP input interval or invalid reset origin"
        );
        Ok(Interval {
            opening,
            closing,
            reads_differing_from_sample: self.differing,
        })
    }
}
