//! NV2A-stopped TCG dispatch. The native ordinal counts pre-body helper invocations.
use super::*;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::reconnect::{owned, BridgeDirective, BridgeReply};
use sha2::{Digest, Sha256};
use std::time::Instant;

const PROFILE: Profile = Profile {
    opcode: "xbox_x86_instruction_block",
    fence: "xbox_x86_instruction_fence",
    clock: "qemu.tcg_icount",
    page: 1,
    rows: 8_000_000,
};

const SAVED: Profile = Profile {
    fence: crate::bundle::xbox_save_boundary::FENCE,
    ..PROFILE
};

const LAUNCH: Profile = Profile {
    fence: crate::bundle::xbox_launch::FENCE,
    ..PROFILE
};

fn capability(
    saved: bool,
    xid: bool,
    launch: bool,
) -> XemuResult<crate::live::recording_capability::RecordingCapability> {
    use crate::live::recording_capability::RecordingCapabilityOrigin;
    let mut profiles = vec![PROFILE];
    if saved {
        profiles.push(SAVED);
    }
    if launch {
        profiles.push(LAUNCH);
    }
    let profiles = profiles.as_slice();
    let mut cap = archive::profiles_capability(profiles, 100000, 1024 * 1024 * 1024, 120000)
        .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
    if saved {
        cap.origins
            .push(RecordingCapabilityOrigin::ExternalSaveAlignment);
    }
    if launch {
        cap.origins
            .push(RecordingCapabilityOrigin::LaunchFirstInstruction);
    }
    if launch || saved {
        cap.revision = cap
            .computed_revision()
            .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
        cap.validate(
            &crate::event_contracts::EventContractRegistry::builtin()
                .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?,
        )
        .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
    }
    if saved && xid {
        cap = archive::input_capability(
            &cap,
            [
                crate::bundle::xbox_xid::REPORT,
                crate::bundle::xbox_xid::FENCE,
            ],
            crate::bundle::recording_manifest::PollReplayFormat::XboxXidV1,
        )
        .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
    }
    Ok(cap)
}

pub(super) fn words<const N: usize>(s: &str) -> archive::Result<[u64; N]> {
    let mut fields = s.split_ascii_whitespace();
    let mut out = [0; N];
    for v in &mut out {
        *v = fields
            .next()
            .ok_or_else(|| archive::protocol("short xemu dispatch response"))?
            .parse()
            .map_err(archive::protocol)?;
    }
    if fields.next().is_some() {
        return Err(archive::protocol("trailing xemu dispatch fields"));
    }
    Ok(out)
}

fn fence(w: &[u64]) -> archive::Result<Fence> {
    if w[1] == 0 {
        return Err(archive::protocol("invalid native epoch"));
    }
    Ok(Fence {
        frame: w[0],
        epoch: w[1],
        ordinal: w[2],
        tick: w[3],
    })
}

impl<Q: QmpTransport, G: GdbTransport> XemuBridge<Q, G> {
    pub fn select_snapshot_image(&mut self, selected: bool) {
        self.snapshot_selected = selected;
    }

    pub fn request_dispatch(&mut self) {
        self.trace_requested = true;
    }

    pub(super) fn trace_cmd(&mut self, op: &str, arg: u64, limit: u64) -> XemuResult<String> {
        let args = Some(json!({"operation":op,"argument":arg,"limit":limit}));
        let r = if let Some(deadline) = self.recording_deadline {
            self.qmp
                .execute_until("xemu-emucap-dispatch", args, deadline)?
        } else {
            self.qmp.execute("xemu-emucap-dispatch", args)?
        };
        r["text"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| XemuBridgeError::Emulator("malformed native dispatch response".into()))
    }

    pub(super) fn current_dispatch_epoch(&mut self) -> XemuResult<u64> {
        let status = words::<5>(&self.trace_cmd("status", 0, 0)?)
            .map_err(|error| XemuBridgeError::Emulator(error.to_string()))?;
        if status[0] != 1 || status[1] == 0 {
            return Err(XemuBridgeError::BadState(
                "Xbox native dispatch epoch is unavailable".into(),
            ));
        }
        Ok(status[1])
    }

