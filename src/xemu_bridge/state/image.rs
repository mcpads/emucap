//! Load a named internal snapshot from a separately provisioned, hash-bound QCOW2 template.
use super::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub(super) const IMAGE_FORMAT: &str = "emucap-xemu-image-state-v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Execution {
    pub clock_profile: XemuClockProfile,
    pub runtime_images_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageState {
    format: String,
    source_state_sha256: String,
    snapshot_image_sha256: String,
    snapshot_tag: String,
    source_build: String,
    host: XemuHostBuildIdentity,
    machine_inputs: XemuMachineIdentity,
    execution: Execution,
    disc_sha256: String,
    disc_size: u64,
    eeprom_hex: String,
    eeprom_sha256: String,
    vblank: SavedVblank,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_dispatch: Option<crate::bundle::xbox_save_boundary::OriginalDispatch>,
}

pub fn seal(state: &Path, disk: &Path, window: Option<(&Path, &str)>) -> anyhow::Result<Value> {
    let bytes =
        crate::path_safety::read_bounded_regular_file_no_follow(state, MAX_STATE_CONTAINER_BYTES)?;
    let source: XemuStateContainer = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        source.format == STATE_FORMAT,
        "expected a managed Xbox state"
    );
    anyhow::ensure!(
        source.has_managed_controller(),
        "unsupported Xbox controller topology"
    );
    source.checked_eeprom()?;
    let vblank = source
        .vblank
        .ok_or_else(|| anyhow::anyhow!("source was not saved at a native VBlank"))?;
    let execution = source
        .execution
        .ok_or_else(|| anyhow::anyhow!("source lacks recording runtime identity"))?;
    let media = source
        .media
        .ok_or_else(|| anyhow::anyhow!("source lacks a mounted disc"))?;
    let original_dispatch = if let Some((bundle, digest)) = window {
        let (r, row) = crate::bundle::xbox_save_boundary::original(
            bundle,
            digest,
            vblank.frame,
            vblank.epoch,
            vblank.next_ordinal,
            vblank.tcg_icount,
        )?;
        let firmware = hex::encode(Sha256::digest(serde_json::to_vec(&source.machine_inputs)?));
        let components = hex::encode(Sha256::digest(serde_json::to_vec(&(
            &execution.runtime_images_sha256,
            &execution.clock_profile,
        ))?));
        anyhow::ensure!(
            r.launch_id == source.launch_id
                && r.adapter_build == source.server_build
                && r.emulator_build == source.host_build.binary_sha256
                && r.emulator_patchset_sha256 == source.host_build.patchset_sha256
                && r.emulator_upstream_revision == source.host_build.commit
                && r.firmware_manifest_sha256.as_ref() == Some(&firmware)
                && r.runtime_components_sha256.as_ref() == Some(&components)
                && r.content.sha256.as_ref() == Some(&media.sha256)
                && r.content.bytes == media.size
                && r.execution_profile.as_ref()
                    == Some(&crate::launch::xemu::instruction_recording_profile(
                        &execution.clock_profile
                    )),
            "Xbox source recording belongs to a different launch, disc or machine"
        );
        Some(row)
    } else {
        None
    };
    let mut file = crate::path_safety::open_regular_file_no_follow(disk)?;
    let before = file.metadata()?;
    crate::launch::xemu::verify_standalone_hdd_header(&mut file)?;
    verify_snapshot_tag(&mut file, before.len(), &source.storage.snapshot_tag)?;
    file.rewind()?;
    let (size, snapshot_image_sha256) = crate::launch::xemu::hash_reader(&mut file)?;
    let after = file.metadata()?;
    anyhow::ensure!(
        size == before.len() && size == after.len() && before.modified()? == after.modified()?,
        "Xbox snapshot image changed while sealing"
    );
    Ok(serde_json::to_value(ImageState {
        format: IMAGE_FORMAT.into(),
        source_state_sha256: hex::encode(Sha256::digest(&bytes)),
        snapshot_image_sha256,
        snapshot_tag: source.storage.snapshot_tag,
        source_build: source.server_build,
        host: source.host_build,
        machine_inputs: source.machine_inputs,
        execution,
        disc_sha256: media.sha256,
        disc_size: media.size,
        eeprom_hex: source.storage.eeprom_hex,
        eeprom_sha256: source.storage.eeprom_sha256,
        vblank,
        original_dispatch,
    })?)
}

