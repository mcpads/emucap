use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::error::PublishError;
use super::publish::{valid_hex_digest, valid_profile_id};
use super::recording_manifest::{
    FinalExecutionState, MemberDescriptor, MemberRole, RecordingRequest, RuntimeIdentity,
    StateArtifactIdentity, StateSnapshotBoundary,
};

pub(super) const INITIAL_STATE_MEMBER: &str = "initial.state";

pub(super) fn write_initial_state(
    staging_path: &Path,
    already_written: bool,
    bytes: &[u8],
    identity: &StateArtifactIdentity,
) -> Result<PathBuf, PublishError> {
    if already_written
        || identity.bytes != u64::try_from(bytes.len()).unwrap_or(u64::MAX)
        || identity.bytes == 0
        || identity.bytes > crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES
        || !valid_profile_id(&identity.format)
        || !valid_hex_digest(&identity.sha256, 32)
        || identity.sha256 != hex::encode(Sha256::digest(bytes))
    {
        return Err(PublishError::InvalidIdentity(
            "initial state identity or staging state mismatch".into(),
        ));
    }
    let path = staging_path.join(INITIAL_STATE_MEMBER);
    let mut file = crate::private_fs::create_private_file(&path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    let mut permissions = fs::metadata(&path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions)?;
    crate::private_fs::verify_private_file(&path)?;
    Ok(path)
}

pub(super) fn validate_initial_state_member(
    bundle_path: &Path,
    request: &RecordingRequest,
    runtime: &RuntimeIdentity,
) -> Result<(), PublishError> {
    let path = bundle_path.join(INITIAL_STATE_MEMBER);
    if let Some(save) = &request.save_start {
        if !save.matches_runtime(runtime) || request.initial_state.is_some() {
            return Err(PublishError::InvalidIdentity(
                "external save conflicts with recording source".into(),
            ));
        }
        save.validate()
            .map_err(|e| PublishError::InvalidIdentity(e.to_string()))?;
        let bytes = crate::path_safety::read_bounded_regular_member(
            bundle_path,
            INITIAL_STATE_MEMBER,
            save.bytes,
        )?;
        return save
            .check_bytes_for_media(&bytes, Some(runtime))
            .map_err(|e| PublishError::InvalidIdentity(e.to_string()));
    }
    let Some(receipt) = &request.initial_state else {
        if fs::symlink_metadata(&path).is_ok() {
            return Err(PublishError::InvalidIdentity(
                "unexpected initial state member".into(),
            ));
        }
        return Ok(());
    };
    let identity = &receipt.snapshot;
    if !crate::path_safety::is_hyphenated_ascii_id(&receipt.snapshot_id, 96)
        || !receipt.snapshot_id.starts_with("snapshot-")
        || receipt.frozen.state != FinalExecutionState::Frozen
        || receipt.frozen.boundary != StateSnapshotBoundary::FrameBoundary
        || !valid_profile_id(&identity.format)
        || identity.bytes == 0
        || identity.bytes > crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES
        || !valid_hex_digest(&identity.sha256, 32)
    {
        return Err(PublishError::InvalidIdentity(
            "initial state request identity is invalid".into(),
        ));
    }
    let source = &receipt.source;
    if !source.can_restore_into(runtime) {
        return Err(PublishError::InvalidIdentity(
            "initial state receipt belongs to a different runtime generation".into(),
        ));
    }
    let bytes = crate::path_safety::read_bounded_regular_member(
        bundle_path,
        INITIAL_STATE_MEMBER,
        identity.bytes,
    )?;
    if bytes.len() as u64 != identity.bytes {
        return Err(PublishError::InvalidIdentity(
            "initial state member size mismatch".into(),
        ));
    }
    if identity.sha256 != hex::encode(Sha256::digest(&bytes)) {
        return Err(PublishError::InvalidIdentity(
            "initial state member digest mismatch".into(),
        ));
    }
    Ok(())
}

pub(super) fn member_descriptor(identity: &StateArtifactIdentity) -> MemberDescriptor {
    MemberDescriptor {
        role: MemberRole::InitialState,
        path: INITIAL_STATE_MEMBER.into(),
        sha256: identity.sha256.clone(),
        bytes: identity.bytes,
        records: None,
    }
}

pub(super) fn descriptor_matches(
    members: &[MemberDescriptor],
    identity: &StateArtifactIdentity,
) -> bool {
    let state_members: Vec<_> = members
        .iter()
        .filter(|member| member.role == MemberRole::InitialState)
        .collect();
    state_members.len() == 1 && state_members[0] == &member_descriptor(identity)
}
