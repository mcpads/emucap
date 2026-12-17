//! EE interpreter dispatch at the native CPU-thread VSync fence.
use super::*;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use serde::Deserialize;

const ROW_BYTES: usize = 148 * 8;
const PROFILE: Profile = Profile {
    opcode: "ps2_ee_instruction",
    fence: "ps2_ee_instruction_fence",
    clock: EE_CLOCK_DOMAIN,
    page: 256,
    rows: 1_120_384,
};

pub(super) const BLOCK_PROFILE: Profile = Profile {
    opcode: "ps2_ee_instruction_block",
    rows: 16_000_000,
    ..PROFILE
};
pub(crate) const IOP: Profile = Profile {
    opcode: "ps2_iop_instruction_block",
    fence: "ps2_iop_instruction_fence",
    clock: "pcsx2.iop_interpreter_cycle",
    rows: 4_000_000,
    page: 256,
};
use crate::launch::pcsx2::Secondary;
pub(crate) const VU0: Profile = Profile {
    opcode: "ps2_vu0_micro_block",
    fence: "ps2_vu0_micro_fence",
    clock: "pcsx2.vu0_micro_pair_cycles",
    ..IOP
};
const VU1: Profile = Profile {
    opcode: "ps2_vu1_micro_block",
    fence: "ps2_vu1_micro_fence",
    clock: "pcsx2.vu1_micro_pair_cycles",
    ..IOP
};
fn secondary_profile(cpu: Secondary) -> &'static Profile {
    match cpu {
        Secondary::Iop => &IOP,
        Secondary::Vu0 => &VU0,
        Secondary::Vu1 => &VU1,
    }
}
const SAVED: Profile = Profile {
    fence: crate::bundle::ps2_save_boundary::FENCE,
    ..BLOCK_PROFILE
};
const BIOS: Profile = Profile {
    fence: crate::bundle::ps2_elf_entry::BIOS_FENCE,
    ..BLOCK_PROFILE
};
const ENTRY: Profile = Profile {
    fence: crate::bundle::ps2_elf_entry::FENCE,
    ..BLOCK_PROFILE
};
use super::elf_entry::Entry;
const PROFILES: [Profile; 2] = [PROFILE, BLOCK_PROFILE];

#[derive(Clone, Deserialize)]
pub(super) struct Identity {
    pub(super) primary_content_sha256: String,
    pub(super) host_binary_sha256: String,
    pub(super) host_patchset_sha256: String,
    host_source_commit: String,
    pub(super) runtime_components_sha256: String,
    pub(super) firmware_manifest_sha256: String,
    #[serde(default)]
    pub(super) firmware_members: std::collections::BTreeMap<String, String>,
    upstream: String,
}
impl<T: PineTransport> Pcsx2Bridge<T> {
    pub(super) fn recording_eligible(&self) -> bool {
        self.owned_control
            && self.ee_clock
            && self.launch_id.is_some()
            && self.record_identity.is_some()
    }

