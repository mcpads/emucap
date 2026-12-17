//! Managed MAME native M68000 dispatch archive and loaded-ROM identity.
use super::*;
use crate::bundle::neogeo_controller as pad;
use crate::bundle::recording_manifest::{ContentIdentity, PollReplayFormat};
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::recording_capability::RecordingCapability;
use crate::live::recording_capability::RecordingCapabilityOrigin;
use std::time::Instant;

pub(super) const PROFILE: Profile = Profile {
    opcode: "neogeo_m68k_instruction",
    fence: "neogeo_m68k_instruction_fence",
    clock: "mame.device_execute",
    page: 256,
    rows: 131072,
};
pub(super) const SAVE_PROFILE: Profile = Profile {
    fence: crate::bundle::neogeo_save_boundary::FENCE,
    ..PROFILE
};
const COLD: Profile = Profile {
    fence: crate::bundle::neogeo_cold::FENCE,
    ..PROFILE
};
const BLOCK: Profile = Profile {
    opcode: crate::bundle::neogeo_cold::BLOCK,
    ..PROFILE
};
const COLD_BLOCK: Profile = Profile {
    fence: COLD.fence,
    ..BLOCK
};
const STRIDE: usize = 96;
pub(super) struct Recorder {
    pub(super) host: Value,
    pub(super) loaded_rom_regions: Value,
    pub(super) capability: RecordingCapability,
    pub(super) content: ContentIdentity,
    pub(super) saved: bool,
}

use crate::mame_rom_identity::sha256_text;
fn loaded_rom_regions(
    raw: &str,
    profile: NeoGeoProfile,
    content: &Path,
) -> BridgeResult<(Value, String)> {
    let bad = || BridgeError::BadState("invalid Neo Geo software name".into());
    let stem = content
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(bad)?
        .to_ascii_lowercase();
    let driver = match profile {
        NeoGeoProfile::Mvs => stem.as_str(),
        NeoGeoProfile::Aes => "aes",
        NeoGeoProfile::Cd => "neocdz",
    };
    crate::mame_rom_identity::parse(
        raw,
        driver,
        (profile == NeoGeoProfile::Aes).then_some(("neogeo", stem.as_str())),
    )
    .map_err(|s| BridgeError::BadState(s.into()))
}
pub(super) fn map_archive(e: archive::Error) -> BridgeError {
    match e {
        archive::Error::Invalid(s) => BridgeError::BadParams(s),
        archive::Error::Cancelled => BridgeError::Cancelled,
        archive::Error::Io(e) => BridgeError::Io(e),
        e => BridgeError::Emulator(e.to_string()),
    }
}
impl<G: GdbTransport> NeoGeoBridge<G> {
    pub(super) fn cold_launch_status(&mut self, frame: u64, status: &mut Value) {
        if self.frozen
            && frame == 0
            && self.mame_features().contains("neogeo_m68k_cold_v1")
            && self.cold_vector().is_ok()
        {
            status["launch_start"] = json!({"controlled":true,"boundary":"pre_first_instruction"});
        }
    }

    fn cold_vector(&mut self) -> archive::Result<(u32, u32)> {
        let data = self
            .recording_packet("m68kcoldposition", "")
            .map_err(archive::protocol)?;
        let (pc, sp) = data
            .split_once(' ')
            .ok_or_else(|| archive::protocol("cold Neo Geo vector unavailable"))?;
        Ok((
            pc.parse().map_err(archive::protocol)?,
            sp.parse().map_err(archive::protocol)?,
        ))
    }

