//! Native openMSX Z80 capture at retained VDP frame fences.
use super::*;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::recording_capability::RecordingCapability;
use std::time::{Duration, Instant};
const STRIDE: usize = 46;
const SLOT_STRIDE: usize = 48;
const ROM_STRIDE: usize = 54;
const PROGRAM_STRIDE: usize = 79;
const PROGRAM_PROFILE: Profile = Profile {
    opcode: crate::bundle::msx_decode::CLASS,
    ..PROFILE
};
pub(super) const CART: &str =
    "[lindex [dict get [machine_info extension [lindex [carta] 1]] devices] 0]";
const BIOS_PROFILE: Profile = Profile {
    opcode: crate::bundle::msx_bios::CLASS,
    ..PROFILE
};
const TRACE: &str = "machine_info emucap_z80_trace";
const PROFILE: Profile = Profile {
    opcode: "msx_z80_instruction",
    fence: "msx_z80_instruction_fence",
    clock: "openmsx.active_cpu_emutime",
    page: 512,
    rows: 65536,
};
const SLOT_PROFILE: Profile = Profile {
    opcode: "msx_z80_slot_instruction",
    ..PROFILE
};
const ROM_PROFILE: Profile = Profile {
    opcode: "msx_z80_cartridge_instruction",
    ..PROFILE
};
fn bad(e: impl ToString) -> OpenMsxBridgeError {
    OpenMsxBridgeError::BadParams(e.to_string())
}
fn protocol(e: impl ToString) -> OpenMsxBridgeError {
    OpenMsxBridgeError::Protocol(e.to_string())
}
fn map_archive(e: archive::Error) -> OpenMsxBridgeError {
    match e {
        archive::Error::Invalid(s) => bad(s),
        archive::Error::Cancelled => OpenMsxBridgeError::Cancelled,
        archive::Error::Io(e) => OpenMsxBridgeError::Io(e),
        e => protocol(e),
    }
}
pub(super) fn host_build() -> BridgeResult<Option<Value>> {
    let Some(raw) = std::env::var_os("EMUCAP_OPENMSX_HOST_BUILD") else {
        return Ok(None);
    };
    let build: Value = serde_json::from_str(
        raw.to_str()
            .ok_or_else(|| protocol("host build is not UTF-8"))?,
    )
    .map_err(protocol)?;
    let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if build["host_api"].as_u64() != Some(OPENMSX_HOST_API.into())
        || ["commit", "upstream"]
            .iter()
            .any(|key| build[key].as_str().is_none_or(str::is_empty))
        || ["binary_sha256", "patchset_sha256"]
            .iter()
            .any(|key| build[key].as_str().is_none_or(|s| !digest(s)))
    {
        return Err(protocol("incomplete openMSX recording host identity"));
    }
    Ok(Some(build))
}
const RESET_FENCE: &str = "msx_z80_reset_fence";
const VDP_PROFILES: [Profile; 5] = [
    PROFILE,
    SLOT_PROFILE,
    ROM_PROFILE,
    BIOS_PROFILE,
    PROGRAM_PROFILE,
];
const RESET_PROFILES: [Profile; 4] = [
    Profile {
        fence: RESET_FENCE,
        ..PROFILE
    },
    Profile {
        fence: RESET_FENCE,
        ..SLOT_PROFILE
    },
    Profile {
        fence: RESET_FENCE,
        ..ROM_PROFILE
    },
    Profile {
        fence: RESET_FENCE,
        ..BIOS_PROFILE
    },
];