    pub(super) fn verify_dispatch(&mut self) -> XemuResult<()> {
        let s = words::<5>(&self.trace_cmd("status", 0, 0)?)
            .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
        if s[0] != 1
            || s[1] == 0
            || s[2] != 0
            || !self.controlled_start
            || self.env.launch_id.is_none()
        {
            return Err(XemuBridgeError::BadState(
                "Xbox dispatch requires native capture enabled before first opcode".into(),
            ));
        }
        let loaded = self.trace_cmd("images", 0, 0)?;
        if loaded.len() != 64 || !loaded.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(XemuBridgeError::BadState(
                "could not identify xemu runtime libraries".into(),
            ));
        }
        self.recording_runtime_images = Some(loaded);
        self.xid_available =
            self.snapshot_selected && words::<6>(&self.trace_cmd("xid-status", 0, 0)?).is_ok();
        if crate::bundle::xbox_launch::supported_patch(
            &self.state_environment.host_build.patchset_sha256,
        ) {
            let mcpx = self.state_environment.hdd.with_file_name("mcpx.bin");
            let bytes =
                std::fs::read(mcpx).map_err(|e| XemuBridgeError::BadState(e.to_string()))?;
            let proof = crate::bundle::xbox_launch::proof(&bytes, &self.machine_identity)
                .map_err(|e| XemuBridgeError::BadState(e.to_string()))?;
            let f = words::<4>(&self.trace_cmd("launch-bind", 0, 0)?)
                .map_err(|e| XemuBridgeError::BadState(e.to_string()))?;
            if f != [0, s[1], 0, 0] {
                return Err(XemuBridgeError::BadState(
                    "Xbox native cold opening differs".into(),
                ));
            }
            self.launch_proof = Some(proof);
            self.launch_ready = true;
        }
        self.recording_enabled = true;
        Ok(())
    }

    pub(super) fn describe_dispatch(&self, v: &mut Value, hello: bool) -> XemuResult<()> {
        if !self.recording_enabled {
            return Ok(());
        }
        let cap = capability(
            self.snapshot_selected,
            self.xid_available,
            self.launch_proof.is_some(),
        )?;
        v["methods"]
            .as_array_mut()
            .unwrap()
            .extend([json!("get_trace"), json!("record_window")]);
        v["capability_notes"]["implemented_methods"] = v["methods"].clone();
        let firmware = serde_json::to_vec(&self.machine_identity)?;
        v["host_build"]["firmware_manifest_sha256"] = json!(hex::encode(Sha256::digest(firmware)));
        v["host_build"]["runtime_components_sha256"] =
            json!(hex::encode(Sha256::digest(serde_json::to_vec(&(
                &self.recording_runtime_images,
                &self.state_environment.clock_profile
            ))?)));
        v["instruction_dispatch_capability"] = json!({
            "cpu_target": "main",
            "architecture": "i386",
            "ring_rows": 64,
            "domain": PROFILE.clock,
            "phase": "after_single_instruction_tb_icount_debit_before_guest_body",
            "virtual_domain": "qemu.virtual_ns",
            "hardware_cycles": false,
            "max_rows_per_frame": PROFILE.rows,
            "max_native_bytes_per_frame": 268435456
        });
        v["device_observation_capability"] =
            super::device_events::capability(crate::bundle::xbox_launch::supports_pic_irq3(
                &self.state_environment.host_build.patchset_sha256,
            ));
        v["recording"] = if hello {
            json!(cap)
        } else {
            json!({"capability_revision":cap.revision,"execution_profile":crate::launch::xemu::instruction_recording_profile(&self.state_environment.clock_profile),"frame":v["frame"],"frame_domain":"nv2a_vblank_guest_time","active":false,"last":self.last_recording})
        };
        Ok(())
    }

    pub(super) fn dispatch_ring(&mut self, params: &Value) -> XemuResult<Value> {
        if self.is_running()? {
            return Err(XemuBridgeError::BadState(
                "Xbox get_trace requires a frozen guest".into(),
            ));
        }
        let max = params
            .get("count")
            .or_else(|| params.get("limit"))
            .map_or(Some(64), Value::as_u64)
            .filter(|n| (1..=64).contains(n))
            .ok_or_else(|| {
                XemuBridgeError::BadParams("Xbox trace count must be 1 through 64".into())
            })?;
        let [_, epoch, next, size, _] = words::<5>(&self.trace_cmd("status", 0, 0)?)
            .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
        if size > 64 || size > next {
            return Err(XemuBridgeError::Emulator("invalid Xbox ring size".into()));
        }
        let mut trace = Vec::new();
        for index in size.saturating_sub(max)..size {
            let data = hex::decode(self.trace_cmd("ring", index, 0)?)
                .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
            if data.len() != 596 {
                return Err(XemuBridgeError::Emulator(
                    "invalid Xbox dispatch width".into(),
                ));
            }
            let word =
                |i: usize| u32::from_le_bytes(data[16 + i * 4..20 + i * 4].try_into().unwrap());
            let ordinal = u64::from_le_bytes(data[0..8].try_into().unwrap());
            let tick = u64::from_le_bytes(data[8..16].try_into().unwrap());
            let length = word(6) as usize;
            if ordinal != next - size + index || length > 15 {
                return Err(XemuBridgeError::Emulator(
                    "invalid Xbox diagnostic dispatch".into(),
                ));
            }
            let wide = |i| u64::from(word(i)) | (u64::from(word(i + 1)) << 32);
            trace.push(json!({
                "ordinal": ordinal,
                "epoch": epoch,
                "pc": word(0),
                "eip": word(1),
                "physical_fetch_valid": word(144) == 1,
                "physical_first": wide(2),
                "physical_last": wide(4),
                "opcode_bytes": hex::encode(&data[44..44 + length]),
                "operand_bits": word(11),
                "address_bits": word(12),
                "code_bits": word(13),
                "cpl": word(14),
                "eflags": word(16),
                "virtual_ns": wide(17),
                "clock": {"domain": PROFILE.clock, "tick": tick},
                "cells_le": hex::encode(&data[16..])
            }));
        }
        let devices =
            super::device_events::snapshot(&self.trace_cmd("device-events-v1", 0, 0)?, epoch)?;
        Ok(
            json!({"trace":trace,"epoch":epoch,"next_ordinal":next,"ring_capacity":64,"device_events":devices}),
        )
    }

    pub(super) fn record_window(&mut self, v: &Value) -> XemuResult<Value> {
        if !self.breakpoints.is_empty() || self.held_input.is_some() || self.is_running()? {
            return Err(XemuBridgeError::BadState(
                "Xbox recording requires frozen guest, neutral input and clear debugger hooks"
                    .into(),
            ));
        }
        let req: archive::Window = serde_json::from_value(v.clone())?;
        let cap = capability(
            self.snapshot_selected,
            self.xid_available,
            self.launch_proof.is_some(),
        )?;
        let saved = req.save_start.is_some();
        let launch = req.origin
            == crate::bundle::recording_manifest::RecordingOrigin::LaunchFirstInstruction;
        if launch != req.selects(LAUNCH.fence)
            || launch
                && (!self.launch_ready
                    || req.poll_replay.is_some()
                    || req.profile_index(&[LAUNCH]).is_err()
                    || ![
                        "frame_boundary",
                        "frame_completed",
                        LAUNCH.opcode,
                        LAUNCH.fence,
                    ]
                    .iter()
                    .all(|id| req.selects(id)))
        {
            return Err(XemuBridgeError::BadParams(
                "Xbox cold origin requires the untouched reset fence and its CPU profile".into(),
            ));
        }
        let profile = if launch {
            &LAUNCH
        } else if saved {
            &SAVED
        } else {
            &PROFILE
        };
        if saved
            && (!self.snapshot_selected
                || ![
                    SAVED.fence,
                    SAVED.opcode,
                    "frame_boundary",
                    "frame_completed",
                ]
                .iter()
                .all(|id| req.selects(id)))
            || req.selects(if saved { PROFILE.fence } else { SAVED.fence })
        {
            return Err(XemuBridgeError::BadParams(
                "Xbox fence classes differ from the selected recording origin".into(),
            ));
        }
        req.validate(profile, &cap, self.env.launch_id.as_deref())
            .map_err(|e| XemuBridgeError::BadParams(e.to_string()))?;
        if req.content_identity.sha256.as_deref() != Some(&self.recording_media_sha256()?) {
            return Err(XemuBridgeError::BadState(
                "Xbox request differs from mounted disc".into(),
            ));
        }
        let xid = req.selects(crate::bundle::xbox_xid::REPORT)
            || req.selects(crate::bundle::xbox_xid::FENCE);
        if xid
            && (!self.xid_available
                || !crate::bundle::xbox_xid::classes(saved)
                    .iter()
                    .all(|id| req.selects(id)))
        {
            return Err(XemuBridgeError::BadParams(
                "Xbox input requires complete XID and CPU classes".into(),
            ));
        }
        if self.launch_ready && !launch {
            self.launch_ready = false;
            if self.trace_cmd("launch-revoke", 0, 0)? != "ok" {
                return Err(XemuBridgeError::BadState(
                    "cold fence revocation failed".into(),
                ));
            }
        }
        self.recording_launch = launch;
        self.first_launch_pending = launch;
        self.xid = xid.then(|| super::xid::Capture {
            plan: req.poll_replay.clone(),
            cursor: None,
            consumed: 0,
        });
        self.recording_save_sha = req
            .save_start
            .as_ref()
            .map(|s| s.declaration.sha256.clone());
        let result = archive::record(
            self,
            &req,
            self.recording_progress.clone(),
            self.recording_cancel.clone(),
        );
        self.recording_launch = false;
        self.first_launch_pending = false;
        self.xid = None;
        self.recording_save_sha = None;
        self.expected_first_dispatch = None;
        self.recording_deadline = None;
        let (last, response) = result.map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
        self.last_recording = Some(last);
        Ok(response)
    }
}

