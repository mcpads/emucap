//! Bounded Core event producer for native instruction intervals sealed at video-frame boundaries.
use crate::bundle::recording_manifest::{EventClassIdentity, RecordingLimits, RecordingOrigin};
use crate::event_contracts::EventContractRegistry;
use crate::live::recording_capability::{validate_recording_class_limits, RecordingCapability};
use crate::live::{link::RequestCancellation, reconnect::owned::RecordingProgress};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::{self, BufWriter, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Native(String),
    #[error("{0}")]
    Loss(String),
    #[error("recording cancelled")]
    Cancelled,
    #[error("recording deadline reached")]
    Deadline,
    #[error(transparent)]
    Io(#[from] io::Error),
}
pub(crate) type Result<T> = std::result::Result<T, Error>;
pub(crate) fn protocol(e: impl ToString) -> Error {
    Error::Native(e.to_string())
}
fn bad(e: impl ToString) -> Error {
    Error::Invalid(e.to_string())
}

#[derive(Clone, Copy)]
pub(crate) struct Profile {
    pub opcode: &'static str,
    pub fence: &'static str,
    pub clock: &'static str,
    pub page: u64,
    pub rows: u64,
}
#[derive(Clone, Copy)]
pub(crate) struct ResponsePosition {
    pub count: u64,
    pub tick: u64,
    pub epoch: u64,
}
pub(crate) struct DispatchSideEvent {
    pub next_ordinal: u64,
    pub class: &'static str,
    pub domain: &'static str,
    pub tick: u64,
    pub payload: Value,
}
#[derive(Clone, Copy)]
pub(crate) struct CompanionBlocks {
    pub profile: &'static Profile,
    pub opening: Fence,
    pub closing: Fence,
    pub blocks: u64,
}

pub(crate) trait Source<const STRIDE: usize> {
    fn acquired_replay(&self) -> bool {
        false
    }
    fn response_cursor(&self) -> Option<ResponsePosition> {
        None
    }
    fn response_events(
        &mut self,
        _opening: Fence,
        _closing: Fence,
        _first: ResponsePosition,
        _last: ResponsePosition,
    ) -> Result<std::collections::VecDeque<DispatchSideEvent>> {
        Err(protocol("no dispatch-relative response source"))
    }

    fn profile() -> &'static Profile;
    fn selected_profile(&self) -> &'static Profile {
        Self::profile()
    }
    /// A sealed compressed frame reports its physical block count independently of its dispatch count.
    fn reset_edge(&mut self) -> Result<Option<[u64; 14]>> {
        Err(protocol("no native CPU_RESETREQ observer"))
    }
    /// A second CPU can seal compressed blocks against its own simultaneous native fences.
    fn fenced_cpu_lanes(&self) -> Option<[CompanionBlocks; 2]> {
        None
    }
    fn companion_blocks(&self) -> Option<CompanionBlocks> {
        None
    }
    fn block_count(&self) -> Option<u64> {
        None
    }
    fn read_profile_block(&mut self, _profile: &Profile, index: u64) -> Result<Vec<u8>> {
        self.block(index)
    }
    fn block(&mut self, _index: u64) -> Result<Vec<u8>> {
        Err(protocol("no native block transport"))
    }

    fn fence_payload(&self, f: Fence, closing: bool) -> Result<Value> {
        Ok(json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing}))
    }
    fn frame(&mut self) -> Result<u64>;
    fn position(&mut self) -> Result<Option<Fence>>;
    fn restore_position(
        &mut self,
        _save: &crate::bundle::save_start::SaveStartInput,
        _plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> Result<Fence> {
        Err(bad("external save alignment unavailable"))
    }
    fn reset_position(&mut self) -> Result<Fence> {
        Err(protocol("source has no hardware reset fence"))
    }
    fn launch_position(&mut self) -> Result<Fence> {
        Err(protocol("source has no native first-instruction fence"))
    }
    fn start(&mut self, open: Fence) -> Result<Fence>;
    fn step(&mut self) -> Result<()>;
    fn finish(&mut self) -> Result<(Fence, u64)>;
    fn page(&mut self, offset: u64, count: u64) -> Result<Vec<u8>>;
    fn decode(row: &[u8; STRIDE], epoch: u64, ordinal: u64) -> Result<(u64, Value)>;
    fn complete_inputs(&self) -> Result<()> {
        Ok(())
    }
    fn clear(&mut self) -> Result<()>;
    fn set_deadline(&mut self, deadline: Instant);
    /// Retire the generation if hook release or the native stopped state cannot be verified.
    fn cleanup(&mut self) -> Result<u64>;
}
pub(crate) fn capability(profile: &Profile) -> Result<RecordingCapability> {
    profiles_capability(
        std::slice::from_ref(profile),
        100_000,
        64 * 1024 * 1024,
        30_000,
    )
}
pub(crate) fn dolphin_capability(entry: bool, saved: bool) -> Result<RecordingCapability> {
    let vi = Profile {
        opcode: "dolphin_ppc_instruction_block",
        fence: "dolphin_ppc_instruction_fence",
        clock: "dolphin.ppc_core_timing",
        page: 1,
        rows: 32_000_000,
    };
    let mut views = vec![vi];
    if entry {
        views.push(Profile {
            fence: "dolphin_ppc_launch_fence",
            ..views[0]
        });
    }
    if saved {
        views.push(Profile {
            fence: crate::bundle::dolphin_save_boundary::FENCE,
            ..vi
        });
    }
    let mut cap = profiles_capability(&views, 1_000_000, 3 * 1024 * 1024 * 1024, 120_000)?;
    if entry {
        cap.origins.push(
            crate::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction,
        );
    }
    if saved {
        cap.origins.push(
            crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment,
        );
    }
    cap.revision = cap.computed_revision().map_err(protocol)?;
    cap.validate(&EventContractRegistry::builtin().map_err(protocol)?)
        .map_err(protocol)?;
    Ok(cap)
}

