//! Native R4300 dispatch intervals sealed at the rendered RSP task callback.
use super::*;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::recording_capability::RecordingCapability;

const STRIDE: usize = 700;
const PROFILE: Profile = Profile {
    opcode: "n64_r4300_instruction",
    fence: "n64_r4300_instruction_fence",
    clock: "mupen64plus.interpreter_count",
    rows: 500_000,
    page: 256,
};

const LAUNCH_PROFILE: Profile = Profile {
    fence: "n64_r4300_launch_fence",
    ..PROFILE
};

pub(super) const BLOCK_PROFILE: Profile = Profile {
    opcode: "n64_r4300_instruction_block",
    rows: 32_000_000,
    ..PROFILE
};
const VI_PROFILE: Profile = Profile {
    fence: "n64_r4300_vi_fence",
    ..PROFILE
};
const VI_BLOCK: Profile = Profile {
    fence: VI_PROFILE.fence,
    ..BLOCK_PROFILE
};
const BLOCK_LAUNCH: Profile = Profile {
    fence: LAUNCH_PROFILE.fence,
    ..BLOCK_PROFILE
};

pub(super) struct CompactFrame {
    pub(super) budget: u32,
    pub(super) count: u64,
}
#[derive(Clone, Copy)]
pub(super) struct BlockExports {
    launch: unsafe extern "C" fn(u32, u32, *mut u64, u32) -> c_int,
    start: unsafe extern "C" fn(u64, u32, u32, *mut u64, u32) -> c_int,
    part: unsafe extern "C" fn(u32, *mut u8, u32) -> c_int,
}
impl BlockExports {
    unsafe fn load(h: *mut c_void) -> Option<Self> {
        Some(Self {
            launch: symbol(h, b"DebugEmucapTraceBlockLaunch\0").ok()?,
            start: symbol(h, b"DebugEmucapTraceBlockStart\0").ok()?,
            part: symbol(h, b"DebugEmucapTraceBlockPart\0").ok()?,
        })
    }
}
#[derive(Clone, Copy)]
pub(super) struct Exports {
    pub(super) blocks: Option<BlockExports>,
    pub(super) launch: Option<unsafe extern "C" fn(u32, *mut u64, u32) -> c_int>,
    pub(super) pi_dma: Option<pi_dma::Exports>,
    restored: Option<unsafe extern "C" fn(u32, *mut u64, u32) -> c_int>,
    restored_row: Option<unsafe extern "C" fn(*mut u8, u32) -> c_int>,
    pub(super) boundary_domain: Option<unsafe extern "C" fn() -> c_int>,
    version: unsafe extern "C" fn() -> c_int,
    position: unsafe extern "C" fn(*mut u64, u32) -> c_int,
    start: unsafe extern "C" fn(u64, u32, *mut u64, u32) -> c_int,
    finish: unsafe extern "C" fn(*mut u64, u32) -> c_int,
    part: unsafe extern "C" fn(u32, u32, *mut u8, u32) -> c_int,
    clear: unsafe extern "C" fn() -> c_int,
}
impl Exports {
    pub(super) fn supports_restore(self) -> bool {
        self.restored.is_some() && self.restored_row.is_some()
    }