pub(super) fn capability(
    slots: bool,
    rom: bool,
    bios: bool,
    reset: bool,
    saved: bool,
    psg: bool,
    program: bool,
) -> BridgeResult<RecordingCapability> {
    let enabled = [true, slots, rom, bios];
    let mut views = Vec::new();
    for (i, available) in enabled.into_iter().enumerate() {
        if available {
            views.push(VDP_PROFILES[i]);
            if reset {
                views.push(RESET_PROFILES[i]);
            }
        }
    }
    if program {
        views.push(PROGRAM_PROFILE);
    }
    let mut cap = archive::profiles_capability(&views, 100_000, 64 * 1024 * 1024, 30_000)
        .map_err(map_archive)?;
    if reset {
        cap.origins
            .push(crate::live::recording_capability::RecordingCapabilityOrigin::ResetRelease);
    }
    if saved {
        cap.origins.push(
            crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment,
        );
    }
    if saved && psg {
        use crate::bundle::msx_psg::{FENCE, READ};
        use crate::live::recording_capability::RecordingCapabilityOrigin::*;
        let registry =
            crate::event_contracts::EventContractRegistry::builtin().map_err(protocol)?;
        for id in [READ, FENCE] {
            let c = registry.get(id).map_err(protocol)?;
            cap.event_classes.push(serde_json::from_value(json!({"id":id,"contract_sha256":c.contract_sha256,"clock_domains":[c.clock_domain],"exact":true})).map_err(protocol)?);
        }
        cap.poll_replay = Some(crate::bundle::recording_manifest::PollReplayFormat::MsxPsgV1);
        cap.poll_replay_origins = vec![ExternalSaveAlignment, NextFrameBoundary];
    }
    if reset || saved {
        cap.revision = cap.computed_revision().map_err(protocol)?;
        cap.validate(&crate::event_contracts::EventContractRegistry::builtin().map_err(protocol)?)
            .map_err(protocol)?;
    }
    Ok(cap)
}
fn decode_row(row: &[u8], epoch: u64, ordinal: u64) -> BridgeResult<(u64, Value)> {
    if !matches!(
        row.len(),
        STRIDE | SLOT_STRIDE | ROM_STRIDE | PROGRAM_STRIDE
    ) {
        return Err(protocol("incomplete Z80 dispatch row"));
    }
    let number = |offset: usize| u64::from_le_bytes(row[offset..offset + 8].try_into().unwrap());
    let word = |offset: usize| u16::from_le_bytes(row[offset..offset + 2].try_into().unwrap());
    if number(0) != ordinal {
        return Err(protocol("native Z80 dispatch ordinal gap"));
    }
    let mut payload = json!({"ordinal":ordinal,"epoch":epoch,"pc":word(16),"opcode":row[18]});
    for (i, name) in [
        "af", "bc", "de", "hl", "af2", "bc2", "de2", "hl2", "ix", "iy", "sp",
    ]
    .iter()
    .enumerate()
    {
        payload[name] = json!(word(19 + 2 * i));
    }
    for (i, name) in ["i", "r", "im"].iter().enumerate() {
        payload[name] = json!(row[41 + i]);
    }
    if row[43] > 2 || row[44] > 1 || row[45] > 1 {
        return Err(protocol("invalid Z80 interrupt state in dispatch row"));
    }
    payload["iff1"] = json!(row[44] == 1);
    payload["iff2"] = json!(row[45] == 1);
    if let [primary, secondary] = row.get(STRIDE..SLOT_STRIDE).unwrap_or_default() {
        if *primary > 3 || (*secondary > 3 && *secondary != 0xff) {
            return Err(protocol("invalid Z80 page slot selector"));
        }
        payload["primary_slot"] = json!(primary);
        payload["expanded"] = json!(*secondary != 0xff);
        // The physical subslot index is zero in unexpanded primary slots.
        payload["secondary_slot"] = json!(if *secondary == 0xff { 0 } else { *secondary });
    }
    if row.len() >= ROM_STRIDE {
        let kind = row[48];
        let offset = u32::from_le_bytes(row[49..53].try_into().unwrap());
        let mapper = row[53];
        if kind > 3 || (kind != 1 && offset != 0) || !(1..=7).contains(&mapper) {
            return Err(protocol("invalid Z80 cartridge fetch coordinates"));
        }
        payload["source_kind"] = json!(kind);
        payload["rom_offset"] = json!(offset);
        payload["mapper"] = json!(mapper);
    }
    if row.len() == PROGRAM_STRIDE {
        let size = usize::from(row[54]);
        if size > 3 || row[55 + size * 8..].iter().any(|&b| b != 0) {
            return Err(protocol("invalid native program read count or padding"));
        }
        payload["program_reads"] = json!(hex::encode(&row[54..55 + size * 8]));
    }
    Ok((number(8), payload))
}