    pub(super) fn recording_packet(&mut self, name: &str, args: &str) -> BridgeResult<String> {
        let budget = self.recording_deadline.map_or(Duration::from_secs(2), |d| {
            d.saturating_duration_since(Instant::now())
                .min(Duration::from_secs(2))
        });
        if budget.is_zero() {
            return Err(BridgeError::Emulator(
                "recording exchange deadline reached".into(),
            ));
        }
        let packet = if args.is_empty() {
            format!("qEmucap,{name}")
        } else {
            format!("qEmucap,{name},{args}")
        };
        let mut stops = Vec::new();
        let response =
            crate::mame_owned_frames::exchange_packet(&mut self.gdb, name, &packet, budget, |s| {
                stops.push(s)
            });
        for stop in stops {
            self.note_owned_stop(stop);
        }
        Ok(response?)
    }
    pub(super) fn initialize_recording(&mut self) -> BridgeResult<()> {
        if !self
            .mame_features
            .as_ref()
            .is_some_and(|f| f.contains("neogeo_m68k_dispatch_v1"))
        {
            return Ok(());
        }
        let Some(host) = std::env::var_os("EMUCAP_NEOGEO_HOST_BUILD").filter(|v| !v.is_empty())
        else {
            return Ok(());
        };
        let Some(declared) =
            std::env::var_os("EMUCAP_NEOGEO_CONTENT_IDENTITY").filter(|v| !v.is_empty())
        else {
            return Ok(());
        };
        let err =
            || BridgeError::BadState("invalid native Neo Geo recording launch identity".into());
        let mut host: Value =
            serde_json::from_str(host.to_str().ok_or_else(err)?).map_err(|_| err())?;
        let content: ContentIdentity =
            serde_json::from_str(declared.to_str().ok_or_else(err)?).map_err(|_| err())?;
        if [
            "binary_sha256",
            "patchset_sha256",
            "firmware_manifest_sha256",
        ]
        .iter()
        .any(|k| host[k].as_str().is_none_or(|s| !sha256_text(s)))
            || ["upstream", "commit"]
                .iter()
                .any(|k| host[k].as_str().is_none_or(str::is_empty))
            || content.sha256.as_deref().is_none_or(|v| !sha256_text(v))
            || content.bytes == 0
            || self.env.launch_id.is_none()
        {
            return Err(err());
        }
        let table = self.recording_packet("m68kromidentity", "")?;
        let (regions, digest) = loaded_rom_regions(
            &table,
            self.profile,
            self.env.content.as_deref().ok_or_else(err)?,
        )?;
        host["loaded_rom_regions_sha256"] = json!(digest);
        let joint = self
            .mame_features
            .as_ref()
            .is_some_and(|f| f.contains("neogeo_joint_dispatch_v1"));
        let saved = self.mame_features.as_ref().is_some_and(|f| {
            f.contains("neogeo_m68k_saved_v1")
                && f.contains("native_raster_state")
                && f.contains("settled_state_io")
        });
        let mut capability = if joint {
            archive::profiles_capability(
                &[PROFILE, sound_recording::PROFILE, joint_recording::PROFILE],
                393_222,
                256 * 1024 * 1024,
                60_000,
            )
        } else if self
            .mame_features
            .as_ref()
            .is_some_and(|f| f.contains("neogeo_z80_dispatch_v1"))
        {
            archive::profiles_capability(
                &[PROFILE, sound_recording::PROFILE],
                100_000,
                64 * 1024 * 1024,
                30_000,
            )
        } else {
            archive::capability(&PROFILE)
        }
        .map_err(map_archive)?;
        if saved || joint {
            let registry = crate::event_contracts::EventContractRegistry::builtin()
                .map_err(|e| BridgeError::BadState(e.to_string()))?;
            let mut side = Vec::new();
            if self
                .mame_features()
                .contains("neogeo_m68k_branch_operands_v1")
            {
                side.push(consumed_recording::BRANCH.opcode);
            }
            if self.mame_features().contains("neogeo_m68k_consumed_bcc_v1") {
                side.push(consumed_recording::PROFILE.opcode);
            }
            if joint {
                side.extend(joint_recording::SIDE);
                if self.mame_features().contains("neogeo_sound_transfer_v1") {
                    side.push(joint_recording::TRANSFER);
                }
            }
            if self.mame_features().contains("neogeo_m68k_cold_v1") {
                side.extend([COLD.fence, BLOCK.opcode]);
                capability
                    .origins
                    .push(RecordingCapabilityOrigin::LaunchFirstInstruction);
            }
            if saved {
                side.push(SAVE_PROFILE.fence);
                capability.origins.push(crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment);
            }
            if saved && self.mame_features().contains("neogeo_controller_read_v1") {
                side.extend([pad::READ, pad::FENCE]);
                capability.poll_replay = Some(PollReplayFormat::NeoGeoControllerV1);
                capability.poll_replay_origins = vec![
                    RecordingCapabilityOrigin::ExternalSaveAlignment,
                    RecordingCapabilityOrigin::NextFrameBoundary,
                ];
            }
            for id in side {
                let class = registry
                    .get(id)
                    .map_err(|e| BridgeError::BadState(e.to_string()))?;
                capability.event_classes.push(serde_json::from_value(json!({"id":id,"contract_sha256":class.contract_sha256,"clock_domains":[class.clock_domain],"exact":true})).map_err(|e|BridgeError::BadState(e.to_string()))?);
            }
            capability.revision = capability
                .computed_revision()
                .map_err(|e| BridgeError::BadState(e.to_string()))?;
            capability
                .validate(&registry)
                .map_err(|e| BridgeError::BadState(e.to_string()))?;
        }
        self.recording = Some(Recorder {
            host,
            loaded_rom_regions: regions,
            content,
            capability,
            saved,
        });
        Ok(())
    }
    pub(super) fn record_window(&mut self, params: &Value) -> BridgeResult<Value> {
        let req: archive::Window = serde_json::from_value(params.clone())
            .map_err(|e| BridgeError::BadParams(e.to_string()))?;
        let rec = self
            .recording
            .as_ref()
            .ok_or_else(|| BridgeError::Unsupported("recording not admitted".into()))?;
        let from_save = req.save_start.is_some();
        let cold = req.origin
            == crate::bundle::recording_manifest::RecordingOrigin::LaunchFirstInstruction;
        let packed = req.selects(BLOCK.opcode);
        let extended = req.selects(consumed_recording::BRANCH.opcode);
        let word_profile = if extended {
            consumed_recording::BRANCH
        } else {
            consumed_recording::PROFILE
        };
        let words = req.selects(word_profile.opcode);
        if words
            && (!rec
                .capability
                .event_classes
                .iter()
                .any(|c| c.id == word_profile.opcode)
                || req.origin
                    != crate::bundle::recording_manifest::RecordingOrigin::NextFrameBoundary
                || from_save
                || req.poll_replay.is_some()
                || req.profile_index(&[word_profile]).is_err()
                || !["frame_boundary", "frame_completed", word_profile.fence]
                    .iter()
                    .all(|id| req.selects(id)))
        {
            return Err(BridgeError::BadParams(
                "consumed 68000 words require an ordinary four-class field".into(),
            ));
        }
        let main = if words {
            word_profile
        } else if packed && cold {
            COLD_BLOCK
        } else if packed {
            BLOCK
        } else if cold {
            COLD
        } else if from_save {
            SAVE_PROFILE
        } else {
            PROFILE
        };
        if packed
            && (!rec
                .capability
                .event_classes
                .iter()
                .any(|c| c.id == BLOCK.opcode)
                || from_save
                || req.profile_index(&[main]).is_err()
                || ![main.fence, main.opcode, "frame_boundary", "frame_completed"]
                    .iter()
                    .all(|id| req.selects(id)))
        {
            return Err(BridgeError::BadParams(
                "incomplete Neo Geo packed CPU profile".into(),
            ));
        }
        if cold
            && (!rec
                .capability
                .origins
                .contains(&RecordingCapabilityOrigin::LaunchFirstInstruction)
                || req.profile_index(&[main]).is_err()
                || ![main.fence, main.opcode, "frame_boundary", "frame_completed"]
                    .iter()
                    .all(|c| req.selects(c)))
        {
            return Err(BridgeError::BadParams(
                "cold Neo Geo recording requires both native CPU fences and frame boundaries"
                    .into(),
            ));
        }
        if let Some(input) = &req.save_start {
            self.admit_recording_save(input, &req)?;
        }
        let views = [main, sound_recording::PROFILE, joint_recording::PROFILE];
        let transfer = req.selects(joint_recording::TRANSFER);
        let latch_classes = [
            if transfer {
                joint_recording::TRANSFER
            } else {
                joint_recording::SIDE[0]
            },
            joint_recording::SIDE[1],
        ];
        let controller = req.selects(pad::READ) || req.selects(pad::FENCE);
        let index = if controller {
            if rec.capability.poll_replay != Some(PollReplayFormat::NeoGeoControllerV1)
                || !pad::classes(from_save).iter().all(|id| req.selects(id))
                || !pad::valid_machine_plan(&self.system, req.poll_replay.as_ref())
            {
                return Err(BridgeError::BadParams(
                    "incomplete Neo Geo controller recording profile".into(),
                ));
            }
            req.profile_index_with_side_events(
                std::slice::from_ref(&main),
                &[pad::READ, pad::FENCE],
            )
        } else {
            if req.poll_replay.is_some() {
                return Err(BridgeError::BadParams(
                    "Neo Geo replay requires the controller recording profile".into(),
                ));
            }
            req.profile_index_with_side_events(&views, &latch_classes)
        }
        .map_err(map_archive)?;
        if latch_classes
            .iter()
            .any(|id| req.selects(id) != (index == 2))
        {
            return Err(BridgeError::BadParams(
                "joint capture requires both audio latch classes".into(),
            ));
        }
        req.validate(
            &views[index],
            &rec.capability,
            self.env.launch_id.as_deref(),
        )
        .map_err(map_archive)?;
        if req.content_identity.sha1 != rec.content.sha1
            || req.content_identity.sha256 != rec.content.sha256
            || req.content_identity.bytes != rec.content.bytes
        {
            return Err(BridgeError::BadState(
                "recording content differs from staged Neo Geo launch".into(),
            ));
        }
        self.require_frozen("record_window")?;
        self.drain_breakpoint_packets()?;
        if !self.events.is_empty() || self.recording_packet("haltstate", "")? != "frozen" {
            return Err(BridgeError::BadState(
                "recording requires a verified park and drained breakpoint events".into(),
            ));
        }
        let cancel = self.request_cancellation.clone().unwrap_or_default();
        let progress = self.recording_progress.clone();
        let (last, terminal) = if extended {
            archive::record(
                &mut consumed_recording::Words::<_, true>(self),
                &req,
                progress,
                cancel,
            )
        } else if words {
            archive::record(
                &mut consumed_recording::Words::<_, false>(self),
                &req,
                progress,
                cancel,
            )
        } else if index == 2 {
            archive::record(
                &mut joint_recording::Joint::new(self, transfer),
                &req,
                progress,
                cancel,
            )
        } else if index == 1 {
            archive::record(
                &mut sound_recording::Sound {
                    host: self,
                    endpoint: None,
                },
                &req,
                progress,
                cancel,
            )
        } else {
            self.recording_save_sha256 = req
                .save_start
                .as_ref()
                .map(|s| s.declaration.sha256.clone());
            self.controller_recording = controller
                .then(|| controller_recording::ControllerRecording::new(req.poll_replay.clone()));
            self.packed = packed.then_some((0, 0));
            self.cold_archive = cold;
            let result = if packed
                && req.frames > 1
                && req.event_limit() >= 1026 * req.frames + 2
                && req.byte_limit() >= 1024 * 1024 * req.frames
                && self.mame_features().contains("neogeo_m68k_burst_v1")
            {
                archive::record(
                    &mut blocks::burst::Burst::new(self, req.frames),
                    &req,
                    progress,
                    cancel,
                )
            } else {
                archive::record(self, &req, progress, cancel)
            };
            self.packed_frame.clear();
            self.packed = None;
            self.cold_archive = false;
            self.cold_vector = None;
            self.controller_recording = None;
            self.recording_save_sha256 = None;
            result
        }
        .map_err(map_archive)?;
        self.last_recording = Some(last);
        Ok(terminal)
    }
}
impl<G: GdbTransport> Source<STRIDE> for NeoGeoBridge<G> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn selected_profile(&self) -> &'static Profile {
        if self.packed.is_some() && self.cold_archive {
            &COLD_BLOCK
        } else if self.packed.is_some() {
            &BLOCK
        } else if self.cold_archive {
            &COLD
        } else if self.recording_save_sha256.is_some() {
            &SAVE_PROFILE
        } else {
            &PROFILE
        }
    }
    fn restore_position(
        &mut self,
        start: &crate::bundle::save_start::SaveStartInput,
        _plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> archive::Result<Fence> {
        let f = self
            .restore_recording_save(start)
            .map_err(archive::protocol)?;
        self.arm_controller(f, true)?;
        Ok(f)
    }
    fn fence_payload(&self, fence: Fence, closing: bool) -> archive::Result<Value> {
        let mut p = json!({"ordinal":fence.ordinal,"epoch":fence.epoch,"closing":closing});
        if let Some((pc, sp)) = self.cold_vector {
            p["reset_pc"] = json!(pc);
            p["reset_sp"] = json!(sp);
        }
        if let Some(save) = &self.recording_save_sha256 {
            p["save_sha256"] = json!(save);
        }
        Ok(p)
    }
    fn frame(&mut self) -> archive::Result<u64> {
        self.recording_packet("frame", "")
            .map_err(archive::protocol)?
            .parse()
            .map_err(archive::protocol)
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        self.cold_vector = Some(self.cold_vector()?);
        self.position()?
            .filter(|f| f.frame == 0 && f.epoch == 1 && f.ordinal == 0 && f.tick == 0)
            .ok_or_else(|| archive::protocol("cold Neo Geo native coordinate moved"))
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let raw = self
            .recording_packet("m68ktraceposition", "")
            .map_err(archive::protocol)?;
        let saved = raw == "OFF_FENCE";
        let pos = if saved {
            self.try_marked_screen()?
        } else {
            Some(archive::position(&raw, false)?.0)
        };
        if let Some(f) = pos {
            self.observe_controller(f, saved)?;
        }
        Ok(pos)
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let raw = self
            .recording_packet(
                "m68ktracestart",
                &format!("{},{}", open.frame, PROFILE.rows),
            )
            .map_err(archive::protocol)?;
        if raw == "OFF_FENCE" && self.try_marked_screen()? == Some(open) {
            let f = self.arm_saved_cpu(open).map_err(archive::protocol)?;
            self.arm_controller(f, true)?;
            return Ok(f);
        }
        let f = archive::position(&raw, false)?.0;
        self.arm_controller(f, false)?;
        Ok(f)
    }
    fn step(&mut self) -> archive::Result<()> {
        let outcome = self
            .owned_frame_step(1, self.request_cancellation.clone().unwrap_or_default())
            .map_err(archive::protocol)?;
        if outcome["status"] != "completed" {
            return Err(archive::protocol(format!(
                "MAME frame interrupted: {}",
                outcome["reason"]
            )));
        }
        Ok(())
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let transfer = self
            .packed
            .is_some()
            .then(blocks::FrameTransfer::reserve)
            .transpose()?;
        let cmd = if transfer.is_some() {
            "m68kpackedframe"
        } else {
            "m68ktracefinish"
        };
        let reply = self.recording_packet(cmd, "").map_err(archive::protocol)?;
        if reply == "TRACE_LOST" {
            return Err(archive::Error::Loss(
                "native dispatch interval incomplete".into(),
            ));
        }
        let result = archive::position(&reply, true)?;
        if let Some(transfer) = transfer {
            let first = result
                .0
                .ordinal
                .checked_sub(result.1)
                .ok_or_else(|| archive::protocol("invalid MAME sealed range"))?;
            self.packed_frame = transfer.read(result.1)?;
            self.packed = Some((first, result.1));
        }
        self.finish_controller(result.0)?;
        Ok(result)
    }
    fn block_count(&self) -> Option<u64> {
        self.packed.map(|(_, count)| count.div_ceil(128))
    }
    fn block(&mut self, index: u64) -> archive::Result<Vec<u8>> {
        let (first, rows) = self
            .packed
            .ok_or_else(|| archive::protocol("unselected MAME packed page"))?;
        let offset = index
            .checked_mul(128)
            .filter(|&pos| pos < rows)
            .ok_or_else(|| archive::protocol("MAME packed page bounds"))?;
        let count = (rows - offset).min(128);
        let raw = self
            .packed_frame
            .get(96 * offset as usize..96 * (offset + count) as usize)
            .ok_or_else(|| archive::protocol("missing sealed MAME data"))?;
        blocks::encode(raw, first + offset, count as usize)
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let raw = self
            .recording_packet("m68ktracepart", &format!("{offset},{count}"))
            .map_err(archive::protocol)?;
        hex::decode(raw).map_err(archive::protocol)
    }
    fn decode(row: &[u8; STRIDE], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        let u64_at = |i| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
        let u32_at = |i| u32::from_le_bytes(row[i..i + 4].try_into().unwrap());
        let u16_at = |i| u16::from_le_bytes(row[i..i + 2].try_into().unwrap());
        if u64_at(0) != ordinal {
            return Err(archive::protocol("MAME dispatch ordinal gap"));
        }
        let mut payload = json!({"ordinal":ordinal,"epoch":epoch,"pc":u32_at(16),"opcode":u16_at(20),
            "sr":u16_at(22),"usp":u32_at(88),"ssp":u32_at(92)});
        for i in 0..8 {
            payload[format!("d{i}")] = json!(u32_at(24 + i * 4));
            payload[format!("a{i}")] = json!(u32_at(56 + i * 4));
        }
        Ok((u64_at(8), payload))
    }
    fn acquired_replay(&self) -> bool {
        self.controller_recording
            .as_ref()
            .is_some_and(|s| s.acquired)
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        self.controller_recording.as_ref()?.cursor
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
    fn complete_inputs(&self) -> archive::Result<()> {
        if let Some(s) = &self.controller_recording {
            s.complete_inputs()?;
        }
        Ok(())
    }
    fn clear(&mut self) -> archive::Result<()> {
        let pad = if self.controller_recording.is_some() {
            self.release_native_trace("neopadtraceclear")
        } else {
            Ok(())
        };
        pad.and(self.release_native_trace("m68ktraceclear"))
    }
    fn set_deadline(&mut self, deadline: Instant) {
        self.recording_deadline = Some(deadline);
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.cleanup_native_trace("m68ktraceclear")
    }
}
impl<G: GdbTransport> NeoGeoBridge<G> {
    pub(super) fn release_native_trace(&mut self, command: &str) -> archive::Result<()> {
        let raw = self
            .recording_packet(command, "")
            .map_err(archive::protocol)?;
        if raw != "OK" {
            return Err(archive::protocol(format!(
                "MAME could not release trace: {raw}"
            )));
        }
        Ok(())
    }
    pub(super) fn cleanup_native_trace(&mut self, command: &str) -> archive::Result<u64> {
        self.recording_deadline = Some(Instant::now() + Duration::from_secs(1));
        let result = (|| {
            if self.controller_recording.is_some() && command == "m68ktraceclear" {
                <Self as Source<STRIDE>>::clear(self)?;
            } else {
                self.release_native_trace(command)?;
            }
            if self.backend_terminal()
                || self
                    .recording_packet("haltstate", "")
                    .map_err(archive::protocol)?
                    != "frozen"
            {
                return Err(archive::protocol(
                    "MAME recording cleanup could not verify native halt",
                ));
            }
            self.frame()
        })();
        self.recording_deadline = None;
        if let Err(error) = &result {
            self.control_fatal = Some(error.to_string())
        }
        result
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
