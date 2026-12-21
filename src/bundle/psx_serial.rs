//! Direct digital pad byte transfers in the R3000A execution epoch.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RecordingOrigin, RecordingRequest,
    RuntimeIdentity,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

const BYTE: &str = "psx_direct_pad_byte";
const FENCE: &str = "psx_direct_pad_fence";
const CPU: &str = "psx_cpu_instruction";
const CPU_FENCE: &str = "psx_instruction_fence";
const UNKNOWN_REPLY: u32 = 65536;

pub(crate) fn saved_profile(classes: &[EventClassIdentity]) -> bool {
    let ids = [
        CPU,
        super::psx_save_boundary::FENCE,
        BYTE,
        FENCE,
        "frame_boundary",
        "frame_completed",
    ];
    ids.len() == classes.len() && ids.iter().all(|id| classes.iter().any(|c| c.id == *id))
}
pub(crate) fn valid_input(req: &RecordingRequest) -> bool {
    req.poll_replay.as_ref().is_none_or(|p| {
        req.input_movie.is_none() && p.format == PollReplayFormat::PsxDirectPadV1 && p.valid()
    })
}

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    req: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let has = |id| req.event_classes.iter().any(|class| class.id == id);
    let plan = req.poll_replay.as_ref();
    if !has(BYTE)
        && !has(FENCE)
        && !plan.is_some_and(|p| p.format == PollReplayFormat::PsxDirectPadV1)
    {
        return Ok(());
    }
    let classes = [
        CPU,
        CPU_FENCE,
        BYTE,
        FENCE,
        "frame_boundary",
        "frame_completed",
    ];
    let interval = if origin == RecordingOrigin::ExternalSaveAlignment {
        matches!(
            req.save_start.as_ref().map(|s| &s.alignment),
            Some(super::save_start::InstructionBoundary::R3000(_))
        ) && saved_profile(&req.event_classes)
    } else {
        matches!(
            origin,
            RecordingOrigin::ResetRelease | RecordingOrigin::NextFrameBoundary
        ) && req.save_start.is_none()
            && req.event_classes.len() == classes.len()
            && classes.into_iter().all(has)
    };
    ensure!(
        runtime.system == "psx"
            && runtime.adapter_id == "mednafen"
            && interval
            && req.warmup_frames == 0
            && req.event_arming.is_empty()
            && req.event_filters.is_empty()
            && req.start_on.is_none()
            && req.stop_on.is_none()
            && req.initial_state.is_none()
            && valid_input(req),
        "PSX digital pad coverage requires the unfiltered CPU and serial interval at reset, a frame boundary or a declared executable save"
    );
    Ok(())
}

