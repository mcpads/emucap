use std::fs;

use serde_json::{json, Value};

use super::{
    state_path, tcl_utf8_value, BridgeResult, OpenMsxBridge, OpenMsxBridgeError, OpenMsxControl,
};

impl<C: OpenMsxControl> OpenMsxBridge<C> {
    fn frozen_save_coordinate(&mut self) -> BridgeResult<Value> {
        self.require_stop_conjunction("save_state")?;
        let mut coordinate = self.get_state(&json!({}))?;
        coordinate["vdp_frame"] = json!(self.native_recording_frame()?);
        Ok(coordinate)
    }

    pub(super) fn save_state(&mut self, params: &Value) -> BridgeResult<Value> {
        self.require_frozen("save_state")?;
        if self.disk_ejected {
            return Err(OpenMsxBridgeError::BadState(
                "disk snapshots require an inserted disk; insert media before save_state".into(),
            ));
        }
        let path = state_path(params)?;
        let parent = path.parent().ok_or_else(|| {
            OpenMsxBridgeError::BadParams("save destination requires a parent directory".into())
        })?;
        fs::create_dir_all(parent)?;
        self.require_runtime_identity("save_state")?;
        let staged = tempfile::Builder::new()
            .prefix(".emucap-state-")
            .tempfile_in(parent)?
            .into_temp_path();
        let before = self.frozen_save_coordinate()?;
        if self.session.media.kind == super::MediaKind::Disk {
            let scratch = super::disk_state::StateScratch::new(&self.runtime_home)?;
            let machine = tcl_utf8_value(&scratch.machine())?;
            let disk = tcl_utf8_value(&scratch.disk())?;
            self.control.command(&format!(
                "store_machine [machine] {machine}; diskmanipulator savedsk diska {disk}"
            ))?;
            super::disk_state::publish(&staged, &self.session, &scratch)?;
        } else {
            let path_var = tcl_utf8_value(&staged)?;
            self.control.command(&format!(
                "set emucap_path {path_var}; store_machine [machine] $emucap_path"
            ))?;
        }
        let after = self.frozen_save_coordinate()?;
        if after != before {
            return Err(OpenMsxBridgeError::BadState(
                "Z80 or VDP coordinate changed during serialization".into(),
            ));
        }
        let (_, sha256, bytes) = crate::content_identity::hash_regular_file(&staged, u64::MAX)?;
        if bytes == 0 {
            return Err(OpenMsxBridgeError::Emulator(
                "openMSX produced an empty savestate".into(),
            ));
        }
        crate::path_safety::atomic_copy_file(&staged, &path)?;
        Ok(json!({
            "status": "completed",
            "saved": path.display().to_string(),
            "serialization_observation": {"before":before, "after":after, "bytes":bytes, "sha256":sha256},
            "state": "frozen",
        }))
    }