    pub(super) unsafe fn load(handle: *mut c_void) -> N64Result<Option<Self>> {
        let Ok(version) = symbol(handle, b"DebugEmucapTraceVersion\0") else {
            return Ok(None);
        };
        Ok(Some(Self {
            blocks: BlockExports::load(handle),
            launch: symbol(handle, b"DebugEmucapTraceLaunch\0").ok(),
            pi_dma: pi_dma::Exports::load(handle),
            restored: symbol(handle, b"DebugEmucapTraceRestored\0").ok(),
            restored_row: symbol(handle, b"DebugEmucapTraceRestoredRow\0").ok(),
            boundary_domain: symbol(handle, b"DebugEmucapTraceBoundaryDomain\0").ok(),
            version,
            position: symbol(handle, b"DebugEmucapTracePosition\0")?,
            start: symbol(handle, b"DebugEmucapTraceStart\0")?,
            finish: symbol(handle, b"DebugEmucapTraceFinish\0")?,
            part: symbol(handle, b"DebugEmucapTracePart\0")?,
            clear: symbol(handle, b"DebugEmucapTraceClear\0")?,
        }))
    }
}
pub(super) fn map_archive(e: archive::Error) -> N64Error {
    match e {
        archive::Error::Invalid(s) => N64Error::BadParams(s),
        archive::Error::Cancelled => N64Error::Cancelled,
        other => N64Error::BadState(other.to_string()),
    }
}
pub(super) fn capability(
    external: bool,
    dma: bool,
    entry: bool,
    compact: bool,
) -> N64Result<RecordingCapability> {
    let mut cap = archive::profiles_capability(
        std::slice::from_ref(&PROFILE),
        500_004,
        1024 * 1024 * 1024,
        120_000,
    )
    .map_err(map_archive)?;
    let registry = crate::event_contracts::EventContractRegistry::builtin()
        .map_err(|e| N64Error::BadState(e.to_string()))?;
    if entry {
        cap.origins.push(
            crate::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction,
        );
    }
    for id in ["n64_joybus_response", "n64_joybus_fence"]
        .into_iter()
        .chain(entry.then_some(LAUNCH_PROFILE.fence))
        .chain(compact.then_some(BLOCK_PROFILE.opcode))
        .chain(
            dma.then_some([pi_dma::COPY, pi_dma::FENCE])
                .into_iter()
                .flatten(),
        )
    {
        let c = registry
            .get(id)
            .map_err(|e| N64Error::BadState(e.to_string()))?;
        cap.event_classes.push(
            serde_json::from_value(json!({"id":id,"contract_sha256":c.contract_sha256,
              "clock_domains":[c.clock_domain],"exact":true}))
            .map_err(|e| N64Error::BadState(e.to_string()))?,
        );
    }
    if external {
        cap.poll_replay = Some(crate::bundle::recording_manifest::PollReplayFormat::N64Port0V1);
        cap.poll_replay_origins = vec![
            crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment,
        ];
        cap.origins.push(
            crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment,
        );
    }
    cap.revision = cap
        .computed_revision()
        .map_err(|e| N64Error::BadState(e.to_string()))?;
    cap.validate(&registry)
        .map_err(|e| N64Error::BadState(e.to_string()))?;
    Ok(cap)
}
pub(super) fn vi_capability() -> N64Result<RecordingCapability> {
    use crate::live::recording_capability::{RecordingCapabilityOrigin, RecordingCapabilityUnit};
    archive::profiles_capability_at(
        &[VI_PROFILE, VI_BLOCK],
        500_004,
        1024 * 1024 * 1024,
        120_000,
        RecordingCapabilityOrigin::NextVerticalInterrupt,
        RecordingCapabilityUnit::VerticalInterrupts,
    )
    .map_err(map_archive)
}

fn fence(fields: &[u64]) -> Fence {
    Fence {
        frame: fields[0],
        epoch: fields[1],
        ordinal: fields[2],
        tick: fields[3],
    }
}
fn native(label: &str, rc: c_int) -> archive::Error {
    archive::protocol(format!("{label} returned {rc}"))
}
impl Mupen64PlusHost {
    pub(super) fn cold_entry(&self, limit: u32) -> Option<[u64; 5]> {
        // CoreDoCommand(RESET) only schedules work. Once requested this generation
        // no longer represents an untouched cold launch, even before the job executes.
        if self.next_reset_seq != 1 {
            return None;
        }
        let read = self.api.trace?.launch?;
        let mut f = [0; 5];
        if unsafe { read(limit, f.as_mut_ptr(), 5) } != 1 {
            return None;
        }
        let source = self
            .recording_identity
            .as_ref()?
            .fetch_source(0x1000_0040, f[4])?;
        (f[0] == 0 && f[1] > 0 && f[2] == 0 && f[3] == 0 && source["matches_image"] == true)
            .then_some(f)
    }