pub(super) struct Profile {
    plan: Option<ControllerPollReplay>,
    saved_shifts: [Option<SavedShift>; 2],
    saved_ports: Option<u8>,
}
#[derive(Clone, Copy)]
struct SavedShift {
    state: ShiftState,
    reply: Option<u16>,
}
pub(super) fn selected(
    bundle: &super::publish::VerifiedPublishedRecording,
) -> Result<Option<Profile>> {
    let m = &bundle.manifest;
    validate_request(&m.runtime, &m.request, m.scope.origin)?;
    if !m.request.event_classes.iter().any(|c| c.id == BYTE) {
        return Ok(None);
    }
    let mut saved_shifts = [None; 2];
    let mut saved_ports = None;
    if let Some(save) = &m.request.save_start {
        let bytes = crate::path_safety::read_bounded_regular_member(
            &bundle.bundle_path,
            super::publish_state::INITIAL_STATE_MEMBER,
            save.bytes,
        )?;
        let sections: [&[u8]; 2] = [b"FIOP0_Gamepad", b"FIOP1_Gamepad"];
        let fields = super::mednafen_saved_fields::NativeFields::read(&bytes, &sections)?;
        let mut ports = 0;
        for (port, section) in sections.into_iter().enumerate() {
            let Some(dtr) = fields.optional_field(section, b"dtr") else {
                continue;
            };
            ports |= 1 << port;
            ensure!(matches!(dtr, [0] | [1]), "invalid saved PSX pad selection");
            if dtr == [0] {
                saved_shifts[port] = Some(SavedShift {
                    state: ShiftState {
                        phase: 1,
                        queued: 0,
                    },
                    reply: None,
                });
                continue;
            }
            let phase = (fields.scalar(section, b"command_phase", 4)? as u32 as i32)
                .checked_add(1)
                .context("invalid saved pad phase")?;
            let queued = u8::try_from(fields.scalar(section, b"transmit_count", 4)?)?;
            let buffer = fields.field(section, b"transmit_buffer")?;
            let pos = usize::try_from(fields.scalar(section, b"transmit_pos", 4)?)?;
            ensure!(
                (0..=3).contains(&phase)
                    && queued <= 3
                    && buffer.len() == 3
                    && pos + usize::from(queued) <= 3,
                "invalid saved PSX shifter"
            );
            let reply =
                (phase == 3 && queued > 0).then(|| u16::from_le_bytes([buffer[1], buffer[2]]));
            saved_shifts[port] = Some(SavedShift {
                state: ShiftState {
                    phase: phase.try_into()?,
                    queued,
                },
                reply,
            });
        }
        saved_ports = Some(ports);
    }
    Ok(Some(Profile {
        saved_ports,
        plan: m.request.poll_replay.clone(),
        saved_shifts,
    }))
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Position {
    pub epoch: u64,
    pub tick: u64,
    pub next_cpu_ordinal: u64,
    pub bytes: u64,
    pub polls: u64,
    pub port0_polls: u64,
    pub replies: [u32; 2],
    pub direct_ports: u8,
}
impl Position {
    fn read(e: &EventEnvelope) -> Result<Self> {
        let n = |k| number(e, k);
        let p = Self {
            epoch: n("epoch")?,
            tick: e.clock.tick,
            next_cpu_ordinal: n("next_cpu_ordinal")?,
            bytes: n("bytes")?,
            polls: n("polls")?,
            port0_polls: n("port0_polls")?,
            replies: [n("reply0")?.try_into()?, n("reply1")?.try_into()?],
            direct_ports: n("direct_ports")?.try_into()?,
        };
        ensure!(
            matches!(p.direct_ports, 1 | 3)
                && p.port0_polls <= p.polls
                && p.polls <= p.bytes
                && p.replies.iter().all(|&v| v <= UNKNOWN_REPLY)
                && (p.port0_polls == 0) == (p.replies[0] == UNKNOWN_REPLY)
                && (p.polls == p.port0_polls) == (p.replies[1] == UNKNOWN_REPLY),
            "invalid PSX serial fence"
        );
        Ok(p)
    }
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
struct ShiftState {
    phase: u8,
    queued: u8,
}

impl ShiftState {
    fn follows(self, previous: Option<Self>) -> bool {
        // DTR can drop and reassert between any two completed bytes.
        self.phase == 1 || previous.is_none_or(|state| self == state)
    }
}

// Before the first accepted poll of a new epoch, bytes can still come from
// a response that was queued in the save. Carry their constraints over seams.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
struct ReplyBits {
    mask: u16,
    value: u16,
}
impl ReplyBits {
    fn merge(&mut self, rhs: Self) -> Result<()> {
        ensure!(
            (self.value ^ rhs.value) & self.mask & rhs.mask == 0,
            "PSX inherited reply differs across the saved interval"
        );
        self.mask |= rhs.mask;
        self.value |= rhs.value;
        Ok(())
    }
}
fn no_inherited(bits: &[ReplyBits; 2]) -> bool {
    bits.iter().all(|b| b.mask == 0)
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Interval {
    pub opening: Position,
    pub closing: Position,
    pub replayed: u64,
    #[serde(skip_serializing_if = "no_inherited")]
    inherited: [ReplyBits; 2],
    first_shift: [Option<ShiftState>; 2],
    next_shift: [Option<ShiftState>; 2],
}
impl Interval {
    pub(super) fn start(self) -> Self {
        Self {
            closing: self.opening,
            replayed: 0,
            inherited: [ReplyBits::default(); 2],
            first_shift: [None; 2],
            next_shift: [None; 2],
            ..self
        }
    }
    pub(super) fn extend(&mut self, rhs: Self) -> Result<()> {
        ensure!(
            self.closing == rhs.opening,
            "PSX serial state differs at campaign seam"
        );
        for port in 0..2 {
            self.inherited[port].merge(rhs.inherited[port])?;
            if let Some(first) = rhs.first_shift[port] {
                ensure!(
                    first.follows(self.next_shift[port]),
                    "PSX serial shifter differs at campaign seam"
                );
                self.first_shift[port].get_or_insert(first);
            }
            if rhs.next_shift[port].is_some() {
                self.next_shift[port] = rhs.next_shift[port];
            }
        }
        self.closing = rhs.closing;
        self.replayed = self
            .replayed
            .checked_add(rhs.replayed)
            .context("PSX replay count overflow")?;
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Observed {
    cpu_fence: Option<(u64, u64, u64)>,
    closed_cpu: bool,
    opening: Option<Position>,
    current: Option<Position>,
    closing: Option<Position>,
    last_service: u64,
    first_shift: [Option<ShiftState>; 2],
    next_shift: [Option<ShiftState>; 2],
    consumed: usize,
    inherited: [ReplyBits; 2],
}
impl Observed {
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        profile: &Profile,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        let n = |k| number(e, k);
        let closing = || {
            e.payload["closing"]
                .as_bool()
                .context("missing closing flag")
        };
        let tick = e.clock.tick;
        match e.class.as_str() {
            CPU_FENCE | super::psx_save_boundary::FENCE => {
                let cursor = (n("epoch")?, tick, n("ordinal")?);
                if closing()? {
                    let p = self.closing.context("missing PSX closing serial fence")?;
                    ensure!(
                        !self.closed_cpu && cursor == (p.epoch, p.tick, p.next_cpu_ordinal),
                        "PSX closing CPU and serial fences differ"
                    );
                    self.closed_cpu = true;
                } else {
                    ensure!(
                        self.cpu_fence.replace(cursor).is_none(),
                        "duplicate PSX opening CPU fence"
                    );
                }
            }
            FENCE => {
                let p = Position::read(e)?;
                if closing()? {
                    let mut expected = self.current.context("missing PSX opening serial fence")?;
                    ensure!(
                        self.closing.is_none()
                            && tick >= self.last_service
                            && tick >= expected.tick,
                        "invalid PSX closing serial clock"
                    );
                    expected.tick = tick;
                    ensure!(
                        p == expected
                            && self.consumed
                                == profile.plan.as_ref().map_or(0, |q| q.entries.len()),
                        "PSX serial counters, last replies or replay consumption differ"
                    );
                    self.closing = Some(p);
                } else {
                    ensure!(
                        self.opening.replace(p).is_none()
                            && self.cpu_fence == Some((p.epoch, p.tick, p.next_cpu_ordinal)),
                        "PSX opening CPU and serial fences differ"
                    );
                    ensure!(
                        profile
                            .saved_ports
                            .is_none_or(|mask| mask == p.direct_ports),
                        "saved PSX digital pad topology differs from recording"
                    );
                    for (port, shift) in profile.saved_shifts.iter().enumerate() {
                        if let Some(word) = shift.and_then(|s| s.reply) {
                            self.inherited[port] = ReplyBits {
                                mask: 0xffff,
                                value: word,
                            };
                        }
                    }
                    self.next_shift = profile.saved_shifts.map(|port| port.map(|v| v.state));
                    self.current = Some(p);
                    self.last_service = tick;
                }
            }
            CPU => {
                let p = self
                    .current
                    .as_mut()
                    .context("PSX dispatch before serial fence")?;
                ensure!(
                    self.closing.is_none()
                        && n("epoch")? == p.epoch
                        && n("ordinal")? == p.next_cpu_ordinal,
                    "PSX dispatch outside serial interval"
                );
                p.next_cpu_ordinal = p
                    .next_cpu_ordinal
                    .checked_add(1)
                    .context("PSX dispatch count overflow")?;
            }
            BYTE => self.byte(e, profile, guest)?,
            _ => {}
        }
        Ok(())
    }

    fn byte(
        &mut self,
        e: &EventEnvelope,
        profile: &Profile,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        let n = |k| number(e, k);
        let p = self
            .current
            .as_mut()
            .context("PSX byte before serial fence")?;
        let port = usize::try_from(n("port")?)?;
        let service = n("service_tick")?;
        let tick = e.clock.tick;
        ensure!(
            self.closing.is_none()
                && port < 2
                && p.direct_ports & (1 << port) != 0
                && (n("epoch")?, n("index")?, n("next_cpu_ordinal")?)
                    == (p.epoch, p.bytes, p.next_cpu_ordinal)
                && p.tick <= tick
                && tick <= service
                && self.last_service <= service,
            "PSX serial byte clock, index, port or CPU frontier differs"
        );
        let phase = u8::try_from(n("phase_plus_one")?)?;
        let rx = u8::try_from(n("pad_rx")?)?;
        let tx = u8::try_from(n("pad_tx")?)?;
        let before = u8::try_from(n("queued_before")?)?;
        let after = u8::try_from(n("queued_after")?)?;
        let buttons = u16::try_from(n("buttons")?)?;
        let reply = u16::try_from(n("reply")?)?;
        let replayed = e.payload["replayed"]
            .as_bool()
            .context("missing PSX replay flag")?;
        let poll = phase == 2 && rx == 0x42;
        let shift = ShiftState {
            phase,
            queued: before,
        };
        ensure!(
            shift.follows(self.next_shift[port]),
            "PSX transaction phase or queued response changed"
        );
        let (valid, next) = match phase {
            0 => (before == 0 && after == 0 && tx == 255, 0),
            1 => (
                before == 0 && after == u8::from(rx == 1) && tx == 255,
                if rx == 1 { 2 } else { 0 },
            ),
            2 => {
                let response_bytes = if poll { 3 } else { 0 };
                (
                    before == 1 && after == response_bytes && tx == 0x41,
                    response_bytes,
                )
            }
            3 => {
                if matches!(before, 1 | 2) && p.replies[port] == UNKNOWN_REPLY {
                    let shift = 8 * (2 - before);
                    self.inherited[port].merge(ReplyBits {
                        mask: 0xff << shift,
                        value: u16::from(tx) << shift,
                    })?;
                }
                let expected = match before {
                    0 => Some(255),
                    3 => Some(0x5a),
                    1 | 2 if p.replies[port] != UNKNOWN_REPLY => {
                        Some((p.replies[port] >> (8 * (2 - before))) as u8)
                    }
                    1 | 2 => profile.saved_shifts[port]
                        .and_then(|s| s.reply)
                        .map(|word| (word >> (8 * (2 - before))) as u8),
                    _ => None,
                };
                (
                    before <= 3
                        && after == before.saturating_sub(1)
                        && expected.is_none_or(|v| v == tx),
                    3,
                )
            }
            _ => (false, 0),
        };
        ensure!(
            valid && replayed == (poll && port == 0 && profile.plan.is_some()),
            "PSX serial shift or replay flag differs"
        );
        if poll {
            let expected = if let Some(plan) = profile.plan.as_ref().filter(|_| port == 0) {
                let word = plan
                    .entries
                    .get(self.consumed)
                    .context("PSX guest exhausted replay plan")?
                    .controller_word;
                self.consumed += 1;
                word
            } else {
                u32::from(!buttons)
            };
            ensure!(
                u32::from(reply) == expected,
                "PSX sampled or replayed wire word differs"
            );
            p.replies[port] = expected;
            p.polls = p.polls.checked_add(1).context("PSX poll count overflow")?;
            if port == 0 {
                p.port0_polls = p
                    .port0_polls
                    .checked_add(1)
                    .context("PSX port count overflow")?;
            }
        } else {
            ensure!(
                buttons == 0 && reply == 0,
                "PSX serial byte sampled buttons outside command acceptance"
            );
        }
        if let Some(hash) = guest {
            hash.update(b"psx-direct-pad\0");
            for v in [p.bytes, p.next_cpu_ordinal, tick, service] {
                hash.update(v.to_le_bytes());
            }
            hash.update([port as u8, phase, rx, tx, before, after, u8::from(replayed)]);
            hash.update(buttons.to_le_bytes());
            hash.update(reply.to_le_bytes());
        }
        p.bytes = p
            .bytes
            .checked_add(1)
            .context("PSX serial byte count overflow")?;
        p.tick = tick;
        self.last_service = service;
        self.first_shift[port].get_or_insert(shift);
        self.next_shift[port] = Some(ShiftState {
            phase: next,
            queued: after,
        });
        Ok(())
    }
    pub(super) fn result(&self, origin: RecordingOrigin) -> Result<Interval> {
        let opening = self.opening.context("missing PSX opening serial fence")?;
        ensure!(
            self.closed_cpu
                && (origin != RecordingOrigin::ResetRelease
                    || ((opening.tick, opening.next_cpu_ordinal, opening.bytes) == (0, 0, 0)
                        && self.first_shift.iter().flatten().all(|s| s.phase == 1))),
            "invalid PSX serial reset or closing boundary"
        );
        Ok(Interval {
            opening,
            closing: self.closing.context("missing PSX closing serial fence")?,
            replayed: self.consumed.try_into()?,
            inherited: self.inherited,
            first_shift: self.first_shift,
            next_shift: self.next_shift,
        })
    }
}