    pub(super) fn live_recording_capability(
        &mut self,
    ) -> BridgeResult<crate::live::recording_capability::RecordingCapability> {
        if let Some(cpu) = self.secondary {
            if self.record_call(cpu.pine_base(), &[])?.is_none() {
                return Err(Pcsx2BridgeError::BadState(
                    "selected secondary interpreter changed".into(),
                ));
            }
        }
        let base = capability_for_engines(
            self.host_api >= 13,
            self.elf_entry.is_some(),
            self.bios_reset,
            self.secondary,
            self.host_api >= 22,
        )?;
        if !self.sio2_eligible()? {
            return Ok(base);
        }
        archive::input_capability(
            &base,
            [sio2::READ, sio2::FENCE],
            crate::bundle::recording_manifest::PollReplayFormat::Pcsx2Sio2V1,
        )
        .map_err(|e| Pcsx2BridgeError::Protocol(e.to_string()))
    }
    pub(super) fn advertise_recording(
        &mut self,
        value: &mut Value,
        hello: bool,
    ) -> BridgeResult<()> {
        if !self.recording_eligible() {
            return Ok(());
        }
        let cap = self.live_recording_capability()?;
        if self.host_api >= 13 {
            value["methods"].as_array_mut().unwrap().extend([
                json!("save_state_marked"),
                json!("calibrate_saved_dispatch"),
            ]);
        }
        value["methods"]
            .as_array_mut()
            .unwrap()
            .push(json!("record_window"));
        value["capability_notes"]["implemented_methods"] = value["methods"].clone();
        if self.host_api >= 14 {
            if hello {
                value["host_features"] = json!(["effective_recording_capability"]);
            } else {
                value["effective_recording_capability"] = json!(cap);
            }
        }
        if hello {
            let id = self.record_identity.as_ref().unwrap();
            value["host_build"] = json!({"binary_sha256":id.host_binary_sha256,"patchset_sha256":id.host_patchset_sha256,
                "commit":id.host_source_commit,"upstream":id.upstream,"runtime_components_sha256":id.runtime_components_sha256,
                "firmware_manifest_sha256":id.firmware_manifest_sha256});
            value["recording"] = json!(cap);
        } else {
            let frame = if value["state"] == "frozen" {
                self.record_frame().ok()
            } else {
                None
            };
            value["recording"] = json!({"capability_revision":cap.revision,"frame":frame,"frame_domain":"pcsx2.vsync_start",
                "active":false,"last":self.last_recording});
        }
        if let Some(cpu) = self.secondary {
            let profile = cpu.identity();
            value["execution_profile"] = json!(profile);
            if !hello {
                value["recording"]["execution_profile"] = json!(profile);
            }
        }
        if let Some(entry) = self.elf_entry {
            let identity = if self.bios_reset {
                crate::launch::pcsx2::bios_reset_profile()
            } else {
                crate::launch::pcsx2::elf_entry_profile()
            };
            if !hello {
                value["recording"]["execution_profile"] = json!(identity);
            }
            value["execution_profile"] = json!(identity);
            value["launch_start"] = json!({"kind":if self.bios_reset {"bios_reset_vector"} else {"direct_elf_entry"},"boundary":"pre_first_instruction","controlled":true,"pc":entry.pc,"opcode":entry.word,"frame":entry.fence.frame,"ordinal":entry.fence.ordinal,"tick":entry.fence.tick,"epoch":entry.fence.epoch});
            if hello {
                value["host_features"] =
                    json!(["effective_recording_capability", "controlled_start"]);
            }
        }
        Ok(())
    }