    pub(super) fn restored_dispatch(
        &self,
    ) -> N64Result<Option<crate::bundle::r4300_save_boundary::R4300Boundary>> {
        let Some(read) = self.api.trace.and_then(|t| t.restored_row) else {
            return Ok(None);
        };
        let Some(content) = self
            .recording_identity
            .as_ref()
            .and_then(|r| r.content.sha256.as_deref())
        else {
            return Ok(None);
        };
        let mut row = [0; STRIDE];
        match unsafe { read(row.as_mut_ptr(), STRIDE as u32) } {
            0 => Ok(None),
            1 => {
                let (tick, payload) =
                    <Self as Source<STRIDE>>::decode(&row, 0, 0).map_err(map_archive)?;
                crate::bundle::r4300_save_boundary::R4300Boundary::from_dispatch(
                    content, tick, &payload,
                )
                .map(Some)
                .map_err(|e| N64Error::BadState(e.to_string()))
            }
            rc => Err(map_archive(native("R4300 restored row", rc))),
        }
    }
    fn recording_boundary_count(&self) -> u64 {
        if self.trace_on_vi {
            VI_COUNT.load(Ordering::Acquire)
        } else {
            self.public_frame()
        }
    }
    pub(super) fn records_rsp(&self) -> bool {
        self.rsp_profile.is_some()
            && self.recording_ready()
            && (!self.trace_on_vi
                || self.recording.as_ref().is_some_and(|cap| {
                    cap.default_event_classes
                        .iter()
                        .any(|id| id == crate::bundle::n64_rsp_clock::VI_FENCE)
                }))
    }
    pub(super) fn recording_ready(&self) -> bool {
        self.recording_identity.is_some()
            && self.recording.is_some()
            && self.api.trace.is_some_and(|api| unsafe {
                (api.version)() == 1
                    && (!self.trace_on_vi || api.boundary_domain.is_some_and(|read| read() == 1))
            })
    }
    pub(super) fn record_window(&mut self, p: &Value) -> N64Result<Value> {
        if !self.recording_ready() {
            return Err(N64Error::BadState(
                "pinned R4300 interpreter recording is unavailable".into(),
            ));
        }
        let req: archive::Window =
            serde_json::from_value(p.clone()).map_err(|e| N64Error::BadParams(e.to_string()))?;
        let launch = req.origin
            == crate::bundle::recording_manifest::RecordingOrigin::LaunchFirstInstruction;
        let compact = req.selects(BLOCK_PROFILE.opcode);
        let vi_origin =
            req.origin == crate::bundle::recording_manifest::RecordingOrigin::NextVerticalInterrupt;
        if vi_origin != self.trace_on_vi
            || (vi_origin
                && (!req.selects(VI_PROFILE.fence)
                    || !req.selects("frame_completed")
                    || compact == req.selects(PROFILE.opcode)))
        {
            return Err(N64Error::BadParams(
                "select a full R4300 trace and VI fence for the VI recording origin".into(),
            ));
        }
        let profile = match (compact, launch) {
            (true, false) if vi_origin => &VI_BLOCK,
            (false, false) if vi_origin => &VI_PROFILE,
            (true, true) => &BLOCK_LAUNCH,
            (true, false) => &BLOCK_PROFILE,
            (false, true) => &LAUNCH_PROFILE,
            (false, false) => &PROFILE,
        };
        if compact
            && (self.api.trace.and_then(|t| t.blocks).is_none()
                || req.save_start.is_some()
                || req.selects(PROFILE.opcode)
                || req.selects("n64_joybus_response")
                || req.selects(pi_dma::COPY)
                || !req.selects("frame_completed")
                || !req.selects(profile.fence))
        {
            return Err(N64Error::BadParams(
                "select compact R4300 blocks with their frame or launch fence".into(),
            ));
        }
        if launch != req.selects(LAUNCH_PROFILE.fence)
            || (launch
                && (!self.entry_requested
                    || req.selects(PROFILE.fence)
                    || req.selects("n64_joybus_response")
                    || req.selects(pi_dma::COPY)
                    || !req.selects(profile.opcode)
                    || !req.selects("frame_completed")))
        {
            return Err(N64Error::BadParams(
                "select the four R4300 cold-launch classes at launch_first_instruction".into(),
            ));
        }
        req.validate(
            profile,
            self.recording.as_ref().unwrap(),
            self.launch_id.as_deref(),
        )
        .map_err(map_archive)?;
        let content = &self.recording_identity.as_ref().unwrap().content;
        if req.content_identity.sha1 != content.sha1
            || req.content_identity.sha256 != content.sha256
            || req.content_identity.bytes != content.bytes
        {
            return Err(N64Error::BadState(
                "recording content does not match loaded N64 image".into(),
            ));
        }
        self.require_frozen("record_window")?;
        self.drain_debug_update()?;
        if !self.debug_events.is_empty() {
            return Err(N64Error::BadState(
                "recording requires drained R4300 breakpoint events".into(),
            ));
        }
        if let Some(save) = &req.save_start {
            save.declaration
                .validate()
                .map_err(|e| N64Error::BadParams(e.to_string()))?;
            if !save
                .declaration
                .r4300()
                .is_some_and(|a| req.content_identity.sha256.as_ref() == Some(&a.content_sha256))
                || [
                    PROFILE.opcode,
                    PROFILE.fence,
                    "frame_boundary",
                    "frame_completed",
                ]
                .into_iter()
                .any(|id| !req.selects(id))
            {
                return Err(N64Error::BadParams(
                    "R4300 save requires its original cartridge and full CPU trace".into(),
                ));
            }
            self.require_no_pending_poll_replay()?;
            if req.poll_replay.is_some() && self.input_baseline.is_some() {
                return Err(N64Error::BadState("scoped N64 input is active".into()));
            }
        }
        let joint = req.selects("n64_joybus_response");
        if joint != req.selects("n64_joybus_fence")
            || (joint && (!req.selects(PROFILE.opcode) || !req.selects("frame_completed")))
        {
            return Err(N64Error::BadParams(
                "select both Joybus classes with fenced R4300 instructions".into(),
            ));
        }
        let dma = req.selects(pi_dma::COPY);
        if dma != req.selects(pi_dma::FENCE)
            || (dma
                && (joint
                    || req.save_start.is_some()
                    || !req.selects(PROFILE.opcode)
                    || !req.selects("frame_completed")))
        {
            return Err(N64Error::BadParams(
                "PI DMA needs both classes with a next-frame fenced CPU trace".into(),
            ));
        }
        let enabled = dma
            .then(|| self.api.trace.unwrap().pi_dma.unwrap().arm())
            .transpose()?;
        self.launch_trace = if launch {
            Some((
                self.cold_entry(0).ok_or_else(|| {
                    N64Error::BadState("cold HLE entry already consumed or media mismatch".into())
                })?[4],
                req.event_limit().min(PROFILE.rows) as u32,
            ))
        } else {
            None
        };
        self.compact_trace = compact.then_some(CompactFrame {
            budget: req.byte_limit().clamp(1, 256 * 1024 * 1024) as u32,
            count: 0,
        });
        self.pi_dma_active = dma;
        let _probe = joint.then(|| {
            poll::CaptureProbe::arm(self.api.debug_last_dispatch, self.api.core_poll_position)
        });
        let result = archive::record(
            self,
            &req,
            self.recording_progress.clone(),
            self.request_cancellation.clone(),
        );
        self.compact_trace = None;
        self.pi_dma_active = false;
        self.launch_trace = None;
        drop(enabled);
        let (last, terminal) = result.map_err(map_archive)?;
        self.last_recording = Some(last);
        Ok(terminal)
    }
}
impl Source<STRIDE> for Mupen64PlusHost {
    fn restore_position(
        &mut self,
        start: &crate::bundle::save_start::SaveStartInput,
        plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> archive::Result<Fence> {
        let save = &start.declaration;
        let loaded = self.load_state(&json!({"path":start.path,"expected_sha256":save.sha256,"expected_bytes":save.bytes}), true).map_err(archive::protocol)?;
        if loaded["sha256"] != save.sha256 || loaded["bytes"] != save.bytes {
            return Err(archive::protocol(
                "external save identity differs at native restore",
            ));
        }
        if save.alignment_frames == 1 {
            <Self as Source<STRIDE>>::step(self)?;
            let opening = self
                .position()?
                .ok_or_else(|| archive::protocol("alignment missed rendered RSP fence"))?;
            poll::begin_recording_replay(plan, opening.epoch)?;
            return Ok(opening);
        }
        let arm = self
            .api
            .trace
            .and_then(|t| t.restored)
            .ok_or_else(|| archive::protocol("missing native restore fence"))?;
        let mut f = [0; 4];
        let rc = unsafe { arm(PROFILE.rows as u32, f.as_mut_ptr(), 4) };
        if rc != 1 || f[2] != 0 {
            return Err(native("R4300 untouched ordinal-zero restore fence", rc));
        }
        let opening = fence(&f);
        poll::begin_recording_replay(plan, opening.epoch)?;
        Ok(opening)
    }
    fn complete_inputs(&self) -> archive::Result<()> {
        poll::complete_recording_replay()
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        if self.pi_dma_active {
            return Some(self.api.trace.unwrap().pi_dma.unwrap().cursor());
        }
        let count = poll::capture_cursor()?;
        let mut tick = 0;
        let epoch = unsafe { (self.api.core_poll_position)(&mut tick) };
        Some(archive::ResponsePosition { count, tick, epoch })
    }
    fn response_events(
        &mut self,
        opening: Fence,
        closing: Fence,
        first: archive::ResponsePosition,
        last: archive::ResponsePosition,
    ) -> archive::Result<VecDeque<archive::DispatchSideEvent>> {
        if self.pi_dma_active {
            return self
                .api
                .trace
                .unwrap()
                .pi_dma
                .unwrap()
                .events(opening, closing, first, last);
        }
        poll::capture_events(opening, closing, first, last)
    }
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn selected_profile(&self) -> &'static Profile {
        if self.trace_on_vi {
            return if self.compact_trace.is_some() {
                &VI_BLOCK
            } else {
                &VI_PROFILE
            };
        }
        if self.compact_trace.is_some() {
            if self.launch_trace.is_some() {
                &BLOCK_LAUNCH
            } else {
                &BLOCK_PROFILE
            }
        } else if self.launch_trace.is_some() {
            &LAUNCH_PROFILE
        } else {
            &PROFILE
        }
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        let f = self
            .cold_entry(0)
            .ok_or_else(|| archive::protocol("missing cold launch stop"))?;
        Ok(fence(&f))
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        let mut v = json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing});
        if let Some((opcode, _)) = self.launch_trace {
            v["entry_opcode"] = json!(opcode);
        }
        Ok(v)
    }
    fn frame(&mut self) -> archive::Result<u64> {
        self.require_frozen("recording frame")
            .map_err(archive::protocol)?;
        Ok(self.recording_boundary_count())
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let mut f = [0; 4];
        let rc = unsafe { (self.api.trace.unwrap().position)(f.as_mut_ptr(), 4) };
        match rc {
            0 => Ok(None),
            1 if self.frame_paused
                && frame_gate_is_blocked()
                && self.recording_boundary_count() == f[0] =>
            {
                Ok(Some(fence(&f)))
            }
            other => Err(native("R4300 trace position or frame park mismatch", other)),
        }
    }
    fn start(&mut self, opening: Fence) -> archive::Result<Fence> {
        if let Some(compact) = &mut self.compact_trace {
            compact.count = 0;
            let abi = self.api.trace.unwrap().blocks.unwrap();
            let mut f = [0u64; 5];
            let cap = BLOCK_PROFILE.rows as u32;
            let rc = if opening.frame == 0 && self.launch_trace.is_some() {
                let rc = unsafe { (abi.launch)(cap, compact.budget, f.as_mut_ptr(), 5) };
                if rc == 1 && self.launch_trace.map(|x| x.0) != Some(f[4]) {
                    return Err(archive::protocol("cold block entry opcode changed"));
                }
                rc
            } else {
                unsafe { (abi.start)(opening.frame, cap, compact.budget, f.as_mut_ptr(), 4) }
            };
            if rc != 1 {
                return Err(native("R4300 block start", rc));
            }
            return Ok(fence(&f));
        }
        if let Some((opcode, capacity)) = self.launch_trace.filter(|_| opening.frame == 0) {
            let f = self
                .cold_entry(capacity)
                .ok_or_else(|| archive::protocol("cold launch arm failed"))?;
            if f[4] != opcode {
                return Err(archive::protocol("cold launch opcode changed"));
            }
            return Ok(fence(&f));
        }
        let mut f = [0; 4];
        let rc = unsafe {
            (self.api.trace.unwrap().start)(opening.frame, PROFILE.rows as u32, f.as_mut_ptr(), 4)
        };
        if rc != 1 {
            return Err(native("R4300 trace start", rc));
        }
        Ok(fence(&f))
    }
    fn step(&mut self) -> archive::Result<()> {
        let result = self
            .step_with_frame_gate(
                &json!({"count":1,"cpu":"r4300"}),
                if self.trace_on_vi {
                    FrameGateTrigger::NextVi
                } else {
                    FrameGateTrigger::NextFrame
                },
            )
            .map_err(archive::protocol)?;
        if result["status"] != "completed" {
            return Err(archive::protocol(format!(
                "R4300 recording boundary step interrupted: {}",
                result["reason"]
            )));
        }
        Ok(())
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let mut f = [0; 5];
        let rc = unsafe { (self.api.trace.unwrap().finish)(f.as_mut_ptr(), 5) };
        match rc {
            1 => {
                if let Some(b) = &mut self.compact_trace {
                    let abi = self.api.trace.unwrap().blocks.unwrap();
                    let n = unsafe { (abi.part)(0, std::ptr::null_mut(), 0) };
                    b.count = u64::try_from(n).map_err(|_| native("R4300 block count", n))?;
                }
                Ok((fence(&f), f[4]))
            }
            -2 => Err(archive::Error::Loss(
                "native R4300 dispatch interval incomplete".into(),
            )),
            other => Err(native("R4300 trace finish", other)),
        }
    }
    fn block_count(&self) -> Option<u64> {
        self.compact_trace.as_ref().map(|c| c.count)
    }
    fn block(&mut self, index: u64) -> archive::Result<Vec<u8>> {
        let abi = self.api.trace.unwrap().blocks.unwrap();
        let mut data = vec![0u8; 24576];
        let i = u32::try_from(index).map_err(archive::protocol)?;
        let n = unsafe { (abi.part)(i, data.as_mut_ptr(), data.len() as u32) };
        if !(708..=24576).contains(&n) {
            return Err(native("R4300 block read", n));
        }
        data.truncate(n as usize);
        Ok(data)
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let mut bytes = vec![0; count as usize * STRIDE];
        let rc = unsafe {
            (self.api.trace.unwrap().part)(
                offset as u32,
                count as u32,
                bytes.as_mut_ptr(),
                bytes.len() as u32,
            )
        };
        if rc != count as c_int {
            return Err(native("R4300 trace page", rc));
        }
        Ok(bytes)
    }
    fn decode(row: &[u8; STRIDE], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        let wide = |i| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
        let word = |i| u32::from_le_bytes(row[i..i + 4].try_into().unwrap());
        if wide(0) != ordinal
            || !matches!(word(28), 0 | 1)
            || !matches!(word(696), 0 | 1)
            || wide(32) != 0
        {
            return Err(archive::protocol(
                "invalid R4300 ordinal, flags or zero register",
            ));
        }
        let mut obj = json!({"ordinal":ordinal,"epoch":epoch,"pc":word(16),"physical_address":word(20),
            "opcode":word(24),"delay_slot":word(28)!=0,"hi":wide(288),"lo":wide(296),
            "fcr0":word(688),"fcr31":word(692),"llbit":word(696)!=0});
        let full_fpr = word(304 + 12 * 4) & (1 << 26) != 0;
        for i in 0..32 {
            obj[format!("r{i}")] = json!(wide(32 + i * 8));
            obj[format!("cp0_{i}")] = json!(word(304 + i * 4));
            let f = wide(432 + i * 8);
            if !full_fpr && f > u32::MAX.into() {
                return Err(archive::protocol(
                    "R4300 FR=0 floating register is wider than 32 bits",
                ));
            }
            obj[format!("f{i}")] = json!(f);
        }
        Ok((wide(8), obj))
    }
    fn clear(&mut self) -> archive::Result<()> {
        let rc = unsafe { (self.api.trace.unwrap().clear)() };
        if rc != 1 {
            return Err(native("R4300 trace clear", rc));
        }
        Ok(())
    }
    fn set_deadline(&mut self, deadline: std::time::Instant) {
        self.recording_deadline = Some(deadline);
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        poll::clear_recording_replay();
        self.recording_deadline = None;
        let result = self.clear().and_then(|()| self.frame());
        if let Err(e) = result {
            let error = self.stop_generation_with_unresolved_effect(
                "recording cleanup",
                &N64Error::BadState(e.to_string()),
            );
            return Err(archive::protocol(error));
        }
        result
    }
}

#[cfg(test)]
#[path = "n64_adapter_recording_tests.rs"]
mod tests;