    pub(super) fn load_state_verified(&mut self, params: &Value) -> BridgeResult<Value> {
        use sha2::{Digest, Sha256};

        self.require_frozen("load_state_verified")?;
        let source = state_path(params)?;
        let expected = params["expected_sha256"]
            .as_str()
            .and_then(|s| hex::decode(s).ok())
            .filter(|digest| digest.len() == 32)
            .ok_or_else(|| {
                OpenMsxBridgeError::BadParams("expected_sha256 must be a SHA-256 digest".into())
            })?;
        let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
            &source,
            super::disk_state::MAX_ARCHIVE,
        )?;
        let digest = Sha256::digest(&bytes);
        if bytes.is_empty()
            || digest[..] != expected
            || params
                .get("expected_bytes")
                .is_some_and(|n| n.as_u64() != Some(bytes.len() as u64))
        {
            return Err(OpenMsxBridgeError::BadParams(
                "openMSX save bytes differ from the declared identity".into(),
            ));
        }
        let staged = self.stage_verified_state(&bytes)?;
        let (mut receipt, ()) =
            self.restore_state_file(&staged, self.can_restore_cartridge(), |_| Ok(()))?;
        receipt["loaded"] = json!(source);
        receipt["sha256"] = json!(hex::encode(digest));
        receipt["bytes"] = json!(bytes.len());
        Ok(receipt)
    }

    pub(super) fn load_state(&mut self, params: &Value) -> BridgeResult<Value> {
        self.require_frozen("load_state")?;
        Ok(self
            .restore_state_file(&state_path(params)?, false, |_| Ok(()))?
            .0)
    }

    pub(super) fn can_restore_cartridge(&self) -> bool {
        self.recording.as_ref().is_some_and(|cap| {
            cap.origins.contains(
            &crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment
        )
        })
    }

    pub(super) fn stage_verified_state(&self, bytes: &[u8]) -> BridgeResult<tempfile::TempPath> {
        use std::io::Write;
        // restore_machine opens a path. Only the private copy passed admission.
        let mut staged = tempfile::NamedTempFile::new_in(&self.runtime_home)?;
        staged.write_all(bytes)?;
        Ok(staged.into_temp_path())
    }

    pub(super) fn restore_state_file<T>(
        &mut self,
        path: &std::path::Path,
        relocate_cart: bool,
        check: impl FnOnce(&mut Self) -> BridgeResult<T>,
    ) -> BridgeResult<(Value, T)> {
        if !path.is_file() {
            return Err(OpenMsxBridgeError::BadParams(format!(
                "savestate does not exist: {}",
                path.display()
            )));
        }
        // Validate payloads before changing anything in the native machine.
        let mut scratch = if self.session.media.kind == super::MediaKind::Disk {
            Some(super::disk_state::prepare(
                path,
                &self.session,
                &self.runtime_home,
            )?)
        } else {
            None
        };
        if let Err(error) = self.require_runtime_identity("load_state original") {
            return self.fail_debugger(error.to_string());
        }
        self.reconcile_breakpoints("load_state original")?;
        self.reconcile_frame_monitor()?;
        let previous_media = self.preserve_disk()?;
        let original_ejected = self.disk_ejected;
        let native_path = scratch
            .as_ref()
            .map(|s| s.machine())
            .unwrap_or_else(|| path.to_owned());
        let path_var = tcl_utf8_value(&native_path)?;
        let restore_mode = if let Some(scratch) = &scratch {
            format!("-emucap {}", tcl_utf8_value(&scratch.disk())?)
        } else if relocate_cart {
            format!(
                "-emucap-cart {}",
                tcl_utf8_value(&self.session.media.mounted_path)?
            )
        } else {
            "-emucap".to_owned()
        };
        let original_media = self.session.media.mounted_path.clone();
        let original_probe = self.frame_probe_native_id.clone();
        self.control.command(&format!(
            "set emucap_path {path_var}; set oldID [machine]; set newID [restore_machine $emucap_path {restore_mode}]"
        ))?;
        if let Some(scratch) = &scratch {
            self.session.media.mounted_path = scratch.disk();
            self.disk_ejected = false;
        }
        let restored: BridgeResult<(_, T)> = (|| {
            self.control
                .command("activate_machine $newID; set pause on")?;
            self.control.command("debug break")?;
            self.require_stop_conjunction("load_state")?;
            self.require_runtime_identity("load_state")?;
            self.restore_input_owners()?;
            self.reconcile_breakpoints("load_state")?;
            self.rebind_frame_monitor_after_machine_load()?;
            Ok((self.current_frame()?, check(self)?))
        })();
        let (frame, checked) = match restored {
            Ok(pair) => pair,
            Err(primary) => {
                self.session.media.mounted_path = original_media;
                self.disk_ejected = original_ejected;
                self.frame_probe_native_id = original_probe;
                self.debugger_fatal = None;
                let rollback: BridgeResult<()> = (|| {
                    self.control
                        .command("activate_machine $oldID; set pause on; debug break")?;
                    self.require_stop_conjunction("load_state rollback")?;
                    self.require_runtime_identity("load_state rollback")?;
                    self.restore_input_owners()?;
                    self.reconcile_breakpoints("load_state rollback")?;
                    self.reconcile_frame_monitor()?;
                    self.control.command("delete_machine $newID")?;
                    Ok(())
                })();
                if let Err(rollback) = rollback {
                    // The native owner may still be alive until terminal shutdown.
                    if let Some(scratch) = &mut scratch {
                        scratch.retain();
                    }
                    return self.fail_debugger(format!(
                        "load_state failed ({primary}); rollback could not be verified ({rollback})"
                    ));
                }
                return Err(OpenMsxBridgeError::Emulator(format!(
                    "load_state rejected; original frozen machine retained: {primary}"
                )));
            }
        };
        if let Err(error) = self.control.command("delete_machine $oldID") {
            if let Some(scratch) = &mut scratch {
                scratch.retain();
            }
            return self.fail_debugger(format!(
                "load_state commit could not delete original machine: {error}"
            ));
        }
        self.restored_state = scratch;
        self.boundary_seq += 1;
        self.capture_epoch = ulid::Ulid::generate().to_string();
        self.bind_clock_epoch()?;
        Ok((
            json!({
                "status": "completed", "loaded": path.display().to_string(),
                "state": "frozen", "frame": frame,
                "previous_media": previous_media,
            }),
            checked,
        ))
    }

    fn restore_input_owners(&mut self) -> BridgeResult<()> {
        let held = self.held_buttons.clone();
        self.release_supported_keys()?;
        self.press_key_set(&held)?;
        self.reapply_joystick_owners()
    }

    pub(super) fn reset(&mut self) -> BridgeResult<Value> {
        self.capture_epoch = ulid::Ulid::generate().to_string();
        self.bind_clock_epoch()?;
        self.boundary_seq += 1;
        let held = self.held_buttons.clone();
        self.release_supported_keys()?;
        self.control.command("reset; set pause on")?;
        self.control.command("debug break")?;
        self.control.command("set pause on")?;
        self.require_stop_conjunction("reset")?;
        if let Err(error) = self.require_runtime_identity("reset") {
            return self.fail_debugger(error.to_string());
        }
        self.press_key_set(&held)?;
        self.reapply_joystick_owners()?;
        self.reconcile_breakpoints("reset")?;
        if let Err(error) = self.reconcile_frame_monitor() {
            return self.fail_debugger(format!(
                "MSX native frame monitor identity changed during reset: {error}"
            ));
        }
        Ok(json!({
            "status": "completed",
            "state": "frozen",
            "frame": self.current_frame()?,
        }))
    }
}