/// Add port-zero SI sampling to an already qualified GameCube PPC producer.
pub(crate) fn dolphin_gc_si_capability(base: &RecordingCapability) -> Result<RecordingCapability> {
    use crate::bundle::{gc_si, recording_manifest::PollReplayFormat};
    input_capability(
        base,
        [gc_si::PUBLICATION, gc_si::FENCE],
        PollReplayFormat::GcSiPad0V1,
    )
}

pub(crate) fn dolphin_wii_acl_capability(
    base: &RecordingCapability,
) -> Result<RecordingCapability> {
    use crate::bundle::{recording_manifest::PollReplayFormat, wii_acl};
    input_capability(
        base,
        [wii_acl::PUBLICATION, wii_acl::FENCE],
        PollReplayFormat::WiiAclRemote1V1,
    )
}

pub(crate) fn input_capability(
    base: &RecordingCapability,
    classes: [&str; 2],
    replay: crate::bundle::recording_manifest::PollReplayFormat,
) -> Result<RecordingCapability> {
    use crate::live::recording_capability::{
        RecordingCapabilityOrigin as Origin, RecordingEventCapability,
    };

    let registry = EventContractRegistry::builtin().map_err(protocol)?;
    base.validate(&registry).map_err(protocol)?;
    let mut capability = base.clone();
    for id in classes {
        let c = registry.get(id).map_err(protocol)?;
        capability.event_classes.push(RecordingEventCapability {
            id: id.into(),
            contract_sha256: c.contract_sha256.clone(),
            clock_domains: vec![c.clock_domain.clone()],
            exact: true,
            stoppable: false,
            startable: false,
            filterable_fields: Vec::new(),
        });
    }
    capability.poll_replay = Some(replay);
    capability.poll_replay_origins = vec![Origin::ExternalSaveAlignment, Origin::NextFrameBoundary];
    capability.revision = capability.computed_revision().map_err(protocol)?;
    capability.validate(&registry).map_err(protocol)?;
    Ok(capability)
}

pub(crate) fn profiles_capability(
    profiles: &[Profile],
    max_events: u64,
    max_bytes: u64,
    max_host_ms: u64,
) -> Result<RecordingCapability> {
    use super::recording_capability::{RecordingCapabilityOrigin, RecordingCapabilityUnit};
    profiles_capability_at(
        profiles,
        max_events,
        max_bytes,
        max_host_ms,
        RecordingCapabilityOrigin::NextFrameBoundary,
        RecordingCapabilityUnit::Frames,
    )
}

