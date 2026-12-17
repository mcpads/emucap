//! Native TLCS data operands whose little-endian bus range reaches the controller register.
use super::{
    event::EventEnvelope,
    instruction_trace::number,
    ngp_saved_state,
    recording_manifest::{
        ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin,
        RecordingRequest, RuntimeIdentity,
    },
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(crate) const READ: &str = "ngp_controller_port_read";
pub(crate) const FENCE: &str = "ngp_controller_port_fence";
const CPU: &str = "ngp_cpu_instruction";
const FRAME: &str = "ngp_instruction_fence";
pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    [
        "frame_boundary",
        "frame_completed",
        CPU,
        if saved { ngp_saved_state::FENCE } else { FRAME },
        READ,
        FENCE,
    ]
}
pub(crate) fn profile(ids: &[EventClassIdentity], saved: bool) -> bool {
    ids.len() == 6
        && classes(saved)
            .iter()
            .all(|name| ids.iter().any(|c| c.id == *name))
}
pub(crate) fn valid_plan(plan: Option<&ControllerPollReplay>) -> bool {
    plan.is_none_or(|p| p.format == PollReplayFormat::NgpControllerPortV1 && p.valid())
}
pub(crate) fn selected(
    runtime: &RuntimeIdentity,
    r: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<bool> {
    if !r
        .event_classes
        .iter()
        .any(|c| c.id == READ || c.id == FENCE)
        && !r
            .poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::NgpControllerPortV1)
    {
        return Ok(false);
    }
    let saved = origin == RecordingOrigin::ExternalSaveAlignment;
    ensure!(
        runtime.system == "ngp"
            && runtime.adapter_id == "mednafen"
            && profile(&r.event_classes, saved)
            && (saved || origin == RecordingOrigin::NextFrameBoundary)
            && (saved
                == matches!(
                    r.save_start.as_ref().map(|s| &s.alignment),
                    Some(super::save_start::InstructionBoundary::Tlcs(_))
                ))
            && r.warmup_frames == 0
            && r.initial_state.is_none()
            && r.start_on.is_none()
            && r.stop_on.is_none()
            && r.event_filters.is_empty()
            && r.event_arming.is_empty()
            && r.input_movie.is_none()
            && valid_plan(r.poll_replay.as_ref()),
        "NGP direct reads require an unfiltered TLCS frame or saved origin and a valid direct-port input plan"
    );
    Ok(true)
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Position {
    pub epoch: u64,
    pub tick: u64,
    pub ordinal: u64,
    pub next_cpu_ordinal: u64,
    #[serde(serialize_with = "serialize_digest")]
    pub native_sha256: [u8; 32],
}
fn serialize_digest<S: serde::Serializer>(d: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&hex::encode(d))
}
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Interval {
    pub opening: Position,
    pub closing: Position,
    pub replayed_reads: u64,
}
impl Interval {
    pub(super) fn start(self) -> Self {
        Self {
            closing: self.opening,
            replayed_reads: 0,
            ..self
        }
    }
    pub(super) fn extend(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.closing == other.opening,
            "NGP direct read counters or hash differ at campaign seam"
        );
        self.closing = other.closing;
        self.replayed_reads = self
            .replayed_reads
            .checked_add(other.replayed_reads)
            .context("NGP read count overflow")?;
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Observed {
    first: Option<Position>,
    last: Option<Position>,
    cpu_open: Option<(u64, u64, u64)>,
    cpu_closed: bool,
    owner: Option<(u64, u64, u64, u64)>,
    frame: Option<u64>,
    cursor: u64,
    chain: [u8; 32],
    consumed: usize,
}
impl Observed {
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        plan: Option<&ControllerPollReplay>,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        let n = |key| number(e, key);
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(
                    self.frame.replace(e.frame).is_none() && self.last.is_none(),
                    "NGP direct frame repeated"
                );
                self.owner = None;
            }
            "frame_completed" => {
                ensure!(
                    self.frame.take() == Some(e.frame),
                    "NGP direct frame mismatch"
                );
            }
            FRAME | ngp_saved_state::FENCE => {
                let pos = (n("epoch")?, e.clock.tick, n("ordinal")?);
                if e.payload["closing"]
                    .as_bool()
                    .context("NGP CPU fence lacks direction")?
                {
                    let end = self.last.context("missing NGP direct closing fence")?;
                    ensure!(
                        !self.cpu_closed && pos == (end.epoch, end.tick, end.next_cpu_ordinal),
                        "NGP direct closing CPU counter differs"
                    );
                    self.cpu_closed = true;
                } else {
                    ensure!(
                        self.cpu_open.replace(pos).is_none(),
                        "duplicate NGP CPU opening"
                    );
                }
            }
            FENCE => {
                let epoch = n("epoch")?;
                let tick = e.clock.tick;
                ensure!(
                    e.clock.domain == "ngp.scheduler_tick" && self.frame == Some(e.frame),
                    "NGP direct fence outside TLCS field"
                );
                let digest = hex::decode(
                    e.payload["native_sha256"]
                        .as_str()
                        .context("missing NGP port hash")?,
                )?;
                let pos = Position {
                    epoch,
                    tick,
                    ordinal: n("ordinal")?,
                    next_cpu_ordinal: n("next_cpu_ordinal")?,
                    native_sha256: digest.try_into().ok().context("invalid NGP port hash")?,
                };
                if e.payload["closing"]
                    .as_bool()
                    .context("NGP port fence lacks direction")?
                {
                    ensure!(
                        self.first.is_some_and(|f| f.epoch == epoch)
                            && self.last.replace(pos).is_none()
                            && self.chain == pos.native_sha256
                            && self.cursor == pos.ordinal,
                        "NGP direct count or native hash differs at closing fence"
                    );
                } else {
                    ensure!(
                        self.cpu_open == Some((epoch, tick, pos.next_cpu_ordinal))
                            && self.first.replace(pos).is_none(),
                        "NGP port opening differs from CPU fence"
                    );
                    self.cursor = pos.ordinal;
                    self.chain = pos.native_sha256;
                }
            }
            CPU => {
                ensure!(
                    self.first.is_some() && self.last.is_none() && self.frame == Some(e.frame),
                    "NGP direct CPU row outside opening"
                );
                self.owner = Some((n("ordinal")?, n("pc")?, n("opcode")?, e.clock.tick));
            }
            READ => {
                let ordinal = n("ordinal")?;
                let owner = n("owner_ordinal")?;
                let pc = u32::try_from(n("pc")?)?;
                let address = u32::try_from(n("operand_address")?)?;
                let opcode = u8::try_from(n("opcode")?)?;
                let width = u8::try_from(n("width")?)?;
                let native = u8::try_from(n("native_word")?)?;
                let applied = u8::try_from(n("controller_word")?)?;
                let replay = e.payload["replayed"]
                    .as_bool()
                    .context("missing NGP replay flag")?;
                ensure!(
                    self.first
                        .is_some_and(|f| Some(f.epoch) == e.payload["epoch"].as_u64())
                        && self.last.is_none()
                        && self.frame == Some(e.frame)
                        && e.clock.domain == "ngp.scheduler_tick"
                        && self.cursor == ordinal
                        && self.owner == Some((owner, pc.into(), opcode.into(), e.clock.tick))
                        && address <= 0xffffff
                        && matches!(width, 1 | 2 | 4)
                        && ((0xb0u32.wrapping_sub(address)) & 0xffffff) < width.into()
                        && native <= 127
                        && applied <= 127
                        && replay == plan.is_some(),
                    "invalid NGP direct port range, owner, clock or sequence"
                );
                if let Some(p) = plan {
                    ensure!(
                        p.entries.get(self.consumed).is_some_and(
                            |r| r.selector == 0xb0 && r.controller_word == u32::from(applied)
                        ),
                        "NGP direct read differs from replay plan"
                    );
                    self.consumed += 1;
                } else {
                    ensure!(
                        native == applied,
                        "NGP direct observation changed guest word"
                    );
                }
                let mut data = Vec::with_capacity(37);
                data.extend(ordinal.to_le_bytes());
                data.extend(owner.to_le_bytes());
                data.extend(e.clock.tick.to_le_bytes());
                data.extend(pc.to_le_bytes());
                data.extend(address.to_le_bytes());
                data.extend([opcode, width, native, applied, u8::from(replay)]);
                self.chain = Sha256::new()
                    .chain_update(self.chain)
                    .chain_update(&data)
                    .finalize()
                    .into();
                self.cursor = self
                    .cursor
                    .checked_add(1)
                    .context("NGP port sequence overflow")?;
                if let Some(hash) = guest {
                    hash.update(b"ngp-direct-port-v1\0");
                    hash.update(e.frame.to_le_bytes());
                    hash.update(data);
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub(super) fn result(
        &self,
        plan: Option<&ControllerPollReplay>,
        saved: bool,
    ) -> Result<Interval> {
        ensure!(
            self.cpu_closed
                && self.frame.is_none()
                && self.consumed == plan.map_or(0, |p| p.entries.len()),
            "incomplete NGP direct frame or replay"
        );
        let opening = self.first.context("missing NGP direct opening")?;
        if saved {
            ensure!(
                opening.ordinal == 0
                    && opening.next_cpu_ordinal == 0
                    && opening.tick == 0
                    && opening.native_sha256 == [0; 32],
                "restored NGP direct read counters or native hash did not restart at zero"
            );
        }
        Ok(Interval {
            opening,
            closing: self.last.context("missing NGP direct closing")?,
            replayed_reads: self.consumed as u64,
        })
    }
}
