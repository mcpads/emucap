//! Original Xbox dispatch observed in a verified recording beginning at a native VBlank.
use std::path::Path;

use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::instruction_block::{self, Schema};
use super::instruction_trace::{verify_checked_window_observing, ProducerCoverage};
use super::publish::verify_published_recording;
use super::recording_manifest::{RecordingOrigin, RuntimeIdentity};
use crate::event_contracts::EventContractRegistry;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OriginalDispatch {
    pub manifest_sha256: String,
    pub source_launch_id: String,
    pub frame: u64,
    pub ordinal: u64,
    pub tick: u64,
    pub cells_le: String,
}

pub(crate) fn original(
    bundle: &Path,
    digest: &str,
    saved_frame: u64,
    saved_epoch: u64,
    saved_ordinal: u64,
    saved_tick: u64,
) -> Result<(RuntimeIdentity, OriginalDispatch)> {
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    ensure!(
        m.runtime.system == "xbox"
            && m.runtime.adapter_id == "xemu-rust-qmp-gdb"
            && m.scope.origin == RecordingOrigin::NextFrameBoundary
            && m.scope.f_start == saved_frame,
        "Xbox source recording must begin at the original saved VBlank"
    );
    let source_launch_id = m.runtime.launch_id.clone();
    let mut first = None;
    let window = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        if first.is_none() {
            ensure!(
                e.class == "xbox_x86_instruction_block",
                "unexpected Xbox instruction class"
            );
            let bytes = hex::decode(
                e.payload["block_hex"]
                    .as_str()
                    .context("missing Xbox block")?,
            )?;
            instruction_block::decode(Schema::Xbox, &bytes, |ordinal, tick, _, state| {
                if first.is_none() {
                    first = Some(OriginalDispatch {
                        manifest_sha256: digest.to_ascii_lowercase(),
                        source_launch_id: source_launch_id.clone(),
                        frame: e.frame,
                        ordinal,
                        tick,
                        cells_le: hex::encode(state),
                    });
                }
                Ok(())
            })?;
        }
        Ok(())
    })?;
    let first = first.context("original Xbox window contains no dispatched instruction")?;
    ensure!(
        matches!(window.receipt.producer_coverage,
            ProducerCoverage::NativeOrdinals { clock_epoch, first_ordinal, .. }
            if clock_epoch == saved_epoch && first_ordinal == saved_ordinal)
            && window
                .positions
                .is_some_and(|(opening, _)| opening.tick == saved_tick)
            && first.ordinal == saved_ordinal,
        "original Xbox dispatch fence differs from the saved VBlank"
    );
    Ok((window.runtime, first))
}

pub const CPU: &str = "xbox_x86_instruction_block";
pub const FENCE: &str = "xbox_x86_save_fence";
pub const CLOCK: &str = "qemu.tcg_icount";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub snapshot_image_sha256: String,
    pub content_sha256: String,
    pub disc_size: u64,
    pub adapter_build: String,
    pub emulator_build: String,
    pub patchset_sha256: String,
    pub target_firmware_sha256: String,
    pub components_sha256: String,
    pub profile_conditions_sha256: String,
    pub saved_frame: u64,
    pub opening_tick: u64,
    pub original: OriginalDispatch,
}