impl<Q: QmpTransport, G: GdbTransport> Source<1> for XemuBridge<Q, G> {
    fn profile() -> &'static Profile {
        &PROFILE
    }

    fn acquired_replay(&self) -> bool {
        self.xid
            .as_ref()
            .is_some_and(|c| c.plan.is_some() && c.cursor.is_some())
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        self.xid.as_ref()?.cursor
    }
    fn response_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: archive::ResponsePosition,
        last: archive::ResponsePosition,
    ) -> archive::Result<std::collections::VecDeque<archive::DispatchSideEvent>> {
        self.xid_events(open, close, first, last)
    }
    fn selected_profile(&self) -> &'static Profile {
        if self.recording_launch {
            &LAUNCH
        } else if self.recording_save_sha.is_some() {
            &SAVED
        } else {
            &PROFILE
        }
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        let mut p = json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing});
        if let Some(sha) = &self.recording_save_sha {
            p["save_sha256"] = json!(sha);
        }
        if self.recording_launch {
            p["boot_proof"] = json!(self.launch_proof);
        }
        Ok(p)
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        if !self.launch_ready {
            return Err(archive::protocol("Xbox launch fence consumed or revoked"));
        }
        let f = fence(&words::<4>(
            &self
                .trace_cmd("launch-position", 0, 0)
                .map_err(archive::protocol)?,
        )?)?;
        if f.frame != 0 || f.ordinal != 0 || f.tick != 0 {
            return Err(archive::protocol("invalid Xbox launch coordinates"));
        }
        Ok(f)
    }
    fn restore_position(
        &mut self,
        save: &crate::bundle::save_start::SaveStartInput,
        _: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> archive::Result<Fence> {
        self.prepare_state_load().map_err(archive::protocol)?;
        let bytes = save.acquire().map_err(archive::protocol)?;
        let marker = super::image_save_boundary(&bytes).map_err(archive::protocol)?;
        if !matches!(&save.declaration.alignment, crate::bundle::save_start::InstructionBoundary::Xbox(b) if **b == marker)
            || self.env.launch_id.as_deref() == Some(marker.original.source_launch_id.as_str())
        {
            return Err(archive::protocol(
                "Xbox save declaration or source generation differs",
            ));
        }
        self.load_checked_state(&save.path, &bytes)
            .map_err(archive::protocol)?;
        let open = self
            .position()?
            .ok_or_else(|| archive::protocol("restored Xbox VBlank unavailable"))?;
        self.xid_open(open)?;
        if open.frame != marker.saved_frame
            || open.tick != marker.opening_tick
            || open.ordinal != marker.original.ordinal
            || self.start(open)? != open
        {
            return Err(archive::protocol(
                "Xbox restored VBlank differs from sealed original",
            ));
        }
        self.expected_first_dispatch = Some(marker);
        Ok(open)
    }
    fn complete_inputs(&self) -> archive::Result<()> {
        if self.xid.as_ref().is_some_and(|c| {
            c.plan
                .as_ref()
                .is_some_and(|p| p.entries.len() != c.consumed)
        }) {
            return Err(archive::protocol("unused Xbox report replay entries"));
        }
        if self.first_launch_pending {
            return Err(archive::protocol(
                "Xbox launch window has no real first dispatch",
            ));
        }
        if self.expected_first_dispatch.is_some() {
            return Err(archive::protocol("Xbox saved window has no first dispatch"));
        }
        Ok(())
    }

    fn frame(&mut self) -> archive::Result<u64> {
        self.extension_status().map_err(archive::protocol)?["frame-boundary"]
            .as_u64()
            .ok_or_else(|| archive::protocol("invalid NV2A frame"))
    }

    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let s = self
            .trace_cmd("position", 0, 0)
            .map_err(archive::protocol)?;
        if s == "off" {
            return Ok(None);
        }
        let f = fence(&words::<4>(&s)?)?;
        if self.recording_save_sha.is_none() {
            self.xid_open(f)?;
        }
        Ok(Some(f))
    }

    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        self.recording_start_ordinal = open.ordinal;
        let op = if self.recording_launch && open.frame == 0 {
            self.launch_ready = false;
            "launch-start"
        } else {
            "start"
        };
        let s = self
            .trace_cmd(op, open.frame, PROFILE.rows)
            .map_err(archive::protocol)?;
        fence(&words::<4>(&s)?)
    }

    fn step(&mut self) -> archive::Result<()> {
        let v = self
            .step_frames(&json!({"count":1}))
            .map_err(archive::protocol)?;
        if v["status"] != "completed" || v["count"] != 1 {
            return Err(archive::protocol("NV2A frame step interrupted"));
        }
        Ok(())
    }

    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let frame = self.frame()?;
        let s = self
            .trace_cmd("finish", frame, 0)
            .map_err(archive::protocol)?;
        if let Some(detail) = s.strip_prefix("loss:") {
            return Err(archive::Error::Loss(format!(
                "Xbox native capture incomplete ({detail})"
            )));
        }
        let w = words::<6>(&s)?;
        let end = fence(&w)?;
        self.recording_blocks = w[4];
        let rows = end
            .ordinal
            .checked_sub(self.recording_start_ordinal)
            .ok_or_else(|| archive::protocol("regressed Xbox ordinal"))?;
        if self.recording_blocks > rows || w[5] > 256 * 1024 * 1024 {
            return Err(archive::protocol("invalid Xbox frame storage bounds"));
        }
        self.xid_cursor_at(end, true)?;
        Ok((end, rows))
    }

    fn block_count(&self) -> Option<u64> {
        Some(self.recording_blocks)
    }

    fn block(&mut self, index: u64) -> archive::Result<Vec<u8>> {
        let h = self
            .trace_cmd("part", index, 0)
            .map_err(archive::protocol)?;
        if h.len() > 2 * crate::bundle::instruction_block::MAX_BYTES {
            return Err(archive::protocol("oversized Xbox block"));
        }
        let bytes = hex::decode(h).map_err(archive::protocol)?;
        if self.first_launch_pending {
            let digest = hex::encode(Sha256::digest(
                serde_json::to_vec(&self.machine_identity).map_err(archive::protocol)?,
            ));
            let reset = crate::bundle::xbox_launch::reset_bytes(
                self.launch_proof.as_deref().unwrap_or(""),
                &digest,
            )
            .map_err(archive::protocol)?;
            crate::bundle::xbox_launch::check_first(&bytes, &reset).map_err(archive::protocol)?;
            self.first_launch_pending = false;
        }
        if let Some(marker) = self.expected_first_dispatch.take() {
            marker.check_block(&bytes).map_err(archive::protocol)?;
            if self.frame()?
                != marker
                    .original
                    .frame
                    .checked_add(1)
                    .ok_or_else(|| archive::protocol("Xbox first frame overflow"))?
            {
                return Err(archive::protocol(
                    "Xbox first dispatch occurred in a different field",
                ));
            }
        }
        Ok(bytes)
    }

    fn page(&mut self, _: u64, _: u64) -> archive::Result<Vec<u8>> {
        Err(archive::protocol(
            "Xbox recording requires compressed native blocks",
        ))
    }

    fn decode(_: &[u8; 1], _: u64, _: u64) -> archive::Result<(u64, Value)> {
        Err(archive::protocol("unexpected scalar Xbox recording"))
    }

    fn clear(&mut self) -> archive::Result<()> {
        if self.trace_cmd("clear", 0, 0).map_err(archive::protocol)? != "ok" {
            return Err(archive::protocol("Xbox hook cleanup refused"));
        }
        Ok(())
    }

    fn set_deadline(&mut self, deadline: Instant) {
        self.recording_deadline = Some(deadline)
    }

    fn cleanup(&mut self) -> archive::Result<u64> {
        self.recording_save_sha = None;
        self.expected_first_dispatch = None;
        self.recording_deadline = None;
        let xid = self.xid_release();
        let r = self.clear().and(xid).and_then(|_| {
            if self.is_running().map_err(archive::protocol)? {
                Err(archive::protocol(
                    "Xbox did not return to a frozen boundary",
                ))
            } else {
                self.frame()
            }
        });
        if r.is_err() {
            self.control_unverified = true
        }
        r
    }
}

