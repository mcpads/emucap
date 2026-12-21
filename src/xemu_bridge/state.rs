use super::*;

use sha2::{Digest, Sha256};

mod container;
mod image;
mod jobs;
pub(crate) use image::boundary as image_save_boundary;
pub use image::seal as seal_image_state;
mod probe;

use container::*;
use jobs::*;

pub(super) use container::MediaIdentityCache;

pub(super) const STATE_FORMAT: &str = "emucap-xemu-state";

impl<Q: QmpTransport, G: GdbTransport> XemuBridge<Q, G> {
    pub(super) fn recording_media_sha256(&mut self) -> XemuResult<String> {
        self.require_complete_machine_identity()?;
        self.block_layout()?;
        self.current_media_identity()?
            .map(|media| media.sha256)
            .ok_or_else(|| {
                XemuBridgeError::BadState("Xbox recording requires the mounted managed disc".into())
            })
    }

    fn saved_vblank(&mut self) -> XemuResult<Option<SavedVblank>> {
        use crate::live::dispatch_recording::Source;
        if !self.recording_enabled {
            return Ok(None);
        }
        let fence = self
            .position()
            .map_err(|e| XemuBridgeError::Emulator(e.to_string()))?;
        Ok(fence.map(|f| SavedVblank {
            frame: f.frame,
            epoch: f.epoch,
            next_ordinal: f.ordinal,
            tcg_icount: f.tick,
        }))
    }

    pub(super) fn save_state(&mut self, params: &Value) -> XemuResult<Value> {
        self.require_frozen_state_operation("save_state")?;
        let path = self.state_path(params)?;
        self.require_complete_machine_identity()?;
        let layout = self.block_layout()?;
        let media = self.current_media_identity()?;
        let eeprom = self.read_eeprom()?;
        if params
            .get("require_fresh_outputs")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let reservation = crate::path_safety::open_regular_file_no_follow(&path)?;
            if reservation.metadata()?.len() != 0 {
                return Err(XemuBridgeError::BadParams(
                    "fresh Xbox state destination is not an empty reserved file".into(),
                ));
            }
        } else {
            let _ = self.read_replaced_container(&path, &layout)?;
        }
        let snapshot_tag = self.next_snapshot_tag();

        let before = self.saved_vblank()?;
        self.run_snapshot_job("snapshot-save", &snapshot_tag, &layout.hdd_node)?;
        let publish = (|| {
            if self.is_running()? {
                return Err(XemuBridgeError::Emulator(
                    "xemu snapshot-save resumed a frozen VM".into(),
                ));
            }
            let frame = self.extension_status()?["frame-boundary"]
                .as_u64()
                .ok_or_else(|| XemuBridgeError::Emulator("missing Xbox frame counter".into()))?;
            let after = self.saved_vblank()?;
            if before != after || after.is_some_and(|f| f.frame != frame) {
                return Err(XemuBridgeError::Emulator(
                    "Xbox dispatch fence changed during snapshot-save".into(),
                ));
            }
            let container =
                self.state_container(snapshot_tag.clone(), &layout, media, &eeprom, after)?;
            let bytes = serde_json::to_vec_pretty(&container)?;
            crate::path_safety::atomic_write_file(&path, &bytes)?;
            Ok((frame, bytes, container))
        })();
        let (frame, bytes, container) = match publish {
            Ok(result) => result,
            Err(error) => {
                if let Err(cleanup) = self.delete_snapshot(&snapshot_tag, &layout.hdd_node) {
                    self.pending_state_snapshot_cleanup
                        .push((snapshot_tag, layout.hdd_node.clone()));
                    return Err(XemuBridgeError::Emulator(format!(
                        "{error}; snapshot cleanup deferred: {cleanup}"
                    )));
                }
                return Err(error);
            }
        };

        // Container files can be copied. Replacing one pathname does not grant
        // authority to delete a backing snapshot referenced by another copy.
        // Published snapshots live until this generation's managed disk is disposed.

