//! Synchronous interpreter dispatch records sealed by native retro_run frame fences.
use super::*;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::recording_capability::RecordingCapability;
use std::time::Instant;

const STRIDE: usize = 200;
const PROFILE: Profile = Profile {
    opcode: "pc98_np2kai_ia32_instruction",
    fence: "pc98_np2kai_ia32_instruction_fence",
    clock: "np2kai.ia32_work",
    page: 256,
    rows: 400_000,
};

const SAVED: Profile = Profile {
    fence: crate::bundle::np2kai_save_boundary::NATIVE_PROFILE_FENCE,
    ..PROFILE
};

const RESET_STREAM: Profile = Profile {
    opcode: crate::bundle::np2kai_reset_stream::BLOCK,
    fence: crate::bundle::np2kai_reset_stream::FRAME,
    clock: crate::bundle::np2kai_reset_stream::DOMAIN,
    page: 32,
    ..PROFILE
};

const LAUNCH: Profile = Profile {
    fence: crate::bundle::np2kai_launch::FENCE,
    ..PROFILE
};

pub(super) fn capability(
    fixed_rtc: bool,
    saved: bool,
    launch: bool,
    reset_stream: bool,
) -> Np2kaiResult<RecordingCapability> {
    let mut profiles = vec![PROFILE];
    if saved {
        profiles.push(SAVED);
    }
    if fixed_rtc && launch {
        profiles.push(LAUNCH);
        if reset_stream {
            profiles.push(RESET_STREAM);
        }
    }
    let mut cap = archive::profiles_capability(&profiles, 400_004, 512 * 1024 * 1024, 120_000)
        .map_err(map_error)?;
    if fixed_rtc {
        use crate::live::recording_capability::{
            RecordingCapabilityOrigin, RecordingRepeatabilityCapability,
        };
        if launch {
            cap.origins
                .push(RecordingCapabilityOrigin::LaunchFirstInstruction);
        }
        if saved {
            cap.origins
                .push(RecordingCapabilityOrigin::ExternalSaveAlignment);
        }
        cap.repeatability = Some(RecordingRepeatabilityCapability {
            profile: crate::launch::np2kai::REPEATABLE_PROFILE_ID.into(),
            conditions_sha256: crate::launch::np2kai::REPEATABLE_CONDITIONS_SHA256.into(),
            origins: vec![RecordingCapabilityOrigin::NextFrameBoundary],
            requires_input_movie: false,
        });
        cap.revision = cap
            .computed_revision()
            .map_err(|e| Np2kaiError::Core(e.to_string()))?;
        cap.validate(
            &crate::event_contracts::EventContractRegistry::builtin()
                .map_err(|e| Np2kaiError::Core(e.to_string()))?,
        )
        .map_err(|e| Np2kaiError::Core(e.to_string()))?;
    }
    Ok(cap)
}

fn map_error(error: archive::Error) -> Np2kaiError {
    match error {
        archive::Error::Invalid(message) => Np2kaiError::BadParams(message),
        archive::Error::Cancelled => Np2kaiError::Cancelled,
        other => Np2kaiError::Core(other.to_string()),
    }
}

impl Np2kaiHost {
    pub(super) fn recording_methods(&self, value: &mut Value) {
        value["methods"]
            .as_array_mut()
            .expect("method list")
            .push(json!("record_window"));
        if self.fixed_rtc && self.api.marked.is_some() {
            value["methods"].as_array_mut().unwrap().extend([
                json!("save_state_marked"),
                json!("calibrate_saved_dispatch"),
            ]);
        }
        value["capability_notes"]["implemented_methods"] = value["methods"].clone();
    }