pub(crate) fn profiles_capability_at(
    profiles: &[Profile],
    max_events: u64,
    max_bytes: u64,
    max_host_ms: u64,
    origin: super::recording_capability::RecordingCapabilityOrigin,
    unit: super::recording_capability::RecordingCapabilityUnit,
) -> Result<RecordingCapability> {
    let mut defaults = vec!["frame_boundary"];
    if origin == super::recording_capability::RecordingCapabilityOrigin::NextVerticalInterrupt {
        let profile = profiles
            .iter()
            .find(|p| p.opcode == "n64_r4300_instruction_block")
            .or_else(|| profiles.first())
            .ok_or_else(|| protocol("VI recording requires an R4300 profile"))?;
        if profiles.iter().any(|p| p.fence == "n64_rsp_r4300_vi_fence") {
            defaults = crate::bundle::n64_rsp_clock::VI_JOINT_CLASSES.to_vec();
        } else {
            defaults.extend([profile.opcode, profile.fence, "frame_completed"]);
        }
        if !super::recording_limits::vertical_interrupt_classes(defaults.iter().copied()) {
            return Err(protocol("invalid R4300 VI profile"));
        }
    }
    let registry = EventContractRegistry::builtin().map_err(protocol)?;
    let mut classes = Vec::new();
    let mut emitted = BTreeSet::new();
    for id in ["frame_boundary", "frame_completed"]
        .into_iter()
        .chain(profiles.iter().flat_map(|p| [p.opcode, p.fence]))
    {
        if !emitted.insert(id) {
            continue;
        }
        let contract = registry.get(id).map_err(protocol)?;
        classes.push(json!({"id":id,"contract_sha256":contract.contract_sha256,
            "clock_domains":[contract.clock_domain],"exact":true}));
    }
    let mut cap: RecordingCapability = serde_json::from_value(json!({
        "revision":"","origins":[origin],"units":[unit],
        "event_order":"guest_emission","default_event_classes":defaults,
        "event_classes":classes, "limits":{"max_frames":16,"max_events":max_events,
        "max_bytes":max_bytes,"max_line_bytes":65536,"max_host_ms":max_host_ms,"progress_interval_ms":250}
    })).map_err(protocol)?;
    cap.revision = cap.computed_revision().map_err(protocol)?;
    cap.validate(&registry).map_err(protocol)?;
    Ok(cap)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sink {
    endpoint: SocketAddr,
    token: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Window {
    pub content_identity: crate::bundle::recording_manifest::ContentIdentity,
    launch_id: String,
    capture_id: String,
    capability_revision: String,
    request_digest_sha256: String,
    pub(crate) frames: u64,
    warmup_frames: u64,
    pub(crate) origin: RecordingOrigin,
    pub(crate) poll_replay: Option<crate::bundle::recording_manifest::ControllerPollReplay>,
    pub(crate) save_start: Option<crate::bundle::save_start::SaveStartInput>,
    event_classes: Vec<EventClassIdentity>,
    event_filters: Vec<Value>,
    limits: RecordingLimits,
    sink: Sink,
}
impl Window {
    pub fn byte_limit(&self) -> u64 {
        self.limits.max_bytes
    }
    pub fn event_limit(&self) -> u64 {
        self.limits.max_events
    }
    pub fn selects(&self, id: &str) -> bool {
        self.event_classes.iter().any(|c| c.id == id)
    }
    pub fn profile_index(&self, profiles: &[Profile]) -> Result<usize> {
        self.profile_index_with_side_events(profiles, &[])
    }
    pub fn profile_index_with_side_events(
        &self,
        profiles: &[Profile],
        side: &[&str],
    ) -> Result<usize> {
        let mut chosen = None;
        for class in &self.event_classes {
            if let Some(index) = profiles.iter().position(|p| class.id == p.opcode) {
                if chosen.replace(index).is_some_and(|old| old != index) {
                    return Err(bad("select exactly one instruction profile per capture"));
                }
            }
        }
        let index = chosen.unwrap_or(0);
        let p = &profiles[index];
        if self.event_classes.iter().any(|c| {
            !matches!(c.id.as_str(), "frame_boundary" | "frame_completed")
                && c.id != p.opcode
                && c.id != p.fence
                && !side.contains(&c.id.as_str())
        }) {
            return Err(bad(
                "class does not belong to the selected instruction profile",
            ));
        }
        Ok(index)
    }

    pub fn validate(
        &self,
        profile: &Profile,
        cap: &RecordingCapability,
        launch: Option<&str>,
    ) -> Result<()> {
        let l = &self.limits;
        let supported_origin = match self.origin {
            RecordingOrigin::NextFrameBoundary => cap.origins.contains(&crate::live::recording_capability::RecordingCapabilityOrigin::NextFrameBoundary),
            RecordingOrigin::NextVerticalInterrupt => cap.origins==[crate::live::recording_capability::RecordingCapabilityOrigin::NextVerticalInterrupt]
                && cap.units==[crate::live::recording_capability::RecordingCapabilityUnit::VerticalInterrupts]
                && super::recording_limits::vertical_interrupt_classes(self.event_classes.iter().map(|e|e.id.as_str())),
            RecordingOrigin::ResetRelease => cap.origins.contains(&crate::live::recording_capability::RecordingCapabilityOrigin::ResetRelease),
            RecordingOrigin::LaunchFirstInstruction => cap.origins.contains(
                &crate::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction,
            ),
            RecordingOrigin::ExternalSaveAlignment => cap.origins.contains(&crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment),
            _ => false,
        };
        validate_recording_class_limits(l, self.event_classes.iter().map(|c| c.id.as_str()))
            .map_err(bad)?;
        if Some(self.launch_id.as_str()) != launch
            || self.capability_revision != cap.revision
            || self.capture_id.is_empty()
            || self.capture_id.len() > 256
            || self.request_digest_sha256.len() != 64
            || !self
                .request_digest_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
            || (self.origin == RecordingOrigin::ExternalSaveAlignment) != self.save_start.is_some()
            || self.poll_replay.as_ref().is_some_and(|plan| {
                use crate::bundle::recording_manifest::PollReplayFormat::*;
                let saved = self.save_start.is_some();
                let (required, scope_ok) = match plan.format {
                    MsxPsgV1 => (crate::bundle::msx_psg::READ, true),
                    NdsKeyV1 => (crate::bundle::nds_key_input::READ, true),
                    N64Port0V1 => ("n64_joybus_response", saved),
                    Pcsx2Sio2V1 => (
                        crate::bundle::pcsx2_sio2::READ,
                        crate::bundle::pcsx2_sio2::matches_profile(&self.event_classes, saved),
                    ),
                    Np2kaiOpnaV1 => (
                        crate::bundle::np2kai_opna::READ,
                        crate::bundle::np2kai_opna::matches_profile(&self.event_classes, saved),
                    ),
                    DreamcastMapleV1 => (
                        crate::bundle::dc_maple::PUBLICATION,
                        crate::bundle::dc_maple::matches_profile(&self.event_classes, saved),
                    ),
                    WiiAclRemote1V1 => (
                        crate::bundle::wii_acl::PUBLICATION,
                        crate::bundle::wii_acl::matches_profile(&self.event_classes, saved),
                    ),
                    XboxXidV1 => (
                        crate::bundle::xbox_xid::REPORT,
                        crate::bundle::xbox_xid::matches_profile(&self.event_classes, saved),
                    ),
                    GcSiPad0V1 => (
                        crate::bundle::gc_si::PUBLICATION,
                        crate::bundle::gc_si::matches_profile(&self.event_classes, saved),
                    ),
                    NeoGeoControllerV1 => (
                        crate::bundle::neogeo_controller::READ,
                        crate::bundle::neogeo_controller::matches_profile(
                            &self.event_classes,
                            saved,
                        ),
                    ),
                    PspControllerV1 => (
                        crate::bundle::psp_controller::EVENT,
                        matches!(
                            self.origin,
                            RecordingOrigin::ExternalSaveAlignment
                                | RecordingOrigin::NextFrameBoundary
                        ) && crate::bundle::psp_controller::matches_profile(
                            &self.event_classes,
                            saved,
                        ),
                    ),
                    _ => return true,
                };
                !scope_ok
                    || !self.selects(required)
                    || cap.poll_replay != Some(plan.format)
                    || !plan.valid()
            })
            || (self.origin == RecordingOrigin::NextVerticalInterrupt)
                != (self.selects("n64_r4300_vi_fence") || self.selects("n64_rsp_r4300_vi_fence"))
            || !supported_origin
            || self.warmup_frames != 0
            || !self.event_filters.is_empty()
            || !self.sink.endpoint.ip().is_loopback()
            || self.sink.endpoint.port() == 0
            || self.sink.token.is_empty()
            || self.sink.token.len() > 256
            || self.frames == 0
            || self.frames != l.max_frames
            || l.max_frames > cap.limits.max_frames
            || l.max_events > cap.limits.max_events
            || l.max_bytes > cap.limits.max_bytes
            || l.max_line_bytes > cap.limits.max_line_bytes
            || l.max_host_ms > cap.limits.max_host_ms
        {
            return Err(bad(
                "recording identity, sink, scope or limits outside capability",
            ));
        }
        let mut ids = BTreeSet::new();
        for e in &self.event_classes {
            if !ids.insert(e.id.as_str())
                || !cap
                    .event_classes
                    .iter()
                    .any(|c| c.id == e.id && c.contract_sha256 == e.contract_sha256)
            {
                return Err(bad("unsupported, duplicate or mismatched recording class"));
            }
        }
        if !ids.contains("frame_boundary")
            || ids.contains(profile.opcode) != ids.contains(profile.fence)
        {
            return Err(bad(
                "recording requires frame_boundary and paired opcode/fence selection",
            ));
        }
        Ok(())
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) struct Fence {
    pub frame: u64,
    pub ordinal: u64,
    pub tick: u64,
    pub epoch: u64,
}
pub(crate) fn position(s: &str, finished: bool) -> Result<(Fence, u64)> {
    let n: Vec<u64> = s
        .split_whitespace()
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .map_err(protocol)?;
    if n.len() != if finished { 5 } else { 4 } || n[3] == 0 {
        return Err(protocol("invalid instruction fence position"));
    }
    Ok((
        Fence {
            frame: n[0],
            ordinal: n[1],
            tick: n[2],
            epoch: n[3],
        },
        n.get(4).copied().unwrap_or(0),
    ))
}
// A full local sink may temporarily stop accepting bytes. Keep the prefix already
// accepted by TCP, check cancellation between attempts, and use one operation deadline.
#[derive(Default)]
struct Written {
    physical: u64,
    complete_bytes: u64,
    events: u64,
}
impl Written {
    fn accept(&mut self, bytes: &[u8]) {
        for (offset, b) in bytes.iter().enumerate() {
            if *b == b'\n' {
                self.events += 1;
                self.complete_bytes = self.physical + offset as u64 + 1;
            }
        }
        self.physical += bytes.len() as u64;
    }
}
struct SinkSocket {
    written: Written,
    socket: TcpStream,
    deadline: Instant,
    cancellation: crate::live::link::RequestCancellation,
}
impl SinkSocket {
    fn new(
        socket: TcpStream,
        deadline: Instant,
        cancellation: RequestCancellation,
    ) -> io::Result<Self> {
        // A blocking Winsock send can deliver bytes even when it times out.
        // Poll a nonblocking socket instead, preserving the exact accepted prefix.
        #[cfg(windows)]
        socket.set_nonblocking(true)?;
        #[cfg(not(windows))]
        socket.set_write_timeout(Some(Self::poll_budget(deadline)))?;
        Ok(Self {
            socket,
            deadline,
            cancellation,
            written: Written::default(),
        })
    }

    fn poll_budget(deadline: Instant) -> Duration {
        deadline
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), Duration::from_millis(25))
    }
}

impl Write for SinkSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            if self.cancellation.is_cancelled() {
                return Err(io::Error::other("recording sink cancelled"));
            }
            if Instant::now() >= self.deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "recording sink deadline reached",
                ));
            }
            match self.socket.write(bytes) {
                #[cfg(windows)]
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    match crate::windows_socket::wait_writable(
                        &self.socket,
                        Self::poll_budget(self.deadline),
                        "recording",
                    ) {
                        Ok(()) => continue,
                        Err(poll)
                            if matches!(
                                poll.kind(),
                                io::ErrorKind::TimedOut
                                    | io::ErrorKind::WouldBlock
                                    | io::ErrorKind::Interrupted
                            ) =>
                        {
                            continue
                        }
                        Err(poll) => return Err(poll),
                    }
                }
                #[cfg(not(windows))]
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Ok(n) => {
                    self.written.accept(&bytes[..n]);
                    return Ok(n);
                }
                Err(e) => return Err(e),
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