impl<C: OpenMsxControl> OpenMsxBridge<C> {
    pub(super) fn initialize_recording(&mut self) -> BridgeResult<()> {
        if self.host_build.is_some() && self.launch_id.is_some() {
            let firmware = self.recording_firmware_digest()?;
            self.host_build.as_mut().expect("present host identity")["firmware_manifest_sha256"] =
                json!(firmware);
            let slots = self
                .host_build
                .as_ref()
                .and_then(|b| b["fetch_slots"].as_bool())
                == Some(true);
            let rom = slots
                && self
                    .host_build
                    .as_ref()
                    .is_some_and(|b| b["rom_fetch"] == true)
                && self.session.media.kind == MediaKind::Cartridge
                && self.raw_rom_info(CART).is_ok();
            let reset = self
                .host_build
                .as_ref()
                .is_some_and(|b| b["reset_trace"] == true);
            let bios = slots
                && self
                    .host_build
                    .as_ref()
                    .is_some_and(|b| b["rom_fetch"] == true)
                && crate::bundle::msx_bios::image(&self.session.system).is_some_and(|image| {
                    self.verify_native_rom(image.device, 32768, Some(image.sha256))
                        .is_ok()
                });
            let program = rom
                && self
                    .host_build
                    .as_ref()
                    .is_some_and(|b| b["program_trace"] == true)
                && self.trace("program_version")?.trim() == "1";
            self.recording = Some(capability(
                slots,
                rom,
                bios,
                reset,
                rom && self
                    .host_build
                    .as_ref()
                    .is_some_and(|b| b["saved_trace"] == true),
                self.host_build
                    .as_ref()
                    .is_some_and(|b| b["psg_trace"] == true),
                program,
            )?);
        }
        Ok(())
    }
    pub(super) fn raw_rom_info(&mut self, device: &str) -> BridgeResult<(u64, u64, u64)> {
        let raw = self.trace(&format!("rom_info {device}"))?;
        let mut fields = raw.split_whitespace().map(str::parse::<u64>);
        match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(Ok(instance)), Some(Ok(size)), Some(Ok(mapper)), None)
                if instance > 0
                    && (1..=64 * 1024 * 1024).contains(&size)
                    && (1..=7).contains(&mapper) =>
            {
                Ok((instance, size, mapper))
            }
            _ => Err(protocol("invalid native raw ROM identity")),
        }
    }
    pub(super) fn verify_native_rom(
        &mut self,
        device: &str,
        bytes: u64,
        expected_sha256: Option<&str>,
    ) -> BridgeResult<u64> {
        use sha2::{Digest, Sha256};
        let identity = self.raw_rom_info(device)?;
        let (instance, size, _) = identity;
        if size != bytes {
            return Err(bad("raw ROM size differs from expected image"));
        }
        let mut hash = Sha256::new();
        for offset in (0..size).step_by(16384) {
            let n = (size - offset).min(16384);
            let data = hex::decode(
                self.trace(&format!("rom_part {device} {offset} {n}"))?
                    .trim(),
            )
            .map_err(protocol)?;
            if data.len() as u64 != n {
                return Err(protocol("incomplete native ROM page"));
            }
            hash.update(data);
        }
        if expected_sha256 != Some(&hex::encode(hash.finalize()))
            || self.raw_rom_info(device)? != identity
        {
            return Err(bad("native ROM bytes differ from the declared image"));
        }
        Ok(instance)
    }
    pub(super) fn native_recording_frame(&mut self) -> BridgeResult<u64> {
        parse_decimal(
            &self.control.command("machine_info VDP_frame_count")?,
            "native VDP frame",
        )
    }
    pub(super) fn trace(&mut self, args: &str) -> BridgeResult<String> {
        self.control.command(&format!("{TRACE} {args}"))
    }
    fn recording_frame_step(&mut self) -> BridgeResult<()> {
        let step = self.frame_step(1)?;
        if step["status"] != "completed" {
            return Err(OpenMsxBridgeError::BadState(format!(
                "recording frame interrupted: {}",
                step["reason"]
            )));
        }
        Ok(())
    }
    pub(super) fn record_window(&mut self, p: &Value) -> BridgeResult<Value> {
        let req: archive::Window = serde_json::from_value(p.clone()).map_err(bad)?;
        let slots = req.selects(SLOT_PROFILE.opcode);
        let rom = req.selects(ROM_PROFILE.opcode);
        let bios = req.selects(BIOS_PROFILE.opcode);
        let program = req.selects(PROGRAM_PROFILE.opcode);
        if program
            && req.origin != crate::bundle::recording_manifest::RecordingOrigin::NextFrameBoundary
        {
            return Err(bad("Z80 program reads require a VDP field opening"));
        }
        if [rom, slots, bios, program, req.selects(PROFILE.opcode)]
            .into_iter()
            .filter(|v| *v)
            .count()
            > 1
        {
            return Err(bad("select one Z80 instruction class per window"));
        }
        let reset = req.origin == crate::bundle::recording_manifest::RecordingOrigin::ResetRelease;
        let index = if program {
            4
        } else if bios {
            3
        } else if rom {
            2
        } else {
            usize::from(slots)
        };
        if reset != req.selects(RESET_FENCE)
            || (reset
                && (req.selects(PROFILE.fence)
                    || !req.selects(VDP_PROFILES[index].opcode)
                    || !req.selects("frame_completed")))
        {
            return Err(bad(
                "reset_release requires the Z80 reset fence and a complete instruction view",
            ));
        }
        let psg =
            req.selects(crate::bundle::msx_psg::READ) || req.selects(crate::bundle::msx_psg::FENCE);
        if psg
            && !(crate::bundle::msx_psg::CLASSES
                .iter()
                .all(|id| req.selects(id))
                && req
                    .profile_index_with_side_events(
                        &[PROFILE],
                        &[crate::bundle::msx_psg::READ, crate::bundle::msx_psg::FENCE],
                    )
                    .is_ok()
                && !reset
                && matches!(
                    req.origin,
                    crate::bundle::recording_manifest::RecordingOrigin::ExternalSaveAlignment
                        | crate::bundle::recording_manifest::RecordingOrigin::NextFrameBoundary
                )
                && crate::bundle::msx_psg::valid_plan(req.poll_replay.as_ref()))
        {
            return Err(bad(
                "PSG input requires a complete restored or VDP Z80 interval",
            ));
        }
        if let Some(start) = &req.save_start {
            if !self.can_restore_cartridge()
                || (!psg && req.poll_replay.is_some())
                || ![
                    PROFILE.opcode,
                    PROFILE.fence,
                    "frame_boundary",
                    "frame_completed",
                ]
                .iter()
                .all(|id| req.selects(id))
                || start.declaration.z80().is_none_or(|a| {
                    a.system != self.session.system
                        || req.content_identity.sha256.as_deref() != Some(&a.content_sha256)
                })
            {
                return Err(bad(
                    "MSX save alignment requires the declared cartridge and complete Z80 view",
                ));
            }
        }
        req.validate(
            if reset {
                &RESET_PROFILES[index]
            } else {
                &VDP_PROFILES[index]
            },
            self.recording
                .as_ref()
                .ok_or_else(|| bad("recording unavailable"))?,
            self.launch_id.as_deref(),
        )
        .map_err(map_archive)?;
        self.require_frozen("record_window")?;
        self.require_stop_conjunction("record_window")?;
        self.prepare_temporal_request("record_window")?;
        self.require_recording_content(&req.content_identity)?;

        let progress = self.recording_progress.clone();
        let cancellation = self.request_cancellation.clone();
        self.recording_rom = if bios {
            let image = crate::bundle::msx_bios::image(&self.session.system)
                .ok_or_else(|| bad("unsupported main BIOS"))?;
            Some((
                image.device,
                self.verify_native_rom(image.device, 32768, Some(image.sha256))?,
            ))
        } else if rom || program {
            Some((
                CART,
                self.verify_native_rom(
                    CART,
                    req.content_identity.bytes,
                    req.content_identity.sha256.as_deref(),
                )?,
            ))
        } else {
            None
        };
        self.psg = psg.then(|| psg::Capture::new(req.poll_replay.as_ref()));
        self.recording_reset = reset;
        let result = if program {
            archive::record::<PROGRAM_STRIDE, _>(self, &req, progress, cancellation)
        } else if rom || bios {
            archive::record::<ROM_STRIDE, _>(self, &req, progress, cancellation)
        } else if slots {
            archive::record::<SLOT_STRIDE, _>(self, &req, progress, cancellation)
        } else {
            archive::record::<STRIDE, _>(self, &req, progress, cancellation)
        };
        self.psg = None;
        self.recording_reset = false;
        self.recording_rom = None;
        let (last, terminal) = result.map_err(map_archive)?;
        self.last_recording = Some(last);
        Ok(terminal)
    }
}
impl<C: OpenMsxControl, const N: usize> Source<N> for OpenMsxBridge<C> {
    fn profile() -> &'static Profile {
        if N == PROGRAM_STRIDE {
            &PROGRAM_PROFILE
        } else if N == ROM_STRIDE {
            &ROM_PROFILE
        } else if N == SLOT_STRIDE {
            &SLOT_PROFILE
        } else {
            &PROFILE
        }
    }
    fn selected_profile(&self) -> &'static Profile {
        let index = if N == PROGRAM_STRIDE {
            4
        } else if N == ROM_STRIDE {
            if self.recording_rom.is_some_and(|(device, _)| device != CART) {
                3
            } else {
                2
            }
        } else {
            usize::from(N == SLOT_STRIDE)
        };
        if self.recording_reset {
            &RESET_PROFILES[index]
        } else {
            &VDP_PROFILES[index]
        }
    }
    fn restore_position(
        &mut self,
        start: &crate::bundle::save_start::SaveStartInput,
        _plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> archive::Result<Fence> {
        let declaration = start
            .declaration
            .z80()
            .ok_or_else(|| archive::protocol("missing Z80 save declaration"))?;
        let bytes = start.acquire().map_err(archive::protocol)?;
        declaration
            .check_runtime_bytes(
                &bytes,
                &self.session.media.source_sha1,
                self.firmware_manifest_sha256()
                    .ok_or_else(|| archive::protocol("missing launch firmware identity"))?,
            )
            .map_err(archive::protocol)?;
        let staged = self
            .stage_verified_state(&bytes)
            .map_err(archive::protocol)?;
        let content = crate::bundle::recording_manifest::ContentIdentity {
            sha1: Some(self.session.media.source_sha1.clone()),
            sha256: Some(declaration.content_sha256.clone()),
            bytes: self.session.media.source_size,
            path_hint: None,
        };
        let (_, opening) = self
            .restore_state_file(&staged, true, |bridge| {
                bridge.require_recording_content(&content)?;
                bridge.require_restored_firmware()?;
                let raw = bridge.trace("saved_position")?;
                let fence = archive::position(&raw, false).map_err(map_archive)?.0;
                let opcode = bridge
                    .control
                    .command(&format!("debug read memory {}", declaration.pc))?;
                if fence.ordinal != 0
                    || fence.frame != declaration.vdp_frame
                    || fence.tick != declaration.tick
                    || parse_decimal(&opcode, "restored Z80 opcode")?
                        != u64::from(declaration.opcode)
                {
                    return Err(bad(
                        "restored Z80 coordinate differs from its declared opening",
                    ));
                }
                let raw = bridge.trace(&format!("start_saved {} {}", fence.frame, PROFILE.rows))?;
                if archive::position(&raw, false).map_err(map_archive)?.0 != fence {
                    return Err(protocol("Z80 moved while arming its restored first M1"));
                }
                bridge.arm_psg(fence)?;
                Ok(fence)
            })
            .map_err(archive::protocol)?;
        Ok(opening)
    }

    fn reset_position(&mut self) -> archive::Result<Fence> {
        self.reset().map_err(archive::protocol)?;
        let raw = self.trace("reset_position").map_err(archive::protocol)?;
        let fence = archive::position(&raw, false)?.0;
        if fence.frame != 0 || fence.ordinal != 0 || fence.epoch == 0 {
            return Err(archive::protocol(
                "reset did not park before the first Z80 dispatch",
            ));
        }
        Ok(fence)
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        self.psg.as_ref()?.cursor
    }
    fn acquired_replay(&self) -> bool {
        self.psg.as_ref().is_some_and(|p| p.acquired)
    }
    fn complete_inputs(&self) -> archive::Result<()> {
        if self.psg.as_ref().is_some_and(|p| p.remaining() != 0) {
            return Err(archive::protocol("unconsumed PSG replay entries"));
        }
        Ok(())
    }
    fn response_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: archive::ResponsePosition,
        last: archive::ResponsePosition,
    ) -> archive::Result<VecDeque<archive::DispatchSideEvent>> {
        self.psg_events(open, close, first, last)
            .map_err(archive::protocol)
    }
    fn frame(&mut self) -> archive::Result<u64> {
        self.native_recording_frame().map_err(archive::protocol)
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        match self.trace("position") {
            Ok(raw) => {
                let f = archive::position(&raw, false)?.0;
                self.psg_position(f).map_err(archive::protocol)?;
                Ok(Some(f))
            }
            Err(OpenMsxBridgeError::Emulator(s))
                if s.trim_end()
                    .ends_with("Z80 is not at the retained VDP dispatch fence") =>
            {
                Ok(None)
            }
            Err(e) => Err(archive::protocol(e)),
        }
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let op = if self.recording_reset && open.frame == 0 {
            "start_reset"
        } else {
            "start"
        };
        let command = if N == ROM_STRIDE || N == PROGRAM_STRIDE {
            let (device, instance) = self
                .recording_rom
                .ok_or_else(|| archive::protocol("no verified ROM instance"))?;
            let suffix = if N == PROGRAM_STRIDE {
                "program"
            } else {
                "rom"
            };
            format!(
                "{op}_{suffix} {device} {} {} {instance}",
                open.frame, PROFILE.rows
            )
        } else {
            format!("{op} {} {}", open.frame, PROFILE.rows)
        };
        let raw = self.trace(&command).map_err(archive::protocol)?;
        let f = archive::position(&raw, false)?.0;
        self.arm_psg(f).map_err(archive::protocol)?;
        Ok(f)
    }
    fn step(&mut self) -> archive::Result<()> {
        self.recording_frame_step().map_err(archive::protocol)
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        if let Some((device, instance)) = self.recording_rom {
            if self.raw_rom_info(device).map_err(archive::protocol)?.0 != instance {
                return Err(archive::protocol("ROM instance changed during recording"));
            }
        }
        match self.trace("finish") {
            Ok(raw) => archive::position(&raw, true),
            Err(OpenMsxBridgeError::Emulator(s))
                if s.trim_end()
                    .ends_with("Z80 trace incomplete or record bound exceeded") =>
            {
                Err(archive::Error::Loss(s))
            }
            Err(e) => Err(archive::protocol(e)),
        }
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let part = if N == PROGRAM_STRIDE {
            "part_program"
        } else if N == ROM_STRIDE {
            "part_rom"
        } else if N == SLOT_STRIDE {
            "part_slots"
        } else {
            "part"
        };
        hex::decode(
            self.trace(&format!("{part} {offset} {count}"))
                .map_err(archive::protocol)?
                .trim(),
        )
        .map_err(archive::protocol)
    }
    fn decode(row: &[u8; N], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        decode_row(row, epoch, ordinal).map_err(archive::protocol)
    }
    fn clear(&mut self) -> archive::Result<()> {
        self.trace("clear").map(|_| ()).map_err(archive::protocol)
    }
    fn set_deadline(&mut self, d: Instant) {
        self.control.set_command_deadline(Some(d))
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.control.set_request_cancellation(Default::default());
        self.control
            .set_command_deadline(Some(Instant::now() + Duration::from_secs(1)));
        let result = self
            .trace("clear")
            .and_then(|_| self.require_stop_conjunction("recording cleanup"))
            .and_then(|_| self.native_recording_frame());
        self.control.set_command_deadline(None);
        if let Err(e) = &result {
            self.debugger_fatal = Some(format!("recording cleanup failed: {e}"));
        }
        result.map_err(archive::protocol)
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