    pub(super) fn record_window(&mut self, value: &Value) -> Np2kaiResult<Value> {
        let req: archive::Window = serde_json::from_value(value.clone())
            .map_err(|e| Np2kaiError::BadParams(e.to_string()))?;
        let cap = self
            .recording
            .as_ref()
            .ok_or_else(|| Np2kaiError::BadState("recording unavailable".into()))?;
        let from_launch = req.origin
            == crate::bundle::recording_manifest::RecordingOrigin::LaunchFirstInstruction;
        let packed = req.selects(RESET_STREAM.opcode) || req.selects(RESET_STREAM.fence);
        let profile = if packed {
            if !self.fixed_rtc
                || req.save_start.is_some()
                || req.poll_replay.is_some()
                || req.profile_index(&[RESET_STREAM]).is_err()
                || ![
                    RESET_STREAM.opcode,
                    RESET_STREAM.fence,
                    "frame_boundary",
                    "frame_completed",
                ]
                .iter()
                .all(|c| req.selects(c))
            {
                return Err(Np2kaiError::BadParams(
                    "reset-edge archive requires a fixed cold or frame scope".into(),
                ));
            }
            &RESET_STREAM
        } else if from_launch {
            &LAUNCH
        } else if req.save_start.is_some() {
            &SAVED
        } else {
            &PROFILE
        };
        if (from_launch || req.save_start.is_some())
            && ![
                "frame_boundary",
                "frame_completed",
                profile.fence,
                profile.opcode,
            ]
            .iter()
            .all(|id| req.selects(id))
        {
            return Err(Np2kaiError::BadParams("PC-98 initial or marked recordings require the complete calibrated instruction and frame profile".into()));
        }
        if [PROFILE.fence, SAVED.fence, LAUNCH.fence]
            .iter()
            .any(|id| *id != profile.fence && req.selects(id))
        {
            return Err(Np2kaiError::BadParams(
                "NP2kai fence class differs from the requested origin".into(),
            ));
        }
        if from_launch && !packed {
            req.profile_index(&[LAUNCH]).map_err(map_error)?;
        }
        req.validate(profile, cap, self.launch_id.as_deref())
            .map_err(map_error)?;
        if self.recording_media_changed
            || req.content_identity.sha1.as_deref() != Some(&self.content_sha1)
            || req.content_identity.sha256.as_deref() != Some(&self.content_sha256)
            || req.content_identity.bytes != self.content_size
        {
            return Err(Np2kaiError::BadState(
                "recording requires the original managed HDI mount".into(),
            ));
        }
        self.require_frozen("record_window")?;
        self.ensure_initialized()?;
        if self.current_hdd_bytes().as_deref() != Some(path_cstring(&self.content_path)?.as_bytes())
        {
            return Err(Np2kaiError::BadState(
                "native hdd0 path differs from launch".into(),
            ));
        }
        if !self.breakpoints.is_empty()
            || self.tracing
            || unsafe { (self.api.debug_stop_requested)() } != 0
        {
            return Err(Np2kaiError::BadState(
                "recording requires a frozen CPU without active debug hooks".into(),
            ));
        }
        let api = self
            .api
            .record
            .ok_or_else(|| Np2kaiError::BadState("native recording ABI unavailable".into()))?;
        let pad = opna::Recording::select(self.api.opna, &req)?;
        let progress = self.recording_progress.clone();
        let cancel = self.request_cancellation.clone();
        let mut producer = Producer {
            host: self,
            api,
            deadline: None,
            profile,
            pad,
            expected_row: None,
            save_sha: None,
        };
        let (last, result) =
            archive::record(&mut producer, &req, progress, cancel).map_err(map_error)?;
        self.last_recording = Some(last);
        Ok(result)
    }
}

struct Producer<'a> {
    host: &'a mut Np2kaiHost,
    api: RecordApi,
    deadline: Option<Instant>,
    profile: &'static Profile,
    pad: Option<opna::Recording>,
    expected_row: Option<String>,
    save_sha: Option<String>,
}

fn fence(values: &[u64], frame: u64) -> archive::Result<Fence> {
    if values[0] != frame || values[1] == 0 {
        return Err(archive::protocol(
            "NP2kai native frame or epoch differs from the frontend",
        ));
    }
    Ok(Fence {
        frame,
        epoch: values[1],
        ordinal: values[2],
        tick: values[3],
    })
}

