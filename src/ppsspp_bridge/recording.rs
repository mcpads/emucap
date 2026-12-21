//! Allegrex interpreter intervals at a parked headless display-start callback.
use super::*;
use crate::bundle::recording_manifest::ContentIdentity;
use crate::bundle::{psp_controller, recording_manifest::PollReplayFormat};
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::recording_capability::RecordingCapability;

const ROW: usize = 888;
const PROFILE: Profile = Profile {
    opcode: "psp_allegrex_instruction",
    fence: "psp_allegrex_instruction_fence",
    clock: "ppsspp.core_timing",
    page: 256,
    rows: 600_000,
};

const SAVE_PROFILE: Profile = Profile {
    fence: crate::bundle::psp_save_boundary::FENCE,
    ..PROFILE
};

const LAUNCH_PROFILE: Profile = Profile {
    fence: "psp_allegrex_launch_fence",
    ..PROFILE
};

const MODULE_PROFILE: Profile = Profile {
    fence: "psp_allegrex_module_launch_fence",
    ..PROFILE
};

pub(super) struct Recording {
    module_map: Option<module_map::ModuleMap>,
    host: Value,
    pub(super) start: Option<Value>,
    pub(super) fixed: bool,
    pub(super) content: ContentIdentity,
    pub(super) cap: RecordingCapability,
}