fn verify_snapshot_tag(file: &mut File, size: u64, tag: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        crate::path_safety::is_hyphenated_ascii_id(tag, 96),
        "invalid Xbox snapshot tag"
    );
    file.seek(SeekFrom::Start(60))?;
    let mut table = [0u8; 12];
    file.read_exact(&mut table)?;
    let count = u32::from_be_bytes(table[..4].try_into()?);
    let mut offset = u64::from_be_bytes(table[4..].try_into()?);
    anyhow::ensure!(
        count > 0 && count <= 65536 && offset >= 72 && offset.is_multiple_of(8),
        "invalid QCOW2 snapshot table"
    );
    let mut found = false;
    for _ in 0..count {
        anyhow::ensure!(
            offset.checked_add(40).is_some_and(|end| end <= size),
            "truncated QCOW2 snapshot header"
        );
        file.seek(SeekFrom::Start(offset))?;
        let mut entry = [0u8; 40];
        file.read_exact(&mut entry)?;
        let id = u16::from_be_bytes(entry[12..14].try_into()?);
        let name = u16::from_be_bytes(entry[14..16].try_into()?);
        let extra = u32::from_be_bytes(entry[36..40].try_into()?);
        anyhow::ensure!(extra <= 1024, "oversized QCOW2 snapshot header extension");
        let name_at = offset + 40 + u64::from(extra) + u64::from(id);
        let end = name_at + u64::from(name);
        anyhow::ensure!(end <= size, "truncated QCOW2 snapshot");
        if usize::from(name) == tag.len() {
            file.seek(SeekFrom::Start(name_at))?;
            let mut text = vec![0; tag.len()];
            file.read_exact(&mut text)?;
            if text == tag.as_bytes() {
                anyhow::ensure!(!found, "ambiguous QCOW2 snapshot tag");
                let vm_bytes = if extra >= 8 {
                    file.seek(SeekFrom::Start(offset + 40))?;
                    let mut raw = [0; 8];
                    file.read_exact(&mut raw)?;
                    u64::from_be_bytes(raw)
                } else {
                    u64::from(u32::from_be_bytes(entry[32..36].try_into()?))
                };
                anyhow::ensure!(vm_bytes > 0, "Xbox snapshot tag has no VM state");
                found = true;
            }
        }
        offset = end.next_multiple_of(8);
    }
    anyhow::ensure!(
        found,
        "QCOW2 image does not contain the declared Xbox snapshot"
    );
    Ok(())
}

impl<Q: QmpTransport, G: GdbTransport> XemuBridge<Q, G> {
    pub(super) fn image_state_container(
        &mut self,
        bytes: &[u8],
        layout: &BlockLayout,
    ) -> XemuResult<XemuStateContainer> {
        let state: ImageState = serde_json::from_slice(bytes)?;
        let current = &self.machine_identity;
        let images = self.recording_runtime_images.as_ref();
        if !self.recording_enabled
            || state.format != IMAGE_FORMAT
            || state.source_state_sha256.len() != 64
            || !state
                .source_state_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit())
            || self.env.build.as_ref() != Some(&state.source_build)
            || self.state_environment.host_build != state.host
            || self.state_environment.clock_profile != state.execution.clock_profile
            || images != Some(&state.execution.runtime_images_sha256)
            || current.hdd_template_sha256.as_ref() != Some(&state.snapshot_image_sha256)
            || current.mcpx_sha256 != state.machine_inputs.mcpx_sha256
            || current.flash_sha256 != state.machine_inputs.flash_sha256
            || current.eeprom_initial_sha256 != state.machine_inputs.eeprom_initial_sha256
        {
            return Err(XemuBridgeError::BadState(
                "Xbox snapshot image, machine or recording runtime differs from its seal".into(),
            ));
        }
        let media = self.current_media_identity()?.ok_or_else(|| {
            XemuBridgeError::BadState("Xbox image restore requires its mounted disc".into())
        })?;
        if media.sha256 != state.disc_sha256 || media.size != state.disc_size {
            return Err(XemuBridgeError::BadState(
                "mounted Xbox disc differs from the image state".into(),
            ));
        }
        let eeprom = hex::decode(&state.eeprom_hex)
            .map_err(|_| XemuBridgeError::BadParams("invalid Xbox image EEPROM encoding".into()))?;
        if eeprom.len() != 256 || hex::encode(Sha256::digest(&eeprom)) != state.eeprom_sha256 {
            return Err(XemuBridgeError::BadParams(
                "Xbox image EEPROM bytes differ from their digest".into(),
            ));
        }
        self.state_container(
            state.snapshot_tag,
            layout,
            Some(media),
            &eeprom,
            Some(state.vblank),
        )
    }
}

pub(crate) fn boundary(
    bytes: &[u8],
) -> anyhow::Result<crate::bundle::xbox_save_boundary::Boundary> {
    use crate::bundle::xbox_save_boundary::Boundary;
    let state: ImageState = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        state.format == IMAGE_FORMAT,
        "expected sealed Xbox snapshot image state"
    );
    let original = state
        .original_dispatch
        .ok_or_else(|| anyhow::anyhow!("Xbox image lacks verified original dispatch"))?;
    anyhow::ensure!(
        original.ordinal == state.vblank.next_ordinal,
        "Xbox original ordinal differs from saved VBlank"
    );
    let mut target = state.machine_inputs;
    target.hdd_template_sha256 = Some(state.snapshot_image_sha256.clone());
    let profile =
        crate::launch::xemu::instruction_recording_profile(&state.execution.clock_profile);
    let b = Boundary {
        snapshot_image_sha256: state.snapshot_image_sha256,
        content_sha256: state.disc_sha256,
        disc_size: state.disc_size,
        adapter_build: state.source_build,
        emulator_build: state.host.binary_sha256,
        patchset_sha256: state.host.patchset_sha256,
        target_firmware_sha256: hex::encode(Sha256::digest(serde_json::to_vec(&target)?)),
        components_sha256: hex::encode(Sha256::digest(serde_json::to_vec(&(
            state.execution.runtime_images_sha256,
            state.execution.clock_profile,
        ))?)),
        profile_conditions_sha256: profile.conditions_sha256,
        saved_frame: state.vblank.frame,
        opening_tick: state.vblank.tcg_icount,
        original,
    };
    b.validate(0)?;
    Ok(b)
}