impl Source<STRIDE> for Producer<'_> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn selected_profile(&self) -> &'static Profile {
        self.profile
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        let mut v = json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing});
        if self.profile.fence == LAUNCH.fence {
            v["entry_pc"] = json!(0x000f_fff0);
            v["initial_partial_frame"] = json!(!closing);
        }
        if let Some(sha) = &self.save_sha {
            v["save_sha256"] = json!(sha);
        }
        Ok(v)
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        let mut values = [0; 4];
        let launch = self
            .api
            .launch
            .ok_or_else(|| archive::protocol("cold decoder origin unavailable"))?;
        if unsafe { launch(0, values.as_mut_ptr(), 4) } != 1
            || values[0] != 0
            || values[2] != 0
            || values[3] != 0
        {
            return Err(archive::protocol(
                "initial PC-98 reset vector is no longer pristine",
            ));
        }
        fence(&values, self.frame()?)
    }
    fn restore_position(
        &mut self,
        save: &crate::bundle::save_start::SaveStartInput,
        _plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> archive::Result<Fence> {
        let bytes = save.acquire().map_err(archive::protocol)?;
        let (marker, raw) =
            crate::bundle::np2kai_save_boundary::unpack(&bytes, true).map_err(archive::protocol)?;
        if serde_json::to_value(&marker).map_err(archive::protocol)?
            != serde_json::to_value(&save.declaration.alignment).map_err(archive::protocol)?
        {
            return Err(archive::protocol(
                "declared NP2kai boundary differs from checked marker",
            ));
        }
        let open = self
            .host
            .restore_marked(&marker, raw)
            .map_err(archive::protocol)?;
        self.expected_row = marker.first_row_le;
        self.save_sha = Some(save.declaration.sha256.clone());
        let actual = self.start(open)?;
        if actual != open {
            return Err(archive::protocol("marked NP2kai recording arm moved"));
        }
        Ok(open)
    }
    fn acquired_replay(&self) -> bool {
        self.pad.as_ref().is_some_and(|p| p.acquired_replay)
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        self.pad.as_ref()?.cursor()
    }
    fn response_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: archive::ResponsePosition,
        last: archive::ResponsePosition,
    ) -> archive::Result<VecDeque<archive::DispatchSideEvent>> {
        self.pad
            .as_mut()
            .ok_or_else(|| archive::protocol("OPNA read source unavailable"))?
            .events(open, close, first, last)
    }
    fn complete_inputs(&self) -> archive::Result<()> {
        if let Some(p) = &self.pad {
            p.complete()?;
        }
        if self.expected_row.is_some() {
            return Err(archive::protocol(
                "saved interval has no calibrated actual dispatch",
            ));
        }
        Ok(())
    }
    fn frame(&mut self) -> archive::Result<u64> {
        if !self.host.frozen {
            return Err(archive::protocol("NP2kai scheduler is running"));
        }
        Ok(self.host.frame)
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let mut values = [0; 4];
        match unsafe { (self.api.position)(values.as_mut_ptr(), 4) } {
            1 => Ok(Some(fence(&values, self.frame()?)?)),
            0 => Ok(None),
            code => Err(archive::protocol(format!(
                "NP2kai record position failed ({code})"
            ))),
        }
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let mut values = [0; 4];
        let result = if (self.profile.fence == LAUNCH.fence
            || self.profile.opcode == RESET_STREAM.opcode)
            && open.frame == 0
        {
            let launch = self
                .api
                .launch
                .ok_or_else(|| archive::protocol("cold decoder origin unavailable"))?;
            unsafe { launch(PROFILE.rows as u32, values.as_mut_ptr(), 4) }
        } else {
            unsafe { (self.api.start)(open.frame, PROFILE.rows as u32, values.as_mut_ptr(), 4) }
        };
        if result != 1 {
            return Err(archive::protocol("NP2kai refused the opening fence"));
        }
        if self.profile.opcode == RESET_STREAM.opcode
            && self
                .api
                .reset_enable
                .is_none_or(|enable| unsafe { enable() } != 1)
        {
            return Err(archive::protocol("native reset-edge interval refused"));
        }
        let armed = fence(&values, self.frame()?)?;
        if let Some(p) = &mut self.pad {
            p.start(armed)?;
        }
        Ok(armed)
    }
    fn step(&mut self) -> archive::Result<()> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(archive::Error::Deadline);
        }
        if !self.host.run_one_frame().map_err(archive::protocol)? {
            return Err(archive::protocol(
                "NP2kai frame interrupted before its video boundary",
            ));
        }
        Ok(())
    }
    fn reset_edge(&mut self) -> archive::Result<Option<[u64; 14]>> {
        let mut edge = [0; 14];
        let get = self
            .api
            .reset_edge
            .ok_or_else(|| archive::protocol("CPU_RESETREQ ABI unavailable"))?;
        match unsafe { get(edge.as_mut_ptr(), 14) } {
            0 => Ok(None),
            1 => Ok(Some(edge)),
            _ => Err(archive::protocol("incomplete CPU_RESETREQ observations")),
        }
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let mut values = [0; 5];
        match unsafe { (self.api.finish)(values.as_mut_ptr(), 5) } {
            1 => Ok((fence(&values, self.frame()?)?, values[4])),
            -2 => Err(archive::Error::Loss("NP2kai native dispatch loss".into())),
            code => Err(archive::protocol(format!(
                "NP2kai record finish failed ({code})"
            ))),
        }
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        if count == 0
            || count > PROFILE.page
            || offset
                .checked_add(count)
                .is_none_or(|end| end > PROFILE.rows)
        {
            return Err(archive::protocol(
                "NP2kai record page outside native bounds",
            ));
        }
        let mut page = vec![0; count as usize * STRIDE];
        let written = unsafe {
            (self.api.part)(
                offset as u32,
                count as u32,
                page.as_mut_ptr(),
                page.len() as u32,
            )
        };
        if written != count as i32 {
            return Err(archive::protocol("NP2kai incomplete native dispatch page"));
        }
        if let Some(expected) = self.expected_row.take() {
            if offset != 0 || page[..8] != [0; 8] || hex::encode(&page[8..STRIDE]) != expected {
                return Err(archive::protocol(
                    "first restored NP2kai dispatch differs from independent calibration",
                ));
            }
        }
        Ok(page)
    }
    fn decode(row: &[u8; STRIDE], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        decode(row, epoch, ordinal)
    }
    fn clear(&mut self) -> archive::Result<()> {
        if unsafe { (self.api.clear)() } != 1 {
            return Err(archive::protocol("NP2kai native recorder release failed"));
        }
        Ok(())
    }
    fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        let result = self.clear().and_then(|()| self.frame());
        if result.is_err() {
            self.host.control_unverified = true;
        }
        result
    }
}

fn decode(row: &[u8; STRIDE], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
    crate::live::ia32_dispatch::decode(row, epoch, ordinal, 3, true)
}
#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