impl<Q: QmpTransport, G: GdbTransport> XemuBridge<Q, G> {
    // The owned transport delivers Detach only for the current attachment.
    pub(super) fn input_lifecycle(
        &mut self,
        kind: crate::live::control_session::EventKind,
    ) -> BridgeDirective {
        if kind == crate::live::control_session::EventKind::Detach && self.input_release_needed {
            self.boundary_seq = self.boundary_seq.wrapping_add(1);
            if self.release_input_override().is_err() {
                self.control_unverified = true;
            }
        }
        if self.backend_terminal() {
            BridgeDirective::Terminate
        } else {
            BridgeDirective::Continue
        }
    }
}

impl<Q: QmpTransport + Send, G: GdbTransport + Send> owned::OwnedHandler for XemuBridge<Q, G> {
    fn recording_progress(&mut self) -> Option<owned::RecordingProgress> {
        self.recording_enabled
            .then(|| self.recording_progress.clone())
    }

    fn request(
        &mut self,
        _: &crate::live::control_session::Attachment,
        request: Request,
        cancel: crate::live::link::RequestCancellation,
    ) -> BridgeReply {
        self.recording_cancel = cancel;
        let response = self.handle_request(request);
        self.recording_cancel = Default::default();
        if self.backend_terminal() {
            BridgeReply::terminate_with(response)
        } else {
            BridgeReply::continue_with(response)
        }
    }

    fn lifecycle(
        &mut self,
        event: crate::live::control_session::SessionEvent,
    ) -> std::io::Result<BridgeDirective> {
        Ok(self.input_lifecycle(event.kind))
    }
}