impl<T: WsTransport> PpssppBridge<T> {
    pub(super) fn enable_recording(&mut self) -> BridgeResult<()> {
        let Some(encoded) =
            std::env::var_os("EMUCAP_PPSSPP_RECORDING_IDENTITY").filter(|v| !v.is_empty())
        else {
            return Ok(());
        };
        let id: Value = serde_json::from_str(
            encoded
                .to_str()
                .ok_or_else(|| BridgeError::BadState("invalid PSP identity".into()))?,
        )
        .map_err(|e| BridgeError::BadState(e.to_string()))?;
        let pin = include_str!("../../adapters/ppsspp/upstream.lock");
        for (field, key) in [
            ("host_source_commit", "PPSSPP_COMMIT"),
            ("host_patchset_sha256", "PPSSPP_PATCHSET_SHA256"),
            ("upstream", "PPSSPP_REPO"),
        ] {
            if !id[field]
                .as_str()
                .is_some_and(|v| pin.lines().any(|s| s.split_once('=') == Some((key, v))))
            {
                return Err(BridgeError::BadState(format!(
                    "PSP identity mismatch: {field}"
                )));
            }
        }
        for field in [
            "host_binary_sha256",
            "runtime_components_sha256",
            "primary_content_sha256",
        ] {
            if !id[field].as_str().is_some_and(|v| {
                v.len() == 64
                    && v.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }) {
                return Err(BridgeError::BadState(format!(
                    "invalid PSP identity: {field}"
                )));
            }
        }
        let path = std::env::var_os("EMUCAP_PPSSPP_BOOT_PATH")
            .map(PathBuf::from)
            .ok_or_else(|| BridgeError::BadState("missing staged PSP boot path".into()))?;
        let (sha1, sha256, bytes) = crate::content_identity::hash_regular_file(&path, u64::MAX)?;
        if id["primary_content_sha256"] != sha256 {
            return Err(BridgeError::BadState("PSP mounted content changed".into()));
        }
        let mut native = self
            .ws
            .call("emucap.allegrexTrace", json!({"command":"available"}))?;
        if native["available"] != true
            || native["interpreter"] != true
            || native["replacements"] != false
            || native["boot_path"].as_str().map(std::path::Path::new) != Some(path.as_path())
        {
            return Err(BridgeError::BadState(
                "PSP guest interpreter is unavailable".into(),
            ));
        }
        let fixed = std::env::var_os("EMUCAP_PPSSPP_RTC_MODE").is_some_and(|v| v == "fixed");
        let controlled =
            std::env::var_os("EMUCAP_PPSSPP_CONTROLLED_START").is_some_and(|v| v == "1");
        if native["rtc_fixed"] != fixed
            || (fixed && (!controlled || !fixed_profile_matches(&native)))
        {
            return Err(BridgeError::BadState(
                "PSP guest RTC profile differs from the managed request".into(),
            ));
        }
        let start = if controlled {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if native["power_on_timeline"] != true
                    || native["frame"] != 0
                    || native["ticks"] != "0"
                    || native["next_ordinal"] != "0"
                    || native["pc"].as_u64().is_none()
                {
                    return Err(BridgeError::BadState(
                        "PSP has already left the pre-first-instruction boundary".into(),
                    ));
                }
                if native["inactive_cpu"] == true {
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    return Err(BridgeError::BadState(
                        "PSP entry CPU park did not complete".into(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(4));
                native = self
                    .ws
                    .call("emucap.allegrexTrace", json!({"command":"available"}))?;
            }
            Some(
                json!({"requested_frozen":true,"controlled":true,"boundary":"pre_first_instruction","pc":native["pc"],"frame":0,"ordinal":0,"tick":0,"epoch":native["clock_epoch"]}),
            )
        } else {
            None
        };
        let module_map = if fixed && controlled {
            module_map::ModuleMap::from_launch(&native, &sha256, bytes)
        } else {
            None
        };
        let profiles: &[Profile] = if module_map.is_some() {
            &[PROFILE, LAUNCH_PROFILE, SAVE_PROFILE, MODULE_PROFILE]
        } else if fixed {
            &[PROFILE, LAUNCH_PROFILE, SAVE_PROFILE]
        } else {
            std::slice::from_ref(&PROFILE)
        };
        let mut cap = archive::profiles_capability(profiles, 600_008, 1536 << 20, 120000)
            .map_err(map_error)?;
        if fixed {
            use crate::live::recording_capability::{
                RecordingCapabilityOrigin, RecordingRepeatabilityCapability,
            };
            cap.origins.extend([
                RecordingCapabilityOrigin::LaunchFirstInstruction,
                RecordingCapabilityOrigin::ExternalSaveAlignment,
            ]);
            cap.repeatability = Some(RecordingRepeatabilityCapability {
                profile: crate::launch::ppsspp::REPEATABLE_PROFILE_ID.into(),
                conditions_sha256: crate::launch::ppsspp::REPEATABLE_CONDITIONS_SHA256.into(),
                origins: vec![
                    RecordingCapabilityOrigin::NextFrameBoundary,
                    RecordingCapabilityOrigin::LaunchFirstInstruction,
                    RecordingCapabilityOrigin::ExternalSaveAlignment,
                ],
                requires_input_movie: false,
            });
            if native["controller_window_version"] == 1 {
                let registry = crate::event_contracts::EventContractRegistry::builtin()
                    .map_err(|e| BridgeError::BadState(e.to_string()))?;
                for id in [psp_controller::EVENT, psp_controller::FENCE] {
                    let class = registry
                        .get(id)
                        .map_err(|e| BridgeError::BadState(e.to_string()))?;
                    cap.event_classes.push(
                        serde_json::from_value(json!({
                            "id":id, "contract_sha256":class.contract_sha256,
                            "clock_domains":[class.clock_domain], "exact":true
                        }))
                        .map_err(|e| BridgeError::BadState(e.to_string()))?,
                    );
                }
                cap.poll_replay = Some(PollReplayFormat::PspControllerV1);
                cap.poll_replay_origins = vec![
                    RecordingCapabilityOrigin::ExternalSaveAlignment,
                    RecordingCapabilityOrigin::NextFrameBoundary,
                ];
            }
            cap.revision = cap
                .computed_revision()
                .map_err(|e| BridgeError::BadState(e.to_string()))?;
            cap.validate(
                &crate::event_contracts::EventContractRegistry::builtin()
                    .map_err(|e| BridgeError::BadState(e.to_string()))?,
            )
            .map_err(|e| BridgeError::BadState(e.to_string()))?;
        }
        self.recording = Some(Recording {
            module_map,
            cap,
            fixed,
            start,
            host: json!({"binary_sha256":id["host_binary_sha256"],"commit":id["host_source_commit"],"patchset_sha256":id["host_patchset_sha256"],"assets_sha256":id["assets_sha256"],"runtime_components_sha256":id["runtime_components_sha256"],"upstream":id["upstream"]}),
            content: ContentIdentity {
                sha1: Some(sha1),
                sha256: Some(sha256),
                bytes,
                path_hint: None,
            },
        });
        Ok(())
    }

    pub(super) fn advertise_recording(&self, value: &mut Value) {
        if let Some(rec) = &self.recording {
            if let Some(start) = &rec.start {
                value["launch_start"] = start.clone();
                value["host_features"] = if rec.fixed {
                    json!(["controlled_start", "repeatable_recording"])
                } else {
                    json!(["controlled_start"])
                };
            }
            value["recording"] = json!(&rec.cap);
            if rec.fixed {
                value["methods"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("load_state_verified"));
            }
            value["host_build"] = rec.host.clone();
            value["input_poll_capability"] = json!({
                "port":0, "domain":"psp_controller_sample", "boundary":"native_ring_publication",
                "clock_domain":"ppsspp.core_timing", "trace_method":"read_input_polls",
                "counter":"epoch_monotonic", "word_bits":32,
                "replay_method":"queue_input_poll_replay", "max_replay":1024, "valid_word_mask":0xf3f9u32,
                "encoding":"PSP digital button bits, active high; replay preserves analog axes and other native bits",
                "selector_encoding":"0=vblank,1=timer", "shared_history_capacity":64
            });
            value["methods"].as_array_mut().unwrap().extend([
                json!("record_window"),
                json!("read_input_polls"),
                json!("queue_input_poll_replay"),
            ]);
        }
    }

    pub(super) fn record_window(&mut self, params: &Value) -> BridgeResult<Value> {
        let rec = self
            .recording
            .as_ref()
            .ok_or_else(|| BridgeError::Unsupported("Allegrex recording".into()))?;
        let req: archive::Window = serde_json::from_value(params.clone())
            .map_err(|e| BridgeError::BadParams(e.to_string()))?;
        let from_launch = req.origin
            == crate::bundle::recording_manifest::RecordingOrigin::LaunchFirstInstruction;
        let mapped = req.selects(MODULE_PROFILE.fence);
        if mapped
            && (!from_launch
                || rec.module_map.is_none()
                || params["event_classes"].as_array().map(Vec::len) != Some(4))
        {
            return Err(BridgeError::BadParams(
                "PSP module map requires a qualified four-class launch window".into(),
            ));
        }
        let module_map = mapped.then(|| rec.module_map.clone()).flatten();
        let selected = if let Some(start) = &req.save_start {
            use crate::bundle::save_start::InstructionBoundary;
            let InstructionBoundary::Allegrex(a) = &start.declaration.alignment else {
                return Err(BridgeError::BadParams(
                    "expected saved Allegrex boundary".into(),
                ));
            };
            if !rec.fixed
                || rec.content.sha256.as_ref() != Some(&a.content_sha256)
                || ![
                    PROFILE.opcode,
                    SAVE_PROFILE.fence,
                    "frame_boundary",
                    "frame_completed",
                ]
                .iter()
                .all(|id| req.selects(id))
            {
                return Err(BridgeError::BadParams(
                    "PSP saved origin needs the matching fixed profile and complete CPU window"
                        .into(),
                ));
            }
            &SAVE_PROFILE
        } else if mapped {
            &MODULE_PROFILE
        } else if from_launch {
            &LAUNCH_PROFILE
        } else {
            &PROFILE
        };
        let controller = req.selects(psp_controller::EVENT) || req.selects(psp_controller::FENCE);
        if controller {
            if from_launch
                || rec.cap.poll_replay != Some(PollReplayFormat::PspControllerV1)
                || !psp_controller::classes(req.save_start.is_some())
                    .iter()
                    .all(|id| req.selects(id))
                || !psp_controller::valid_plan(req.poll_replay.as_ref())
            {
                return Err(BridgeError::BadParams(
                    "incomplete PSP controller recording profile".into(),
                ));
            }
            req.profile_index_with_side_events(
                std::slice::from_ref(selected),
                &[psp_controller::EVENT, psp_controller::FENCE],
            )
            .map_err(map_error)?;
        } else {
            req.profile_index(std::slice::from_ref(selected))
                .map_err(map_error)?;
        }
        if from_launch
            && (!rec.fixed
                || !params["event_classes"]
                    .as_array()
                    .is_some_and(|classes| classes.iter().any(|e| e["id"] == selected.fence)))
        {
            return Err(BridgeError::BadParams(
                "PSP launch origin requires the fixed profile and the first-instruction fence"
                    .into(),
            ));
        }
        let entry_pc = if from_launch {
            Some(
                rec.start
                    .as_ref()
                    .and_then(|s| s["pc"].as_u64())
                    .and_then(|pc| u32::try_from(pc).ok())
                    .ok_or_else(|| BridgeError::BadState("missing controlled boot PC".into()))?,
            )
        } else {
            None
        };
        req.validate(selected, &rec.cap, self.launch_id.as_deref())
            .map_err(map_error)?;
        if req.content_identity.sha256 != rec.content.sha256
            || req.content_identity.sha1 != rec.content.sha1
            || req.content_identity.bytes != rec.content.bytes
        {
            return Err(BridgeError::BadState(
                "PSP recording content mismatch".into(),
            ));
        }
        if !self.bps.is_empty() || !self.events.is_empty() {
            return Err(BridgeError::BadState(
                "PSP recording requires cleared breakpoints and drained stop events".into(),
            ));
        }
        self.ensure_recording_parked()?;
        self.trace_call("controller_idle", json!({}))
            .map_err(map_error)?;
        if from_launch {
            self.launch_position().map_err(map_error)?;
        }
        self.recording_save_sha256 = req
            .save_start
            .as_ref()
            .map(|s| s.declaration.sha256.clone());
        self.controller_recording = controller
            .then(|| controller_recording::ControllerRecording::new(req.poll_replay.clone()));
        self.launch_recording_pc = entry_pc;
        self.recording_module_map = module_map;
        let result = archive::record(
            self,
            &req,
            self.recording_progress.clone(),
            self.request_cancellation.clone().unwrap_or_default(),
        );
        self.controller_recording = None;
        self.launch_recording_pc = None;
        self.recording_module_map = None;
        self.recording_save_sha256 = None;
        self.recording_deadline = None;
        let (last, term) = result.map_err(map_error)?;
        self.last_recording = Some(last);
        Ok(term)
    }

    pub(super) fn load_verified(&mut self, params: &Value) -> BridgeResult<Value> {
        use sha2::{Digest, Sha256};
        let path = required_str(params, "path")?;
        let expected = required_str(params, "expected_sha256")?;
        let media = self
            .recording
            .as_ref()
            .filter(|r| r.fixed)
            .and_then(|r| r.content.sha256.as_ref())
            .ok_or_else(|| {
                BridgeError::Unsupported(
                    "PSP verified load needs the fixed interpreter profile".into(),
                )
            })?;
        let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
            std::path::Path::new(path),
            crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES,
        )?;
        let sha256 = hex::encode(Sha256::digest(&bytes));
        if sha256 != expected {
            return Err(BridgeError::BadParams("PPST SHA-256 mismatch".into()));
        }
        let saved = crate::bundle::psp_save_boundary::Boundary::from_save(&bytes)
            .map_err(|e| BridgeError::BadParams(e.to_string()))?;
        if &saved.content_sha256 != media {
            return Err(BridgeError::BadParams(
                "PPST content SHA-256 mismatch".into(),
            ));
        }
        self.restore_staged_ppst(&bytes)?;
        let f = fence(
            &self
                .trace_call("restored_position", json!({}))
                .map_err(map_error)?,
        )
        .map_err(map_error)?;
        if f.ordinal != 0 || f.frame != u64::from(saved.saved_vblank) || f.tick != saved.tick {
            return Err(BridgeError::BadState(
                "PPST restore boundary differs from the serialized coordinate".into(),
            ));
        }
        Ok(
            json!({"path":path, "state":"frozen", "status":"completed", "sha256":sha256, "bytes":bytes.len()}),
        )
    }

    fn restore_staged_ppst(&mut self, bytes: &[u8]) -> BridgeResult<()> {
        // Keep the private staged copy alive until the CPU-thread load acknowledges the park.
        use std::io::Write;
        let mut staged = tempfile::Builder::new().suffix(".ppst").tempfile()?;
        staged.write_all(bytes)?;
        let path = staged.into_temp_path();
        self.load_state(&json!({"path":path.to_str().ok_or_else(|| BridgeError::BadState("invalid staged PPST path".into()))?}))?;
        Ok(())
    }

    fn check_primary_map(&mut self) -> archive::Result<()> {
        if let Some(expected) = self.recording_module_map.clone() {
            let response = self.trace_call("module_map", json!({}))?;
            let actual = serde_json::from_value(response["primary_module_map"].clone()).ok();
            if actual != Some(expected) {
                return Err(archive::Error::Loss(
                    "primary PSP module left its observed lifetime".into(),
                ));
            }
        }
        Ok(())
    }

    fn ensure_recording_parked(&mut self) -> BridgeResult<()> {
        let state = self.ws.call("emucap.frameStep.capability", json!({}))?;
        if state["inactive_cpu"] != true || state["memory_park_version"] != 1 {
            return Err(BridgeError::BadState("PSP CPU has not parked".into()));
        }
        Ok(())
    }

    pub(super) fn trace_call(
        &mut self,
        command: &str,
        mut params: Value,
    ) -> archive::Result<Value> {
        params["command"] = json!(command);
        let budget = self
            .recording_deadline
            .map(|t| t.saturating_duration_since(std::time::Instant::now()))
            .unwrap_or(Duration::from_secs(2));
        if budget.is_zero() {
            return Err(archive::Error::Deadline);
        }
        self.ws
            .call_with_timeout(
                "emucap.allegrexTrace",
                params,
                budget.min(Duration::from_secs(8)),
            )
            .map_err(archive::protocol)
    }
}

pub(super) fn fixed_profile_matches(native: &Value) -> bool {
    native["rtc_fixed"] == true
        && native["rtc_base_seconds"] == 946684800
        && native["rtc_base_microseconds"] == 0
        && native["system_timezone_minutes"] == 0
        && native["system_dst"] == false
        && native["rtc_conditions_sha256"] == crate::launch::ppsspp::REPEATABLE_CONDITIONS_SHA256
}

fn map_error(e: archive::Error) -> BridgeError {
    match e {
        archive::Error::Invalid(s) => BridgeError::BadParams(s),
        archive::Error::Cancelled => BridgeError::Cancelled,
        e => BridgeError::BadState(e.to_string()),
    }
}

fn fence(v: &Value) -> archive::Result<Fence> {
    if v["result"] != "ok" {
        return Err(archive::protocol("unverified PSP trace fence"));
    }
    let field = |k: &str| {
        v[k].as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| archive::protocol(format!("invalid PSP fence {k}")))
    };
    Ok(Fence {
        frame: field("frame")?,
        epoch: field("epoch")?,
        ordinal: field("ordinal")?,
        tick: field("tick")?,
    })
}

