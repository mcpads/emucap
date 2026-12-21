//! External saves bind a scheduler-settled screen fence to the first real 68000 dispatch.
use super::recording::map_archive;
use super::*;
use crate::bundle::{
    neogeo_save_boundary as marked,
    save_start::{InstructionBoundary, SaveStartInput},
};
use crate::live::dispatch_recording::{self as archive, Fence, Source, Window};
use crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use tempfile::NamedTempFile;

fn invalid(e: impl ToString) -> BridgeError {
    BridgeError::BadParams(e.to_string())
}

impl<G: GdbTransport> NeoGeoBridge<G> {
    fn saved_recorder(&self) -> BridgeResult<&recording::Recorder> {
        self.recording.as_ref().filter(|r| r.saved).ok_or_else(|| {
            BridgeError::Unsupported("marked Neo Geo scheduler saves unavailable".into())
        })
    }
    fn check_saved_machine(&self, b: &marked::Boundary) -> BridgeResult<()> {
        let r = self.saved_recorder()?;
        if b.system != self.system
            || r.content.sha256.as_ref() != Some(&b.content_sha256)
            || r.loaded_rom_regions["driver"] != b.driver
            || r.host["firmware_manifest_sha256"] != b.firmware_manifest_sha256
            || r.host["loaded_rom_regions_sha256"] != b.loaded_rom_regions_sha256
            || r.host["binary_sha256"] != b.emulator_build
            || r.host["patchset_sha256"] != b.emulator_patchset_sha256
        {
            return Err(invalid(
                "marked state differs from this Neo Geo machine, assets or executable",
            ));
        }
        Ok(())
    }
    pub(super) fn admit_recording_save(
        &self,
        start: &SaveStartInput,
        req: &Window,
    ) -> BridgeResult<()> {
        let InstructionBoundary::NeoM68k(b) = &start.declaration.alignment else {
            return Err(invalid("expected a Neo Geo 68000 save"));
        };
        self.check_saved_machine(b)?;
        if ![
            "frame_boundary",
            "frame_completed",
            marked::CPU,
            marked::FENCE,
        ]
        .iter()
        .all(|c| req.selects(c))
            || !self.breakpoints.is_empty()
        {
            return Err(invalid(
                "saved recording requires the complete main 68000 profile and cleared breakpoints",
            ));
        }
        Ok(())
    }
    fn saved_cursor(&mut self) -> BridgeResult<Fence> {
        let raw = self.recording_packet("m68ktracesavedposition", "")?;
        archive::position(&raw, false)
            .map(|v| v.0)
            .map_err(|_| BridgeError::BadState(format!("unavailable untouched 68000 load: {raw}")))
    }
    pub(super) fn try_marked_screen(&mut self) -> archive::Result<Option<Fence>> {
        let Some(epoch) = self.marked_screen_epoch else {
            return Ok(None);
        };
        let p = self
            .recording_packet("m68ktracesavedposition", "")
            .map_err(archive::protocol)?;
        if p == "OFF_FENCE" {
            return Ok(None);
        }
        let f = archive::position(&p, false)?.0;
        Ok((f.epoch == epoch && f.ordinal == 0).then_some(f))
    }
    pub(super) fn arm_saved_cpu(&mut self, open: Fence) -> BridgeResult<Fence> {
        let packet = self.recording_packet(
            "m68ktracesavedstart",
            &format!("{},{}", open.frame, recording::PROFILE.rows),
        )?;
        if archive::position(&packet, false).map_err(map_archive)?.0 != open {
            return Err(BridgeError::BadState("restored 68000 opening moved".into()));
        }
        Ok(open)
    }
    fn reload_cursor(&mut self, path: &Path, frame: u64, tick: u64) -> BridgeResult<Fence> {
        self.state_lua_cmd("loadsync", path)?;
        let fence = self.saved_cursor()?;
        if fence.ordinal != 0
            || fence.frame != frame
            || fence.tick != tick
            || self.current_frame()? != frame
        {
            return Err(BridgeError::BadState(
                "restored Neo Geo fence differs from saved screen or device cycles".into(),
            ));
        }
        self.frozen = true;
        Ok(fence)
    }
    fn restore_bytes(&mut self, raw: &[u8], b: &marked::Boundary) -> BridgeResult<Fence> {
        self.check_saved_machine(b)?;
        let mut staged = NamedTempFile::new()?;
        staged.write_all(raw)?;
        let f = self.reload_cursor(staged.path(), b.saved_frame, b.opening_tick)?;
        self.marked_screen_epoch = Some(f.epoch);
        Ok(f)
    }
    pub(super) fn restore_recording_save(&mut self, start: &SaveStartInput) -> BridgeResult<Fence> {
        let bytes = start.acquire().map_err(invalid)?;
        let (b, raw) = marked::unpack(&bytes).map_err(invalid)?;
        let restored = self.restore_bytes(raw, &b)?;
        self.arm_saved_cpu(restored)
    }
    pub(super) fn is_marked_state(&self, path: &Path) -> BridgeResult<bool> {
        let mut prefix = [0u8; 8];
        let mut file = std::fs::File::open(path)?;
        match file.read_exact(&mut prefix) {
            Ok(()) => Ok(&prefix == marked::MAGIC),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    pub(super) fn load_verified_state(&mut self, params: &Value) -> BridgeResult<Value> {
        self.require_frozen("load_state_verified")?;
        let expected = params["expected_sha256"]
            .as_str()
            .filter(|s| crate::mame_rom_identity::sha256_text(s))
            .ok_or_else(|| invalid("expected lowercase marked state SHA-256"))?;
        self.load_marked_file(
            &absolute_path(&required_path(params, "path")?)?,
            Some(expected),
        )
    }
    pub(super) fn load_marked_file(
        &mut self,
        path: &Path,
        expected: Option<&str>,
    ) -> BridgeResult<Value> {
        self.saved_recorder()?;
        let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
            path,
            CORE_MAX_RECORDING_STATE_BYTES,
        )?;
        let sha = hex::encode(Sha256::digest(&bytes));
        if expected.is_some_and(|v| v != sha) {
            return Err(invalid("marked Neo Geo state SHA-256 mismatch"));
        }
        let (b, raw) = marked::unpack(&bytes).map_err(invalid)?;
        let f = self.restore_bytes(raw, &b)?;
        Ok(
            json!({"status":"completed","state":"frozen","path":path,"format":"neogeo_m68k_marked_v1","sha256":sha,"bytes":bytes.len(),"frame":f.frame}),
        )
    }
    fn first_dispatch(&mut self, f: Fence, restored: bool) -> BridgeResult<Vec<u8>> {
        if restored {
            self.arm_saved_cpu(f)?;
        } else if <Self as Source<96>>::start(self, f).map_err(map_archive)? != f {
            return Err(BridgeError::BadState(
                "original 68000 screen fence moved".into(),
            ));
        }
        <Self as Source<96>>::step(self).map_err(map_archive)?;
        let (end, count) = <Self as Source<96>>::finish(self).map_err(map_archive)?;
        if f.frame.checked_add(1) != Some(end.frame)
            || end.epoch != f.epoch
            || count == 0
            || f.ordinal.checked_add(count) != Some(end.ordinal)
            || self.current_frame()? != end.frame
        {
            return Err(BridgeError::BadState(
                "no complete first 68000 dispatch interval".into(),
            ));
        }
        let row = <Self as Source<96>>::page(self, 0, 1).map_err(map_archive)?;
        let data: &[u8; 96] = row
            .as_slice()
            .try_into()
            .map_err(|_| invalid("invalid native 68000 row"))?;
        let (tick, _) =
            <Self as Source<96>>::decode(data, f.epoch, f.ordinal).map_err(map_archive)?;
        if !(f.tick..=end.tick).contains(&tick) {
            return Err(invalid("68000 first dispatch outside preview interval"));
        }
        Ok(row)
    }
    pub(super) fn save_marked_state(&mut self, params: &Value) -> BridgeResult<Value> {
        self.require_frozen("save_state_marked")?;
        self.saved_recorder()?;
        let path = absolute_path(&required_path(params, "path")?)?;
        self.drain_breakpoint_packets()?;
        if !self.events.is_empty()
            || !self.breakpoints.is_empty()
            || self.recording_packet("m68kpreviewidle", "")? != "OK"
        {
            return Err(BridgeError::BadState("marking a Neo Geo save requires idle input, cleared breakpoints and a frozen screen fence".into()));
        }
        let f = self.position().map_err(map_archive)?.ok_or_else(|| {
            BridgeError::UnsafeHalt("marking requires a settled main CPU screen fence".into())
        })?;
        let staged = NamedTempFile::new()?.into_temp_path();
        self.state_lua_cmd("savesync", &staged)?;
        let raw = crate::path_safety::read_bounded_regular_file_no_follow(
            &staged,
            CORE_MAX_RECORDING_STATE_BYTES,
        )?;
        if self.position().map_err(map_archive)? != Some(f) {
            return Err(BridgeError::BadState(
                "screen or CPU moved during serialization".into(),
            ));
        }
        let preview = (|| {
            let original = self.first_dispatch(f, false)?;
            self.release_native_trace("m68ktraceclear")
                .map_err(map_archive)?;
            let open = self.reload_cursor(&staged, f.frame, f.tick)?;
            let row = self.first_dispatch(open, true)?;
            if original[8..] != row[8..] {
                return Err(BridgeError::BadState(
                    "first restored opcode, registers or tick differ from uninterrupted execution"
                        .into(),
                ));
            }
            Ok(row)
        })();
        // Restoring the private bytes ends the preview and gives the debugger a fresh epoch.
        // Always attempt rollback, even when the frame, first row or transport failed.
        let release = self.release_native_trace("m68ktraceclear");
        let rollback = self.reload_cursor(&staged, f.frame, f.tick);
        let restored = match rollback {
            Ok(f) => f,
            Err(e) => return self.fail_control(format!("Neo Geo preview restore unverified: {e}")),
        };
        if let Err(err) = release {
            return self.fail_control(format!("Neo Geo preview hook release unverified: {err}"));
        }
        self.marked_screen_epoch = Some(restored.epoch);
        let row = preview?;
        let rec = self.saved_recorder()?;
        let field = |v: &Value, key: &str| {
            v[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid(format!("missing Neo Geo identity {key}")))
        };
        let boundary = marked::Boundary {
            system: self.system.clone(),
            driver: field(&rec.loaded_rom_regions, "driver")?,
            content_sha256: rec
                .content
                .sha256
                .clone()
                .ok_or_else(|| invalid("missing staged content SHA-256"))?,
            emulator_build: field(&rec.host, "binary_sha256")?,
            emulator_patchset_sha256: field(&rec.host, "patchset_sha256")?,
            loaded_rom_regions_sha256: field(&rec.host, "loaded_rom_regions_sha256")?,
            firmware_manifest_sha256: field(&rec.host, "firmware_manifest_sha256")?,
            state_sha256: hex::encode(Sha256::digest(&raw)),
            saved_frame: f.frame,
            opening_tick: f.tick,
            first_row_le: hex::encode(row),
        };
        let packet = marked::mark(&raw, boundary).map_err(invalid)?;
        crate::path_safety::atomic_write_file(&path, &packet)?;
        Ok(
            json!({"status":"completed","state":"frozen","path":path,"frame":f.frame,"format":"neogeo_m68k_marked_v1","bytes":packet.len(),"sha256":hex::encode(Sha256::digest(&packet))}),
        )
    }
}