struct Stream<'a> {
    req: &'a Window,
    sink: BufWriter<SinkSocket>,
    line: Vec<u8>,
    start: Instant,
    deadline: Instant,
    first_frame: u64,
    frame: u64,
    sealed_events: u64,
    events: u64,
    bytes: u64,
    progress: crate::live::reconnect::owned::RecordingProgress,
    cancel: crate::live::link::RequestCancellation,
}
impl Stream<'_> {
    fn check(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(Error::Deadline);
        }
        Ok(())
    }
    fn progress(&self, phase: &str) {
        *self.progress.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            json!({"status":"working","capture_id":self.req.capture_id,
            "frame":self.frame,"frames":self.frame.saturating_sub(self.first_frame),"events":self.sink.get_ref().written.events,"bytes":self.sink.get_ref().written.complete_bytes,"phase":phase}),
        );
    }
    fn event(
        &mut self,
        id: &str,
        domain: &str,
        tick: u64,
        frame: u64,
        payload: Value,
    ) -> Result<()> {
        let Some(class) = self.req.event_classes.iter().find(|c| c.id == id) else {
            return Ok(());
        };
        self.check()?;
        // Move the decoded register map directly into the envelope. Passing a
        // Value through json! serializes it into a second in-memory tree.
        let mut envelope = json!({"sequence":self.events,"class":id,"contract_sha256":class.contract_sha256,
            "clock":{"domain":domain,"tick":tick},"frame":frame,"payload":null});
        envelope["payload"] = payload;
        self.line.clear();
        serde_json::to_writer(&mut self.line, &envelope).map_err(protocol)?;
        self.line.push(b'\n');
        let n = self.line.len() as u64;
        if self.events >= self.req.limits.max_events
            || self.bytes + n > self.req.limits.max_bytes
            || n > self.req.limits.max_line_bytes
        {
            return Err(Error::Loss("recording event or byte limit reached".into()));
        }
        self.sink.write_all(&self.line)?;
        self.events += 1;
        self.bytes += n;
        Ok(())
    }
}
fn emit_blocks<const STRIDE: usize, S: Source<STRIDE>>(
    source: &mut S,
    stream: &mut Stream<'_>,
    profile: &Profile,
    opening: Fence,
    closing: Fence,
    blocks: u64,
    side: &mut std::collections::VecDeque<DispatchSideEvent>,
) -> Result<()> {
    use crate::bundle::instruction_block as codec;
    let schema = codec::Schema::for_class(profile.opcode)
        .ok_or_else(|| protocol("missing native instruction block schema"))?;
    let mut ordinal = opening.ordinal;
    let mut tick = opening.tick;
    if blocks > closing.ordinal - opening.ordinal {
        return Err(protocol("too many native blocks"));
    }
    for index in 0..blocks {
        stream.check()?;
        // Native producers seal a block at every device publication. A response
        // inside an unsealed block will fail the frontier check on the next emit.
        emit_responses(side, stream, ordinal, opening.frame)?;
        let data = source.read_profile_block(profile, index)?;
        let h = codec::decode(schema, &data, |_, next_tick, _, _| {
            anyhow::ensure!(
                next_tick >= tick && next_tick <= closing.tick,
                "native block row tick outside the sealed frame"
            );
            tick = next_tick;
            Ok(())
        })
        .map_err(protocol)?;
        if h.ordinal != ordinal || h.rows > closing.ordinal - ordinal {
            return Err(protocol(
                "native instruction block ordinal outside the sealed frame",
            ));
        }
        stream.event(profile.opcode, profile.clock, h.tick, opening.frame,
            json!({"ordinal":ordinal,"epoch":opening.epoch,"rows":h.rows,"block_hex":hex::encode(data)}))?;
        ordinal += h.rows;
        stream.progress("recording");
    }
    if ordinal != closing.ordinal {
        return Err(protocol("native block dispatch count mismatch"));
    }
    Ok(())
}