impl<T: WsTransport> Source<ROW> for PpssppBridge<T> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn selected_profile(&self) -> &'static Profile {
        if self.recording_module_map.is_some() {
            &MODULE_PROFILE
        } else if self.recording_save_sha256.is_some() {
            &SAVE_PROFILE
        } else if self.launch_recording_pc.is_some() {
            &LAUNCH_PROFILE
        } else {
            &PROFILE
        }
    }
    fn restore_position(
        &mut self,
        start: &crate::bundle::save_start::SaveStartInput,
        _plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> archive::Result<Fence> {
        use crate::bundle::save_start::InstructionBoundary;
        let InstructionBoundary::Allegrex(expected) = &start.declaration.alignment else {
            return Err(archive::protocol("missing Allegrex boundary"));
        };
        let bytes = start.acquire().map_err(archive::protocol)?;
        self.restore_staged_ppst(&bytes)
            .map_err(archive::protocol)?;
        let opening = fence(&self.trace_call("start_at_restore", json!({}))?)?;
        if opening.frame != u64::from(expected.saved_vblank)
            || opening.tick != expected.tick
            || opening.ordinal != 0
        {
            return Err(archive::protocol(
                "restored Allegrex coordinates differ from saved origin",
            ));
        }
        self.arm_controller(opening, true)?;
        Ok(opening)
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        let v = self.trace_call("launch_position", json!({}))?;
        if v["result"] == "off_launch" {
            return Err(archive::protocol(
                "PSP is no longer at the original boot boundary",
            ));
        }
        let f = fence(&v)?;
        let initial = self
            .recording
            .as_ref()
            .and_then(|r| r.start.as_ref())
            .cloned()
            .ok_or_else(|| archive::protocol("missing controlled PSP entry"))?;
        if f.frame != 0
            || f.tick != 0
            || f.ordinal != 0
            || self.frame()? != 0
            || v["entry_pc"] != initial["pc"]
            || v["epoch"] != initial["epoch"]
        {
            return Err(archive::protocol(
                "PSP left its observed controlled launch boundary",
            ));
        }
        Ok(f)
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        let mut p = json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing});
        if let Some(save) = &self.recording_save_sha256 {
            p["save_sha256"] = json!(save);
        }
        if let Some(pc) = self.launch_recording_pc {
            p["initial_partial_frame"] = json!(!closing);
            p["entry_pc"] = json!(pc);
        }
        if let Some(map) = &self.recording_module_map {
            let fields = serde_json::to_value(map).map_err(archive::protocol)?;
            p.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
        }
        Ok(p)
    }
    fn frame(&mut self) -> archive::Result<u64> {
        self.ensure_recording_parked().map_err(archive::protocol)?;
        Ok(self
            .native_pacing(json!({}))
            .map_err(archive::protocol)?
            .vblank)
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let v = self.trace_call("position", json!({}))?;
        if v["result"] == "off_fence" {
            return Ok(None);
        }
        let f = fence(&v)?;
        if self.frame()? != f.frame {
            return Err(archive::protocol(
                "PSP display fence differs from public frame",
            ));
        }
        if let Some(controller) = &mut self.controller_recording {
            controller.observe_position(f, &v)?;
        }
        Ok(Some(f))
    }
    fn start(&mut self, f: Fence) -> archive::Result<Fence> {
        self.check_primary_map()?;
        if f.frame == 0 {
            if let Some(pc) = self.launch_recording_pc {
                let v = self.trace_call(
                    "start_at_launch",
                    json!({"entry_pc":pc,"limit":PROFILE.rows}),
                )?;
                if v["entry_pc"] != pc {
                    return Err(archive::protocol("native PSP launch PC changed"));
                }
                return fence(&v);
            }
        }
        let opening =
            fence(&self.trace_call("start", json!({"frame":f.frame,"limit":PROFILE.rows}))?)?;
        self.arm_controller(opening, false)?;
        Ok(opening)
    }
    fn step(&mut self) -> archive::Result<()> {
        let cancellation = self.request_cancellation.clone().unwrap_or_default();
        let budget = self
            .recording_deadline
            .unwrap()
            .saturating_duration_since(std::time::Instant::now());
        self.ws.mark_recording_step();
        let r = self
            .ws
            .frame_step_cancellable(1, budget, &cancellation)
            .map_err(archive::protocol)?;
        if cancellation.is_cancelled() {
            return Err(archive::Error::Cancelled);
        }
        if r["status"] != "completed" {
            return Err(archive::protocol("PSP VBlank interrupted"));
        }
        Ok(())
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let r = self.trace_call("finish", json!({}))?;
        if r["result"] == "lost" {
            return Err(archive::Error::Loss("incomplete Allegrex interval".into()));
        }
        let closing = fence(&r)?;
        self.check_primary_map()?;
        self.finish_controller(closing)?;
        self.ws.consume_recording_stop(closing.frame, closing.tick);
        Ok((
            closing,
            r["count"]
                .as_u64()
                .ok_or_else(|| archive::protocol("missing Allegrex count"))?,
        ))
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        self.controller_recording.as_ref()?.response_cursor()
    }
    fn acquired_replay(&self) -> bool {
        self.controller_recording
            .as_ref()
            .is_some_and(|c| c.acquired)
    }
    fn complete_inputs(&self) -> archive::Result<()> {
        if let Some(controller) = &self.controller_recording {
            controller.complete_inputs()?;
        }
        Ok(())
    }
    fn response_events(
        &mut self,
        opening: Fence,
        closing: Fence,
        first: archive::ResponsePosition,
        last: archive::ResponsePosition,
    ) -> archive::Result<std::collections::VecDeque<archive::DispatchSideEvent>> {
        self.controller_events(opening, closing, first, last)
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let v = self.trace_call("part", json!({"offset":offset,"count":count}))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(
                v["base64"]
                    .as_str()
                    .ok_or_else(|| archive::protocol("missing Allegrex page"))?,
            )
            .map_err(archive::protocol)?;
        if bytes.len() != count as usize * ROW {
            return Err(archive::protocol("invalid Allegrex page size"));
        }
        Ok(bytes)
    }
    fn decode(row: &[u8; ROW], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        let wide = |i| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
        let word = |i| u32::from_le_bytes(row[i..i + 4].try_into().unwrap());
        if wide(0) != ordinal
            || word(16) & 3 != 0
            || word(56) != 0
            || word(28) > 1
            || word(40) > 1
            || word(52) > 1
            || (word(48) >> 23) & 1 != word(52)
            || word(44) != 0x3351
            || (word(28) == 0 && word(24) != 0)
        {
            return Err(archive::protocol("invalid Allegrex dispatch fields"));
        }
        Ok((
            wide(8),
            json!({"ordinal":ordinal,"epoch":epoch,"pc":word(16),"opcode":word(20),"next_pc":word(24),"delay_slot":word(28)!=0,"hi":word(32),"lo":word(36),"llbit":word(40)!=0,"fcr0":word(44),"fcr31":word(48),"fpcond":word(52)!=0,"gpr_le":hex::encode(&row[56..184]),"fpr_bits_le":hex::encode(&row[184..312]),"vfpu_bits_le":hex::encode(&row[312..824]),"vfpu_ctrl_le":hex::encode(&row[824..])}),
        ))
    }
    fn clear(&mut self) -> archive::Result<()> {
        if self.trace_call("clear", json!({}))?["result"] != "cleared" {
            return Err(archive::protocol("Allegrex hook release unverified"));
        }
        Ok(())
    }
    fn set_deadline(&mut self, deadline: std::time::Instant) {
        self.recording_deadline = Some(deadline)
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.recording_deadline = None;
        let r = self
            .clear()
            .and_then(|_| self.verify_owned_halt().map_err(archive::protocol))
            .and_then(|_| self.frame());
        if r.is_err() {
            self.control_unverified = true
        }
        r
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