    pub(super) fn record_call(&mut self, op: u8, args: &[u8]) -> BridgeResult<Option<Vec<u8>>> {
        let mut r = self.command(op, args)?;
        match r
            .get(..4)
            .and_then(|v| v.try_into().ok())
            .map(u32::from_le_bytes)
        {
            Some(1) => Ok(Some(r.split_off(4))),
            Some(0) if r.len() == 4 => Ok(None),
            _ => Err(Pcsx2BridgeError::Protocol(
                "invalid EE recording reply".into(),
            )),
        }
    }
    pub(super) fn record_frame(&mut self) -> BridgeResult<u64> {
        let r = self
            .record_call(0xa3, &[])?
            .ok_or_else(|| Pcsx2BridgeError::BadState("EE is not parked".into()))?;
        read_word(&r).map_err(|e| Pcsx2BridgeError::Protocol(e.to_string()))
    }
    pub(super) fn check_boot(&mut self) -> BridgeResult<()> {
        let wire = self.command(0xa4, &[])?;
        let mut cursor = SliceCursor::new(&wire);
        let length = cursor.u32()? as usize;
        let selected = wire
            .get(4..)
            .filter(|p| p.len() == length)
            .and_then(|p| std::str::from_utf8(p).ok())
            .map(std::path::Path::new);
        if selected.is_none() || selected != self.recording_boot_path.as_deref() {
            return Err(Pcsx2BridgeError::BadState(
                "native PCSX2 boot mount differs from the managed recording identity".into(),
            ));
        }
        Ok(())
    }
    pub(super) fn record_window(&mut self, v: &Value) -> BridgeResult<Value> {
        if !self.recording_eligible() || !self.breakpoints.is_empty() {
            return Err(Pcsx2BridgeError::BadState(
                "EE recording requires an owned interpreter without active debugger hooks".into(),
            ));
        }
        self.check_boot()?;
        let req: archive::Window = serde_json::from_value(v.clone())
            .map_err(|e| Pcsx2BridgeError::BadParams(e.to_string()))?;
        if req.selects(sif_archive::PROFILE.opcode) || req.selects(sif_archive::PROFILE.fence) {
            return self.sif_window(&req);
        }
        let saved = req.save_start.is_some();
        let boot_profile = if self.bios_reset { &BIOS } else { &ENTRY };
        let entry = req.selects(boot_profile.fence);
        if entry
            && (self.bios_reset
                != (req.origin == crate::bundle::recording_manifest::RecordingOrigin::ResetRelease))
        {
            return Err(Pcsx2BridgeError::BadParams(
                "wrong native boot origin".into(),
            ));
        }
        let secondary = [Secondary::Iop, Secondary::Vu0, Secondary::Vu1]
            .into_iter()
            .find(|cpu| {
                let profile = secondary_profile(*cpu);
                req.selects(profile.opcode) || req.selects(profile.fence)
            });
        if secondary.is_some()
            && (self.secondary != secondary
                || saved
                || entry
                || req.origin
                    != crate::bundle::recording_manifest::RecordingOrigin::NextFrameBoundary)
        {
            return Err(Pcsx2BridgeError::BadParams(
                "secondary processor needs its selected native VSync profile".into(),
            ));
        }
        let profiles = if let Some(cpu) = secondary {
            std::slice::from_ref(secondary_profile(cpu))
        } else if entry && self.elf_entry.is_some() {
            std::slice::from_ref(boot_profile)
        } else if saved && self.host_api >= 13 {
            std::slice::from_ref(&SAVED)
        } else {
            &PROFILES[..]
        };
        let joint = req.selects(sio2::READ);
        if joint != req.selects(sio2::FENCE)
            || joint
                && (!req.selects(BLOCK_PROFILE.opcode)
                    || !req.selects(if saved { SAVED.fence } else { PROFILE.fence })
                    || !req.selects("frame_boundary")
                    || !req.selects("frame_completed")
                    || !self.sio2_eligible()?)
        {
            return Err(Pcsx2BridgeError::BadParams(
                "unsupported SIO2 scope or topology".into(),
            ));
        }
        let index = req
            .profile_index_with_side_events(profiles, &[sio2::READ, sio2::FENCE])
            .map_err(|e| Pcsx2BridgeError::BadParams(e.to_string()))?;
        req.validate(
            &profiles[index],
            &self.live_recording_capability()?,
            self.launch_id.as_deref(),
        )
        .map_err(|e| Pcsx2BridgeError::BadParams(e.to_string()))?;
        if req.content_identity.sha256.as_ref()
            != self
                .record_identity
                .as_ref()
                .map(|id| &id.primary_content_sha256)
        {
            return Err(Pcsx2BridgeError::BadState(
                "EE recording requires the identified managed content".into(),
            ));
        }
        let progress = self.recording_progress.clone();
        let cancel = self.request_cancellation.clone().unwrap_or_default();
        self.recording_secondary = secondary;
        self.recording_entry = entry;
        self.first_entry_block = entry;
        self.recording_blocks = (index == 1 || saved || entry || secondary.is_some()).then_some(0);
        self.saved_sha = req
            .save_start
            .as_ref()
            .map(|s| s.declaration.sha256.clone());
        self.sio2 = joint.then(|| sio2::Recording {
            plan: req
                .poll_replay
                .as_ref()
                .map(|p| p.entries.iter().map(|e| e.controller_word as u16).collect()),
            ..Default::default()
        });
        let r = archive::record(self, &req, progress, cancel);
        self.sio2 = None;
        self.recording_secondary = None;
        self.recording_blocks = None;
        self.recording_entry = false;
        self.first_entry_block = false;
        self.saved_sha = None;
        self.expected_first = None;
        self.io_deadline = None;
        let (last, result) = r.map_err(|e| Pcsx2BridgeError::Emulator(e.to_string()))?;
        self.last_recording = Some(last);
        Ok(result)
    }
}
#[cfg(test)]
pub(crate) fn capability(
    saved: bool,
) -> BridgeResult<crate::live::recording_capability::RecordingCapability> {
    capability_with_entry(saved, false)
}
#[cfg(test)]
pub(crate) fn capability_with_entry(
    saved: bool,
    entry: bool,
) -> BridgeResult<crate::live::recording_capability::RecordingCapability> {
    capability_with_boot(saved, entry, false)
}
#[cfg(test)]
pub(crate) fn capability_with_boot(
    saved: bool,
    entry: bool,
    bios: bool,
) -> BridgeResult<crate::live::recording_capability::RecordingCapability> {
    capability_for_engines(saved, entry, bios, None, false)
}
pub(crate) fn capability_for_engines(
    saved: bool,
    entry: bool,
    bios: bool,
    secondary: Option<Secondary>,
    sif: bool,
) -> BridgeResult<crate::live::recording_capability::RecordingCapability> {
    let mut views = vec![PROFILE, BLOCK_PROFILE];
    if sif && secondary == Some(Secondary::Iop) {
        views.push(sif_archive::PROFILE);
    }
    if let Some(cpu) = secondary {
        views.push(*secondary_profile(cpu));
    }
    if saved {
        views.push(SAVED);
    }
    if entry {
        views.push(if bios { BIOS } else { ENTRY });
    }
    let mut cap =
        archive::profiles_capability(&views, PROFILE.rows + 4, 3 * 1024 * 1024 * 1024, 120000)
            .map_err(|e| Pcsx2BridgeError::Protocol(e.to_string()))?;
    if entry {
        cap.origins.push(if bios {
            crate::live::recording_capability::RecordingCapabilityOrigin::ResetRelease
        } else {
            crate::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction
        });
    }
    if saved {
        cap.origins.push(
            crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment,
        );
        cap.revision = cap
            .computed_revision()
            .map_err(|e| Pcsx2BridgeError::Protocol(e.to_string()))?;
    }
    Ok(cap)
}
pub(super) fn read_word(raw: &[u8]) -> archive::Result<u64> {
    Ok(u64::from_le_bytes(raw.try_into().map_err(|_| {
        archive::protocol("invalid EE recording word")
    })?))
}
pub(super) fn fence(raw: &[u8]) -> archive::Result<Fence> {
    if raw.len() != 32 {
        return Err(archive::protocol("invalid EE fence size"));
    }
    let f = Fence {
        frame: read_word(&raw[0..8])?,
        epoch: read_word(&raw[8..16])?,
        ordinal: read_word(&raw[16..24])?,
        tick: read_word(&raw[24..])?,
    };
    if f.epoch == 0 {
        return Err(archive::protocol("invalid EE epoch"));
    }
    Ok(f)
}
impl<T: PineTransport> Source<ROW_BYTES> for Pcsx2Bridge<T> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn selected_profile(&self) -> &'static Profile {
        if let Some(cpu) = self.recording_secondary {
            secondary_profile(cpu)
        } else if self.recording_entry {
            if self.bios_reset {
                &BIOS
            } else {
                &ENTRY
            }
        } else if self.saved_sha.is_some() {
            &SAVED
        } else if self.recording_blocks.is_some() {
            &BLOCK_PROFILE
        } else {
            &PROFILE
        }
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        self.sio2.as_ref().and_then(|s| s.cursor)
    }
    fn acquired_replay(&self) -> bool {
        self.sio2.as_ref().is_some_and(|s| s.acquired)
    }
    fn complete_inputs(&self) -> archive::Result<()> {
        if self.first_entry_block {
            return Err(archive::protocol("missing first EE ELF dispatch"));
        }
        if self
            .sio2
            .as_ref()
            .is_some_and(|s| s.plan.as_ref().is_some_and(|plan| plan.len() != s.consumed))
        {
            return Err(archive::protocol("unused SIO2 replay entries"));
        }
        Ok(())
    }
    fn response_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: archive::ResponsePosition,
        last: archive::ResponsePosition,
    ) -> archive::Result<std::collections::VecDeque<archive::DispatchSideEvent>> {
        self.sio2_events(open, close, first, last)
    }
    fn block_count(&self) -> Option<u64> {
        self.recording_blocks
    }
    fn block(&mut self, index: u64) -> archive::Result<Vec<u8>> {
        let index = u32::try_from(index).map_err(archive::protocol)?;
        let block = self
            .record_call(
                if let Some(cpu) = self.recording_secondary {
                    cpu.pine_base() + 4
                } else {
                    0xa7
                },
                &index.to_le_bytes(),
            )
            .map_err(archive::protocol)?
            .ok_or_else(|| archive::protocol("sealed EE block refused"))?;
        if index == 0 {
            if let Some(expected) = self.expected_first.take() {
                if marked::first_row(&block).map_err(archive::protocol)? != expected {
                    return Err(archive::protocol(
                        "first EE dispatch differs from calibrated state",
                    ));
                }
            }
        }
        self.check_first_entry_block(&block)?;
        Ok(block)
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        let mut p = json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing});
        if let Some(sha) = &self.saved_sha {
            p["save_sha256"] = json!(sha);
        }
        if self.recording_entry {
            let e = self
                .elf_entry
                .ok_or_else(|| archive::protocol("missing EE entry"))?;
            p["entry_pc"] = json!(e.pc);
            p["entry_opcode"] = json!(e.word);
            p["entry_tick"] = json!(e.fence.tick);
            p["entry_ordinal"] = json!(e.fence.ordinal);
            p["entry_frame"] = json!(e.fence.frame);
            let id = self
                .record_identity
                .as_ref()
                .ok_or_else(|| archive::protocol("missing PS2 boot identity"))?;
            if self.bios_reset {
                p["firmware_members_le"] = json!(hex::encode(
                    serde_json::to_vec(&id.firmware_members).map_err(archive::protocol)?
                ));
            } else {
                p["initial_partial_frame"] = json!(!closing);
                p["elf_sha256"] = json!(id.primary_content_sha256);
            }
        }
        Ok(p)
    }
    fn reset_position(&mut self) -> archive::Result<Fence> {
        if !self.bios_reset || !self.recording_entry {
            return Err(archive::protocol("fresh BIOS reset position required"));
        }
        self.launch_position()
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        let data = self
            .record_call(0xaf, &[])
            .map_err(archive::protocol)?
            .ok_or_else(|| archive::protocol("untouched ELF entry required"))?;
        let e = Entry::parse(&data)?;
        if Some(e) != self.elf_entry {
            return Err(archive::protocol("ELF entry moved"));
        }
        Ok(e.fence)
    }
    fn restore_position(
        &mut self,
        save: &crate::bundle::save_start::SaveStartInput,
        _plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> archive::Result<Fence> {
        let bytes = save.acquire().map_err(archive::protocol)?;
        let (marker, raw) =
            crate::bundle::ps2_save_boundary::unpack(&bytes, true).map_err(archive::protocol)?;
        if !matches!(&save.declaration.alignment,crate::bundle::save_start::InstructionBoundary::Ps2Ee(b) if **b==marker)
        {
            return Err(archive::protocol("declared EE marker differs"));
        }
        let f = self
            .marked_restore(&marker, raw)
            .map_err(archive::protocol)?;
        self.expected_first = marker.first_tick.zip(marker.first_cells_le);
        self.sio2_cursor(f)?;
        if self.start(f)? != f {
            return Err(archive::protocol("saved EE arm moved from restored VSync"));
        }
        Ok(f)
    }
    fn frame(&mut self) -> archive::Result<u64> {
        self.record_frame().map_err(archive::protocol)
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let result = self
            .record_call(
                if let Some(cpu) = self.recording_secondary {
                    cpu.pine_base() + 1
                } else {
                    0x9e
                },
                &[],
            )
            .map_err(archive::protocol)?
            .as_deref()
            .map(fence)
            .transpose()?;
        if let Some(f) = result {
            self.sio2_cursor(f)?;
        }
        Ok(result)
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let mut b = open.frame.to_le_bytes().to_vec();
        b.extend_from_slice(&(self.selected_profile().rows as u32).to_le_bytes());
        if self.recording_entry && self.elf_entry.is_some_and(|e| e.fence == open) {
            let data = self
                .record_call(0xb0, &b)
                .map_err(archive::protocol)?
                .ok_or_else(|| archive::protocol("ELF entry arm refused"))?;
            let e = Entry::parse(&data)?;
            if Some(e) != self.elf_entry {
                return Err(archive::protocol("ELF entry changed during arm"));
            }
            return Ok(e.fence);
        }
        let op = if let Some(cpu) = self.recording_secondary {
            cpu.pine_base() + 2
        } else if self.recording_blocks.is_some() {
            0xa5
        } else {
            0x9f
        };
        let armed = fence(
            &self
                .record_call(op, &b)
                .map_err(archive::protocol)?
                .ok_or_else(|| archive::protocol("EE opening fence refused"))?,
        )?;
        self.sio2_start(armed)?;
        Ok(armed)
    }
    fn step(&mut self) -> archive::Result<()> {
        let r = self.owned_frame_step(1).map_err(archive::protocol)?;
        if r["status"] != "completed" || r["advanced"] != 1 {
            return Err(archive::protocol("EE frame advance interrupted"));
        }
        Ok(())
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let blocks = self.recording_blocks.is_some();
        let op = if let Some(cpu) = self.recording_secondary {
            cpu.pine_base() + 3
        } else if blocks {
            0xa6
        } else {
            0xa0
        };
        let b = self
            .record_call(op, &[])
            .map_err(archive::protocol)?
            .ok_or_else(|| archive::protocol("EE closing fence refused"))?;
        if b.len() != if blocks { 56 } else { 48 } {
            return Err(archive::protocol("invalid EE closing receipt"));
        }
        if blocks {
            self.recording_blocks = Some(read_word(&b[48..56])?);
        }
        if read_word(&b[40..48])? != 0 {
            return Err(archive::Error::Loss(
                "EE native dispatch buffer exhausted".into(),
            ));
        }
        Ok((fence(&b[..32])?, read_word(&b[32..40])?))
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let mut b = u32::try_from(offset)
            .map_err(archive::protocol)?
            .to_le_bytes()
            .to_vec();
        b.extend_from_slice(
            &u32::try_from(count)
                .map_err(archive::protocol)?
                .to_le_bytes(),
        );
        self.record_call(0xa1, &b)
            .map_err(archive::protocol)?
            .ok_or_else(|| archive::protocol("EE page refused"))
    }
    fn decode(row: &[u8; ROW_BYTES], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        let mut w = row
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| u64::from_le_bytes(*b));
        if w.next() != Some(ordinal) {
            return Err(archive::protocol("EE native ordinal mismatch"));
        }
        let tick = w.next().unwrap();
        let mut out = json!({"epoch":epoch,"ordinal":ordinal,"pc":w.next(),"opcode":w.next()});
        let delay = w.next().unwrap();
        if delay > 1 {
            return Err(archive::protocol("invalid EE delay-slot bit"));
        }
        out["delay_slot"] = json!(delay == 1);
        for i in 0..32 {
            for h in ["lo", "hi"] {
                out[format!("r{i}_{h}")] = json!(w.next().unwrap());
            }
        }
        for k in ["hi_lo", "hi_hi", "lo_lo", "lo_hi", "sa"] {
            out[k] = json!(w.next().unwrap())
        }
        for prefix in ["cp0_", "fpr"] {
            for i in 0..32 {
                out[format!("{prefix}{i}")] = json!(w.next().unwrap());
            }
        }
        for k in [
            "fcr0",
            "fcr31",
            "acc",
            "acc_flag",
            "pccr",
            "pcr0",
            "pcr1",
            "cp0_last_cycle",
            "perf0_last_cycle",
            "perf1_last_cycle",
        ] {
            out[k] = json!(w.next().unwrap())
        }
        Ok((tick, out))
    }
    fn clear(&mut self) -> archive::Result<()> {
        self.record_call(
            if let Some(cpu) = self.recording_secondary {
                cpu.pine_base() + 5
            } else {
                0xa2
            },
            &[],
        )
        .map_err(archive::protocol)?
        .ok_or_else(|| archive::protocol("EE buffer release refused"))?;
        Ok(())
    }
    fn set_deadline(&mut self, end: Instant) {
        self.io_deadline = Some(end)
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        let deadline = Instant::now() + owned_frame::STOP_BUDGET;
        self.io_deadline = Some(deadline);
        let r = (|| {
            self.verify_owned_pause(deadline)
                .map_err(archive::protocol)?;
            self.clear()?;
            self.frame()
        })();
        if r.is_err() {
            self.control_unverified = true
        }
        r
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