fn emit_responses(
    events: &mut std::collections::VecDeque<DispatchSideEvent>,
    s: &mut Stream<'_>,
    ordinal: u64,
    frame: u64,
) -> Result<()> {
    while events.front().is_some_and(|e| e.next_ordinal <= ordinal) {
        let e = events.pop_front().unwrap();
        if e.next_ordinal != ordinal {
            return Err(protocol("response dispatch order regressed"));
        }
        s.event(e.class, e.domain, e.tick, frame, e.payload)?;
    }
    Ok(())
}
fn capture_frames<const STRIDE: usize, S: Source<STRIDE>>(
    source: &mut S,
    s: &mut Stream<'_>,
) -> Result<()> {
    let p = source.selected_profile();
    let first = if let Some(save) = &s.req.save_start {
        source.restore_position(save, s.req.poll_replay.as_ref())?
    } else if s.req.origin == RecordingOrigin::ResetRelease {
        source.reset_position()?
    } else if s.req.origin == RecordingOrigin::LaunchFirstInstruction {
        source.launch_position()?
    } else {
        match source.position()? {
            Some(f) => f,
            None => {
                source.step()?;
                source
                    .position()?
                    .ok_or_else(|| protocol("alignment did not reach a native frame fence"))?
            }
        }
    };
    s.first_frame = source.frame()?;
    if s.first_frame != first.frame {
        return Err(protocol(
            "native recording frame differs from dispatch fence",
        ));
    }
    s.frame = s.first_frame;
    s.progress("recording");
    let trace = s.req.event_classes.iter().any(|c| c.id == p.opcode);
    let mut opening = first;
    for index in 0..s.req.frames {
        s.check()?;
        let frame = s.frame;
        let response_start = source.response_cursor();
        // Zero-frame restore arms the native interval at the untouched load boundary.
        if trace
            && !(index == 0
                && s.req
                    .save_start
                    .as_ref()
                    .is_some_and(|s| s.declaration.alignment_frames == 0))
        {
            let native = source.start(opening)?;
            if native != opening {
                return Err(protocol("native CPU opening fence moved"));
            }
        }
        s.event("frame_boundary", "frame", frame, frame, json!({}))?;
        if trace
            && (index == 0 || p.opcode == "ps2_sif_fifo_word")
            && p.opcode != crate::bundle::np2kai_reset_stream::BLOCK
        {
            s.event(
                p.fence,
                p.clock,
                opening.tick,
                frame,
                source.fence_payload(opening, false)?,
            )?;
        }
        source.step()?;
        let parked = source
            .position()?
            .ok_or_else(|| protocol("CPU is off the requested video fence"))?;
        if p.opcode == crate::bundle::np2kai_reset_stream::BLOCK {
            np2kai_reset::emit(source, s, opening, parked)?;
            opening = parked;
            continue;
        }
        if frame.checked_add(1) != Some(parked.frame)
            || source.frame()? != parked.frame
            || parked.epoch != first.epoch
            || parked.ordinal < opening.ordinal
            || parked.tick < opening.tick
        {
            return Err(protocol(
                "native video frame, epoch or dispatch fence moved unexpectedly",
            ));
        }
        s.frame = parked.frame;
        if trace {
            let waiting_for_xbox = s.req.save_start.as_ref().is_some_and(|save| {
                matches!(&save.declaration.alignment, crate::bundle::save_start::InstructionBoundary::Xbox(mark)
                    if frame < mark.original.frame)
            });
            if index == 0
                && s.req.save_start.is_some()
                && parked.ordinal == opening.ordinal
                && !waiting_for_xbox
            {
                return Err(protocol("no first CPU dispatch in external save interval"));
            }
            // Even a native buffer overflow leaves the independently witnessed processor
            // ordinal and frame fences intact. Account for the discarded interval before
            // requesting its retained rows, and only after both coordinates agree.
            let has_completed = s
                .req
                .event_classes
                .iter()
                .any(|e| e.id == "frame_completed");
            let dispatches = parked.ordinal - opening.ordinal;
            let finish = source.finish();
            let physical_events = match source.block_count() {
                Some(blocks) => blocks
                    .checked_add(u64::from(matches!(finish, Err(Error::Loss(_)))))
                    .ok_or_else(|| protocol("native block count overflow"))?,
                None => dispatches,
            };
            s.sealed_events = s
                .events
                .checked_add(physical_events)
                .and_then(|n| {
                    n.checked_add(u64::from(
                        index + 1 == s.req.frames || p.opcode == "ps2_sif_fifo_word",
                    ))
                })
                .and_then(|n| n.checked_add(u64::from(has_completed)))
                .ok_or_else(|| protocol("dispatch interval event count overflow"))?;
            let companion = source.companion_blocks();
            if let Some(lane) = &companion {
                s.sealed_events = s
                    .sealed_events
                    .checked_add(lane.blocks)
                    .ok_or_else(|| protocol("companion CPU block count overflow"))?;
            }
            let lanes = source.fenced_cpu_lanes();
            if let Some(pair) = &lanes {
                for lane in pair {
                    s.sealed_events = s
                        .sealed_events
                        .checked_add(lane.blocks)
                        .and_then(|n| n.checked_add(2))
                        .ok_or_else(|| protocol("CPU lane event budget overflow"))?;
                }
            }
            let mut side = match (response_start, source.response_cursor()) {
                (Some(first), Some(last)) => {
                    let side_count = last
                        .count
                        .checked_sub(first.count)
                        .and_then(|v| v.checked_add(2))
                        .ok_or_else(|| protocol("native response cursor regressed"))?;
                    s.sealed_events = s
                        .sealed_events
                        .checked_add(side_count)
                        .ok_or_else(|| protocol("response event count overflow"))?;
                    // Preserve the native loss reason after sealing both counter deltas.
                    if let Err(error) = finish {
                        return Err(error);
                    }
                    let events = source.response_events(opening, parked, first, last)?;
                    if events.len() as u64 != side_count {
                        return Err(protocol("native response count differs"));
                    }
                    events
                }
                (None, None) => Default::default(),
                _ => return Err(protocol("native response cursor became unavailable")),
            };
            let (closing, count) = finish?;
            if parked != closing
                || count > p.rows
                || opening.ordinal.checked_add(count) != Some(closing.ordinal)
                || closing.tick < opening.tick
            {
                return Err(protocol("native CPU closing fence or count differs"));
            }
            if let Some(blocks) = source.block_count() {
                emit_blocks(source, s, p, opening, closing, blocks, &mut side)?;
            } else {
                let mut offset = 0;
                let mut tick = opening.tick;
                while offset < count {
                    s.check()?;
                    let size = p.page.min(count - offset);
                    let data = source.page(offset, size)?;
                    if data.len() != size as usize * STRIDE {
                        return Err(protocol("invalid native CPU dispatch page size"));
                    }
                    for (i, row) in data.as_chunks::<STRIDE>().0.iter().enumerate() {
                        let ordinal = opening.ordinal + offset + i as u64;
                        emit_responses(&mut side, s, ordinal, frame)?;
                        let (next, payload) =
                            S::decode(row, first.epoch, opening.ordinal + offset + i as u64)?;
                        if index == 0 && offset == 0 && i == 0 {
                            if let Some(save) = &s.req.save_start {
                                save.declaration
                                    .check_dispatch(p.opcode, p.clock, next, &payload)
                                    .map_err(protocol)?;
                            }
                        }
                        if next < tick || next > closing.tick {
                            return Err(protocol("native CPU dispatch time outside fences"));
                        }
                        s.event(p.opcode, p.clock, next, frame, payload)?;
                        tick = next;
                    }
                    offset += size;
                    s.progress("recording");
                }
            }
            emit_responses(&mut side, s, closing.ordinal, frame)?;
            if !side.is_empty() {
                return Err(protocol("response outside dispatch fences"));
            }
            if let Some(lane) = companion {
                if lane.opening.frame != frame
                    || lane.closing.frame != parked.frame
                    || lane.opening.epoch != lane.closing.epoch
                    || lane.closing.ordinal < lane.opening.ordinal
                    || lane.closing.tick < lane.opening.tick
                {
                    return Err(protocol("companion CPU fence mismatch"));
                }
                emit_blocks(
                    source,
                    s,
                    lane.profile,
                    lane.opening,
                    lane.closing,
                    lane.blocks,
                    &mut side,
                )?;
            }
            if let Some(pair) = lanes {
                for lane in pair {
                    if lane.opening.frame != frame
                        || lane.closing.frame != parked.frame
                        || lane.opening.epoch != lane.closing.epoch
                        || lane.closing.ordinal < lane.opening.ordinal
                        || lane.closing.tick < lane.opening.tick
                    {
                        return Err(protocol("joined CPU lane changed at native frame boundary"));
                    }
                    s.event(lane.profile.fence,lane.profile.clock,lane.opening.tick,frame,json!({"epoch":lane.opening.epoch,"ordinal":lane.opening.ordinal,"closing":false}))?;
                    emit_blocks(
                        source,
                        s,
                        lane.profile,
                        lane.opening,
                        lane.closing,
                        lane.blocks,
                        &mut side,
                    )?;
                    s.event(lane.profile.fence,lane.profile.clock,lane.closing.tick,frame,json!({"epoch":lane.closing.epoch,"ordinal":lane.closing.ordinal,"closing":true}))?;
                }
            }
            if index + 1 == s.req.frames || p.opcode == "ps2_sif_fifo_word" {
                s.event(
                    p.fence,
                    p.clock,
                    closing.tick,
                    frame,
                    source.fence_payload(closing, true)?,
                )?;
            }
            source.clear()?;
        }
        opening = parked;
        s.event("frame_completed", "frame", s.frame, frame, json!({}))?;
        s.progress("recording");
    }
    source.complete_inputs()?;
    s.sink.flush()?;
    Ok(())
}
pub(crate) fn record<const STRIDE: usize, S: Source<STRIDE>>(
    source: &mut S,
    req: &Window,
    progress: RecordingProgress,
    cancel: RequestCancellation,
) -> Result<(Value, Value)> {
    let frame = source.frame()?;
    let start = Instant::now();
    let timeout = Duration::from_millis(req.limits.max_host_ms);
    let deadline = start + timeout;
    let socket =
        TcpStream::connect_timeout(&req.sink.endpoint, timeout.min(Duration::from_secs(1)))?;
    let mut sink = BufWriter::with_capacity(
        64 * 1024,
        SinkSocket::new(socket, deadline, cancel.clone())?,
    );
    writeln!(
        sink,
        "{}",
        json!({"token":req.sink.token,"capture_id":req.capture_id})
    )?;
    sink.flush()?;
    sink.get_mut().written = Written::default(); // Exclude the sink authentication line.
    let mut s = Stream {
        req,
        sink,
        line: Vec::new(),
        start,
        deadline,
        first_frame: frame,
        frame,
        sealed_events: 0,
        events: 0,
        bytes: 0,
        progress,
        cancel: cancel.clone(),
    };
    s.progress(
        if req.save_start.is_some()
            && matches!(
                source.selected_profile().fence,
                "pc98_np2kai_ia32_save_fence"
                    | crate::bundle::ps2_save_boundary::FENCE
                    | crate::bundle::xbox_save_boundary::FENCE
            )
        {
            "restoring"
        } else {
            "aligning"
        },
    );
    source.set_deadline(deadline);
    let mut result = capture_frames(source, &mut s);
    let mut secondary = Vec::new();
    let cleanup = source.cleanup();
    let (final_frame, hooks, frozen) = match cleanup {
        Ok(f) => (f, "released", "frozen"),
        Err(e) => {
            if result.is_err() {
                secondary.push(format!("cleanup: {e}"));
            } else {
                result = Err(e);
            }
            (s.frame, "unverifiable", "unknown")
        }
    };
    if let Err(e) = s.sink.flush() {
        if result.is_err() {
            secondary.push(format!("sink flush: {e}"));
        } else {
            result = Err(e.into());
        }
    }
    if result.is_ok() {
        result = s.check();
        if result.is_ok() && final_frame != s.frame {
            result = Err(protocol(
                "recording terminal frame differs from its retained closing fence",
            ));
        }
    }
    let reason = result.as_ref().err().map(|e| {
        let mut detail = e.to_string();
        for error in secondary {
            detail.push_str(" | ");
            detail.push_str(&error);
        }
        detail
    });
    let loss = matches!(result, Err(Error::Loss(_)));
    let completed = result.is_ok();
    let aborted = s.cancel.is_cancelled() && !completed;
    let operation = if completed {
        "completed"
    } else if aborted {
        "aborted"
    } else {
        "failed"
    };
    let execution = if completed {
        "target_reached"
    } else if loss {
        "loss_detected"
    } else {
        "adapter_error"
    };
    let integrity = if completed {
        "complete"
    } else if loss {
        "lossy"
    } else {
        "unverifiable"
    };
    let (connection, _unsent) = s.sink.into_parts();
    let written = connection.written;
    let dropped = if loss {
        s.sealed_events.saturating_sub(written.events)
    } else {
        0
    };
    let frames = s.frame.saturating_sub(s.first_frame);
    let input = if source.acquired_replay() {
        hooks
    } else {
        "not_acquired"
    };
    let cleanup = json!({"hooks":hooks,"sink":"released","transient_input":input});
    let last = json!({"capture_id":req.capture_id,"operation_outcome":operation,"execution_outcome":execution,
            "integrity":integrity,"reason":reason,"final_execution_state":frozen,"final_frame":final_frame,"cleanup":cleanup,
            "counters":{"frames":frames,"events":written.events,"bytes":written.complete_bytes,"dropped":dropped}});
    Ok((
        last,
        json!({"status":if completed {"completed"} else if aborted {"interrupted"} else {"failed"},
            "capture_id":req.capture_id, "operation_outcome":operation,"execution_outcome":execution,
            "integrity":integrity,"reason":reason,"f_start":s.first_frame,"f_end":s.frame,"final_frame":final_frame,"frames":frames,
            "events":written.events,"bytes":written.complete_bytes,"physical_bytes":written.physical,"dropped":dropped,"truncated":!completed,
            "wall_ms":s.start.elapsed().as_millis(),"final_execution_state":frozen,"cleanup":cleanup}),
    ))
}

#[cfg(test)]
#[path = "dispatch_recording_tests.rs"]
mod tests;

#[path = "dispatch_recording_np2kai.rs"]
mod np2kai_reset;