        Ok(json!({
            "status":"completed",
            "state":"frozen",
            "path":path.display().to_string(),
            "format":STATE_FORMAT,
            "scope":"same_generation",
            "launch_id":container.launch_id,
            "frame":frame,
            "boundary":if before.is_some() { "frame_boundary" } else { "frozen" },
            "vblank":before,
            "sha256":hex::encode(Sha256::digest(&bytes)),
            "bytes":bytes.len(),
            "media_boundary":"exact_current_disc_required_on_load",
        }))
    }

    pub(super) fn prepare_state_load(&mut self) -> XemuResult<()> {
        self.require_frozen_state_operation("load_state")?;
        self.require_complete_machine_identity()
    }

    pub(super) fn load_state(&mut self, params: &Value) -> XemuResult<Value> {
        self.prepare_state_load()?;
        let path = self.state_path(params)?;
        let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
            &path,
            MAX_STATE_CONTAINER_BYTES,
        )?;
        self.load_checked_state(&path, &bytes)
    }

    pub(super) fn load_checked_state(
        &mut self,
        path: &std::path::Path,
        bytes: &[u8],
    ) -> XemuResult<Value> {
        let container_sha256 = hex::encode(Sha256::digest(bytes));
        let value: Value = serde_json::from_slice(bytes).map_err(|error| {
            XemuBridgeError::BadParams(format!("invalid Xbox state container: {error}"))
        })?;
        let layout = self.block_layout()?;
        let portable = value["format"] == image::IMAGE_FORMAT;
        let container = if portable {
            self.image_state_container(bytes, &layout)?
        } else {
            serde_json::from_slice(bytes).map_err(|error| {
                XemuBridgeError::BadParams(format!("invalid Xbox state container: {error}"))
            })?
        };
        let saved_eeprom = self.validate_container(&container, &layout)?;
        let prior_epoch = if container.vblank.is_some() {
            Some(self.current_dispatch_epoch()?)
        } else {
            None
        };
        let previous_eeprom = self.read_eeprom()?;
        let previous_events = self.events.clone();
        let previous_debug_stop = self.debug_stop_observed;
        let rollback_tag = self.next_snapshot_tag();
        self.run_snapshot_job("snapshot-save", &rollback_tag, &layout.hdd_node)?;

        let load_result = (|| {
            self.new_clock_epoch()?;
            self.run_snapshot_job(
                "snapshot-load",
                &container.storage.snapshot_tag,
                &layout.hdd_node,
            )?;
            if self.is_running()? {
                return Err(XemuBridgeError::Emulator(
                    "xemu snapshot-load did not preserve the frozen state".into(),
                ));
            }
            crate::path_safety::atomic_write_file(&self.state_environment.eeprom, &saved_eeprom)?;
            self.reconcile_state_load_debugger()?;
            self.reapply_state_load_input()?;
            let observed_layout = self.block_layout()?;
            if observed_layout != layout {
                return Err(XemuBridgeError::Emulator(
                    "xemu writable block topology changed during state load".into(),
                ));
            }
            if self.current_media_identity()? != container.media {
                return Err(XemuBridgeError::Emulator(
                    "xemu current disc identity changed during state load".into(),
                ));
            }
            let extension = self.extension_status()?;
            let frame = extension["frame-boundary"].as_u64().ok_or_else(|| {
                XemuBridgeError::Emulator("missing restored Xbox frame counter".into())
            })?;
            let vblank = self.saved_vblank()?;
            if vblank.is_some_and(|f| f.frame != frame) {
                return Err(XemuBridgeError::Emulator(
                    "restored Xbox dispatch fence disagrees with NV2A frame".into(),
                ));
            }
            if let Some(saved) = container.vblank {
                if !vblank.is_some_and(|observed| {
                    saved.matches_position(observed) && Some(observed.epoch) != prior_epoch
                }) {
                    return Err(XemuBridgeError::Emulator(
                        "restored Xbox dispatch fence differs from the saved coordinate".into(),
                    ));
                }
            }
            let cpu = self.read_cpu_state()?;
            Ok((frame, cpu, vblank))
        })();

        let (frame, cpu, vblank) = match load_result {
            Ok(result) => result,
            Err(load_error) => {
                let recovery = self.recover_failed_state_load(
                    &rollback_tag,
                    &layout,
                    &previous_eeprom,
                    previous_events,
                    previous_debug_stop,
                );
                return match recovery {
                    Ok(()) => Err(XemuBridgeError::Emulator(format!(
                        "Xbox state load failed and the prior frozen state was restored: {load_error}"
                    ))),
                    Err(recovery_error) => {
                        let reason = format!(
                            "state load failed ({load_error}); rollback also failed ({recovery_error})"
                        );
                        self.state_integrity_error = Some(reason.clone());
                        Err(XemuBridgeError::BadState(reason))
                    }
                };
            }
        };

        let cleanup = match self.delete_snapshot(&rollback_tag, &layout.hdd_node) {
            Ok(()) => json!({"rollback_snapshot":"deleted"}),
            Err(error) => {
                self.pending_state_snapshot_cleanup
                    .push((rollback_tag, layout.hdd_node.clone()));
                json!({
                    "rollback_snapshot":"deferred_until_next_state_operation_or_generation_stop",
                    "warning":error.to_string(),
                })
            }
        };
        self.events.clear();
        self.debug_stop_observed = false;
        Ok(json!({
            "status":"completed",
            "state":"frozen",
            "path":path.display().to_string(),
            "format":if portable { image::IMAGE_FORMAT } else { STATE_FORMAT },
            "sha256":container_sha256,
            "scope":if portable { "verified_snapshot_image" } else { "same_generation" },
            "launch_id":container.launch_id,
            "frame":frame,
            "boundary":if vblank.is_some() { "frame_boundary" } else { "frozen" },
            "vblank":vblank,
            "frame_counter_continuous":false,
            "media_boundary":"exact_current_disc_preserved",
            "backend_round_trip_verified":true,
            "control_serviceable":true,
            "cleanup":cleanup,
            "cpu":cpu,
        }))
    }

    fn require_frozen_state_operation(&mut self, operation: &str) -> XemuResult<()> {
        self.drain_gdb_stops(true)?;
        if self.is_running()? {
            return Err(XemuBridgeError::BadState(format!(
                "Xbox {operation} requires a frozen VM; pause first"
            )));
        }
        self.extension_status()?;
        self.retry_pending_snapshot_cleanup();
        Ok(())
    }

    fn reconcile_state_load_debugger(&mut self) -> XemuResult<()> {
        for breakpoint in self.breakpoints.values().cloned().collect::<Vec<_>>() {
            let clear = self.gdb_command(&format!(
                "z{},{:x},{:x}",
                breakpoint.ztype, breakpoint.absolute, breakpoint.length
            ))?;
            if clear != "OK" && clear != "E00" {
                return Err(XemuBridgeError::Emulator(format!(
                    "GDB breakpoint reconciliation remove failed: {clear}"
                )));
            }
            let set = self.gdb_command(&format!(
                "Z{},{:x},{:x}",
                breakpoint.ztype, breakpoint.absolute, breakpoint.length
            ))?;
            if set != "OK" {
                return Err(XemuBridgeError::Emulator(format!(
                    "GDB breakpoint reconciliation set failed: {set}"
                )));
            }
        }
        self.drain_gdb_stops(false)?;
        Ok(())
    }

    fn reapply_state_load_input(&mut self) -> XemuResult<()> {
        if let Some(input) = self.held_input.clone() {
            self.send_input(true, &input)
        } else {
            let neutral = InputState::default();
            self.send_input(true, &neutral)?;
            self.send_input(false, &neutral)
        }
    }

    fn recover_failed_state_load(
        &mut self,
        rollback_tag: &str,
        layout: &BlockLayout,
        previous_eeprom: &[u8],
        previous_events: Vec<Value>,
        previous_debug_stop: bool,
    ) -> XemuResult<()> {
        self.run_snapshot_job("snapshot-load", rollback_tag, &layout.hdd_node)?;
        crate::path_safety::atomic_write_file(&self.state_environment.eeprom, previous_eeprom)?;
        self.reconcile_state_load_debugger()?;
        self.reapply_state_load_input()?;
        if self.is_running()? {
            return Err(XemuBridgeError::Emulator(
                "rollback snapshot did not preserve the frozen state".into(),
            ));
        }
        self.read_cpu_state()?;
        self.delete_snapshot(rollback_tag, &layout.hdd_node)?;
        self.events = previous_events;
        self.debug_stop_observed = previous_debug_stop;
        self.state_integrity_error = None;
        Ok(())
    }
}