pub fn profile(classes: &[super::recording_manifest::EventClassIdentity]) -> bool {
    classes.len() == 4
        && [CPU, FENCE, "frame_boundary", "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

impl Boundary {
    pub(crate) fn validate(&self, frames: u64) -> Result<()> {
        use super::dolphin_save_boundary::lower_hex;
        ensure!(
            frames == 0
                && self.saved_frame <= self.original.frame
                && self.original.tick >= self.opening_tick
                && self.disc_size > 0
                && self.original.source_launch_id.starts_with("launch-")
                && [
                    &self.snapshot_image_sha256,
                    &self.content_sha256,
                    &self.original.manifest_sha256,
                    &self.emulator_build,
                    &self.patchset_sha256,
                    &self.target_firmware_sha256,
                    &self.components_sha256,
                    &self.profile_conditions_sha256
                ]
                .iter()
                .all(|s| lower_hex(s, 32))
                && lower_hex(&self.original.cells_le, Schema::Xbox.cells() * 4),
            "invalid Xbox saved dispatch or media declaration"
        );
        Schema::Xbox.validate(&hex::decode(&self.original.cells_le)?)?;
        Ok(())
    }
    pub(crate) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.system == "xbox"
            && r.adapter_id == "xemu-rust-qmp-gdb"
            && r.launch_id != self.original.source_launch_id
            && r.adapter_build == self.adapter_build
            && r.content.sha256.as_ref() == Some(&self.content_sha256)
            && r.content.bytes == self.disc_size
            && r.emulator_build == self.emulator_build
            && r.emulator_patchset_sha256 == self.patchset_sha256
            && r.firmware_manifest_sha256.as_ref() == Some(&self.target_firmware_sha256)
            && r.runtime_components_sha256.as_ref() == Some(&self.components_sha256)
            && r.execution_profile.as_ref().is_some_and(|p| {
                p.id == crate::launch::xemu::INSTRUCTION_RECORDING_PROFILE_ID
                    && p.conditions_sha256 == self.profile_conditions_sha256
            })
    }
    pub(crate) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        ensure!(
            class == CPU
                && domain == CLOCK
                && p["ordinal"] == self.original.ordinal
                && tick == self.original.tick,
            "Xbox first dispatch coordinate differs"
        );
        let raw = hex::decode(
            p["block_hex"]
                .as_str()
                .context("missing Xbox first block")?,
        )?;
        let h = self.check_block(&raw)?;
        ensure!(p["rows"] == h.rows, "Xbox first block count differs");
        Ok(())
    }
    pub(crate) fn check_block(&self, raw: &[u8]) -> Result<instruction_block::Header> {
        let expected = hex::decode(&self.original.cells_le)?;
        let h = instruction_block::decode(Schema::Xbox, raw, |ordinal, _, _, cells| {
            ensure!(
                ordinal != self.original.ordinal || cells == expected,
                "first restored Xbox state differs"
            );
            Ok(())
        })?;
        ensure!(
            h.ordinal == self.original.ordinal && h.tick == self.original.tick,
            "first restored Xbox ordinal or tick differs"
        );
        Ok(h)
    }
    pub(crate) fn matches_fences(
        &self,
        s: &super::event::EventStreamReport,
        start: u64,
        end: u64,
        sha: &str,
    ) -> bool {
        let (Some(first), [open, close]) = (&s.first_save_dispatch, s.save_fences.as_slice())
        else {
            return false;
        };
        s.class_counts.get(FENCE) == Some(&2)
            && open.sequence < first.sequence
            && first.sequence < close.sequence
            && first.clock.tick == self.original.tick
            && first.clock.tick <= close.clock.tick
            && start == self.saved_frame
            && first.frame == self.original.frame
            && s.saved_block_rows > 0
            && open.sequence == 1
            && open.frame == start
            && open.clock.tick == self.opening_tick
            && close.sequence.checked_add(2) == Some(s.records)
            && close.frame.checked_add(1) == Some(end)
            && open.payload["closing"] == false
            && close.payload["closing"] == true
            && open.payload["ordinal"] == self.original.ordinal
            && self
                .original
                .ordinal
                .checked_add(s.saved_block_rows)
                .is_some_and(|v| close.payload["ordinal"] == v)
            && first.payload["epoch"].as_u64().is_some_and(|e| e > 0)
            && [open, close].iter().all(|f| {
                f.class == FENCE
                    && f.clock.domain == CLOCK
                    && f.payload["epoch"] == first.payload["epoch"]
                    && f.payload["save_sha256"] == sha
            })
    }
}

pub fn inspect(path: &Path) -> Result<serde_json::Value> {
    use sha2::{Digest, Sha256};
    let bytes = crate::path_safety::read_bounded_regular_file_no_follow(path, 128 * 1024)?;
    let boundary = crate::xemu_bridge::image_save_boundary(&bytes)?;
    Ok(
        serde_json::json!({"path": path.canonicalize()?, "sha256": hex::encode(Sha256::digest(&bytes)),
        "bytes":bytes.len(), "alignment_frames":0, "alignment":boundary}),
    )
}
