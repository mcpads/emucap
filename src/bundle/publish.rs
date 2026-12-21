pub(crate) const RECOVERY_OWNER_MEMBER: &str = ".emucap-capture-owner";

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::error::{PublishError, PublishedBundleError};
use super::manifest::{parse_manifest, BundleManifest};
use super::publish_members::Members;
use super::publish_movie::validate_input_movie;
use super::recording::{
    validate_recording, ProducerTerminalReport, RecordingValidationInput, ValidatedRecording,
};
use super::recording_manifest::{
    EffectiveScope, EventOrder, InitialSnapshotRequest, InputMovieIdentity, MemberDescriptor,
    MemberRole, PublicationOutcome, RecordingCounters, RecordingManifest, RuntimeIdentity,
    StateArtifactIdentity, TerminalFacts, TerminalSnapshotRequest, TerminalStateRequest,
    RECORDING_FORMAT_VERSION,
};
use crate::event_contracts::EventContractRegistry;

const EVENTS_DIR: &str = "events";
pub(super) const EVENTS_MEMBER: &str = "events/segment-000.ndjson";
pub(super) const INPUT_MOVIE_MEMBER: &str = "input.movie";
pub(super) const INITIAL_SNAPSHOTS_DIR: &str = "initial-snapshots";
pub(super) const SNAPSHOTS_DIR: &str = "snapshots";
pub(super) const TERMINAL_STATE_MEMBER: &str = "terminal-state.json";
pub(super) const MANIFEST_MEMBER: &str = "manifest.json";
pub(super) const MAX_MANIFEST_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone)]
pub struct RecordingBundleInput {
    pub capture_id: String,
    pub created_at_unix_ms: u64,
    pub request_digest_sha256: String,
    pub runtime: RuntimeIdentity,
    pub event_order: Option<EventOrder>,
    pub validation: RecordingValidationInput,
}

#[derive(Debug)]
pub struct PublishedRecording {
    pub bundle_path: PathBuf,
    pub manifest_sha256: String,
    pub manifest: RecordingManifest,
}

#[derive(Debug)]
pub struct VerifiedPublishedRecording {
    pub(super) pcsx2_sio2: Option<super::cpu_controller_interval::Evidence>,
    pub(super) np2kai_opna: Option<super::cpu_controller_interval::Evidence>,
    pub(super) xbox_xid: Option<super::xbox_xid_interval::Evidence>,
    pub(super) dc_maple: Option<super::dc_maple_interval::Evidence>,
    pub(super) wii_acl: Option<super::wii_acl_interval::Evidence>,
    pub(super) gc_si: Option<super::gc_si_interval::Evidence>,
    pub bundle_path: PathBuf,
    pub manifest_sha256: String,
    pub manifest: RecordingManifest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishFault {
    None,
    ManifestWrite,
    ManifestShortWrite,
    ManifestSync,
    Rename,
}

#[derive(Debug)]
pub struct RecordingStaging {
    output: Option<crate::mcp_files::McpExportDirectory>,
    output_root: PathBuf,
    staging_path: PathBuf,
    destination_path: PathBuf,
    capture_id: String,
    writer_opened: bool,
    input_movie_written: bool,
    initial_state_written: bool,
    initial_snapshot_labels_written: BTreeSet<String>,
    snapshot_labels_written: BTreeSet<String>,
    terminal_state_written: bool,
}

#[derive(Debug)]
pub struct BoundedEventWriter {
    pub(super) file: BufWriter<File>,
    pub(super) max_events: u64,
    pub(super) max_bytes: u64,
    pub(super) max_line_bytes: u64,
    pub(super) events: u64,
    pub(super) bytes: u64,
}

pub(super) fn valid_hex_digest(value: &str, bytes: usize) -> bool {
    value.len() == bytes * 2 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn valid_capture_id(value: &str) -> bool {
    crate::path_safety::is_hyphenated_ascii_id(value, 96)
}

#[path = "publish_identity.rs"]
mod publish_identity;
use publish_identity::ensure_identity;

fn create_private_dir(path: &Path) -> Result<(), std::io::Error> {
    crate::private_fs::create_private_dir(path)
}

fn write_private_readonly(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let mut file = crate::private_fs::create_private_file(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions)?;
    crate::private_fs::verify_private_file(path)
}

pub(super) fn regular_owned_member(path: &Path) -> Result<(), PublishError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PublishError::MemberMissing(path.to_path_buf())
        } else {
            PublishError::Io(error)
        }
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(PublishError::UnsafeMember(path.to_path_buf()));
    }
    crate::private_fs::verify_private_file(path)
        .map_err(|_| PublishError::UnsafeMember(path.to_path_buf()))?;
    Ok(())
}

impl RecordingStaging {
    fn check_output(&self) -> std::io::Result<()> {
        if let Some(output) = &self.output {
            output.require_current(&self.output_root)?;
        }
        Ok(())
    }

    pub fn prepare(output_root: &Path, capture_id: &str) -> Result<Self, PublishError> {
        Self::prepare_in(output_root, capture_id, None)
    }

    pub(crate) fn prepare_in(
        output_root: &Path,
        capture_id: &str,
        output: Option<crate::mcp_files::McpExportDirectory>,
    ) -> Result<Self, PublishError> {
        if !output_root.is_absolute() {
            return Err(PublishError::InvalidOutputRoot(output_root.to_path_buf()));
        }
        let root_metadata = fs::symlink_metadata(output_root)
            .map_err(|_| PublishError::InvalidOutputRoot(output_root.to_path_buf()))?;
        if root_metadata.file_type().is_symlink() {
            return Err(PublishError::SymlinkOutputRoot(output_root.to_path_buf()));
        }
        if !root_metadata.is_dir() {
            return Err(PublishError::InvalidOutputRoot(output_root.to_path_buf()));
        }
        if !valid_capture_id(capture_id) {
            return Err(PublishError::InvalidCaptureId(capture_id.to_string()));
        }
        let output_root = fs::canonicalize(output_root)?;
        let destination_path = output_root.join(capture_id);
        if fs::symlink_metadata(&destination_path).is_ok() {
            return Err(PublishError::DestinationExists(destination_path));
        }
        let staging_path = output_root.join(format!(
            ".{capture_id}.staging-{}",
            ulid::Ulid::generate().to_string().to_ascii_lowercase()
        ));
        if let Some(output) = &output {
            output.require_current(&output_root)?;
        }
        create_private_dir(&staging_path)?;
        let prepared = (|| -> Result<(), std::io::Error> {
            create_private_dir(&staging_path.join(EVENTS_DIR))?;
            crate::private_fs::create_private_file(&staging_path.join(EVENTS_MEMBER))?;
            Ok(())
        })();
        if let Err(error) = prepared {
            if output
                .as_ref()
                .is_none_or(|dir| dir.require_current(&output_root).is_ok())
            {
                let _ = fs::remove_dir_all(&staging_path);
            }
            return Err(PublishError::Io(error));
        }
        Ok(Self {
            output,
            output_root,
            staging_path,
            destination_path,
            capture_id: capture_id.to_string(),
            writer_opened: false,
            input_movie_written: false,
            initial_state_written: false,
            initial_snapshot_labels_written: BTreeSet::new(),
            snapshot_labels_written: BTreeSet::new(),
            terminal_state_written: false,
        })
    }

    pub fn staging_path(&self) -> &Path {
        &self.staging_path
    }

    pub fn destination_path(&self) -> &Path {
        &self.destination_path
    }

    pub fn events_path(&self) -> PathBuf {
        self.staging_path.join(EVENTS_MEMBER)
    }

    pub fn write_input_movie(
        &mut self,
        bytes: &[u8],
        identity: &InputMovieIdentity,
    ) -> Result<PathBuf, PublishError> {
        self.check_output()?;
        if self.input_movie_written
            || identity.bytes != u64::try_from(bytes.len()).unwrap_or(u64::MAX)
            || identity.sha256 != hex::encode(Sha256::digest(bytes))
        {
            return Err(PublishError::InvalidIdentity(
                "input movie identity or staging state mismatch".into(),
            ));
        }
        let path = self.staging_path.join(INPUT_MOVIE_MEMBER);
        write_private_readonly(&path, bytes)?;
        self.input_movie_written = true;
        Ok(path)
    }

    pub fn write_initial_state(
        &mut self,
        bytes: &[u8],
        identity: &StateArtifactIdentity,
    ) -> Result<PathBuf, PublishError> {
        self.check_output()?;
        let path = super::publish_state::write_initial_state(
            &self.staging_path,
            self.initial_state_written,
            bytes,
            identity,
        )?;
        self.initial_state_written = true;
        Ok(path)
    }

    pub fn open_event_writer(
        &mut self,
        max_events: u64,
        max_bytes: u64,
        max_line_bytes: u64,
    ) -> Result<BoundedEventWriter, PublishError> {
        self.check_output()?;
        if self.writer_opened {
            return Err(PublishError::WriterAlreadyOpened);
        }
        let path = self.events_path();
        regular_owned_member(&path)?;
        if fs::metadata(&path)?.len() != 0 {
            return Err(PublishError::UnsafeMember(path));
        }
        let file = OpenOptions::new().write(true).open(path)?;
        self.writer_opened = true;
        Ok(BoundedEventWriter {
            // Batch dense scalar traces. write_record still checks each row before
            // buffering it and finish flushes and syncs the complete stream.
            file: BufWriter::with_capacity(128 * 1024, file),
            max_events,
            max_bytes,
            max_line_bytes,
            events: 0,
            bytes: 0,
        })
    }

    pub fn write_terminal_snapshot(
        &mut self,
        request: &TerminalSnapshotRequest,
        bytes: &[u8],
    ) -> Result<PathBuf, PublishError> {
        self.check_output()?;
        if request.length != u64::try_from(bytes.len()).unwrap_or(u64::MAX)
            || !valid_snapshot_label(&request.label)
            || !self.snapshot_labels_written.insert(request.label.clone())
        {
            return Err(PublishError::InvalidIdentity(
                "terminal snapshot request or staging state mismatch".into(),
            ));
        }
        let directory = self.staging_path.join(SNAPSHOTS_DIR);
        if self.snapshot_labels_written.len() == 1 {
            create_private_dir(&directory)?;
        } else if crate::private_fs::verify_private_dir(&directory).is_err() {
            return Err(PublishError::UnsafeMember(directory));
        }
        let path = terminal_snapshot_path(&self.staging_path, &request.label);
        write_private_readonly(&path, bytes)?;
        Ok(path)
    }

    pub fn write_initial_snapshot(
        &mut self,
        request: &InitialSnapshotRequest,
        bytes: &[u8],
    ) -> Result<PathBuf, PublishError> {
        self.check_output()?;
        if request.length != u64::try_from(bytes.len()).unwrap_or(u64::MAX)
            || !valid_snapshot_label(&request.label)
            || !self
                .initial_snapshot_labels_written
                .insert(request.label.clone())
        {
            return Err(PublishError::InvalidIdentity(
                "initial snapshot request or staging state mismatch".into(),
            ));
        }
        let directory = self.staging_path.join(INITIAL_SNAPSHOTS_DIR);
        if self.initial_snapshot_labels_written.len() == 1 {
            create_private_dir(&directory)?;
        } else if crate::private_fs::verify_private_dir(&directory).is_err() {
            return Err(PublishError::UnsafeMember(directory));
        }
        let path = initial_snapshot_path(&self.staging_path, &request.label);
        write_private_readonly(&path, bytes)?;
        Ok(path)
    }

    pub(crate) fn write_initial_snapshot_prefix(
        &mut self,
        request: &InitialSnapshotRequest,
        bytes: &[u8],
    ) -> Result<PathBuf, PublishError> {
        self.check_output()?;
        if bytes.is_empty()
            || u64::try_from(bytes.len()).unwrap_or(u64::MAX) >= request.length
            || !valid_snapshot_label(&request.label)
        {
            return Err(PublishError::InvalidIdentity(
                "initial snapshot prefix evidence is invalid".into(),
            ));
        }
        let directory = self.staging_path.join(INITIAL_SNAPSHOTS_DIR);
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(PublishError::UnsafeMember(directory));
            }
            Ok(_) => crate::private_fs::verify_private_dir(&directory)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                create_private_dir(&directory)?;
            }
            Err(error) => return Err(PublishError::Io(error)),
        }
        let path = directory.join(format!("{}.partial.bin", request.label));
        let mut file = crate::private_fs::create_private_file(&path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(path)
    }

    pub fn write_terminal_state(
        &mut self,
        request: &TerminalStateRequest,
        bytes: &[u8],
    ) -> Result<PathBuf, PublishError> {
        self.check_output()?;
        if self.terminal_state_written
            || !valid_hex_digest(&request.contract_sha256, 32)
            || bytes.is_empty()
            || u64::try_from(bytes.len()).unwrap_or(u64::MAX)
                > crate::live::recording_capability::CORE_MAX_TERMINAL_STATE_BYTES
        {
            return Err(PublishError::InvalidIdentity(
                "terminal state request or staging state mismatch".into(),
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(bytes)
            .map_err(|error| PublishError::InvalidIdentity(error.to_string()))?;
        if !value.is_object() || crate::track::observe::canonical_json(&value).as_bytes() != bytes {
            return Err(PublishError::InvalidIdentity(
                "terminal state member is not canonical object JSON".into(),
            ));
        }
        let path = self.staging_path.join(TERMINAL_STATE_MEMBER);
        write_private_readonly(&path, bytes)?;
        self.terminal_state_written = true;
        Ok(path)
    }

    pub fn quarantine(self) -> Result<PathBuf, PublishError> {
        self.check_output()?;
        let quarantine = self.output_root.join(format!(
            ".{}.invalid-{}",
            self.capture_id,
            ulid::Ulid::generate().to_string().to_ascii_lowercase()
        ));
        crate::path_safety::rename_directory(&self.staging_path, &quarantine)?;
        crate::path_safety::sync_directory(&self.output_root)?;
        Ok(quarantine)
    }

    pub fn discard(self) -> Result<(), PublishError> {
        self.check_output()?;
        fs::remove_dir_all(&self.staging_path)?;
        crate::path_safety::sync_directory(&self.output_root)?;
        Ok(())
    }

    pub fn publish(
        self,
        registry: &EventContractRegistry,
        input: RecordingBundleInput,
    ) -> Result<PublishedRecording, PublishError> {
        self.publish_with_fault(registry, input, PublishFault::None)
    }

    pub(crate) fn publish_with_fault(
        self,
        registry: &EventContractRegistry,
        input: RecordingBundleInput,
        fault: PublishFault,
    ) -> Result<PublishedRecording, PublishError> {
        let mut staging = self;
        let result = staging.try_publish(registry, input, fault);
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                let _ = staging.quarantine();
                Err(error)
            }
        }
    }

    fn try_publish(
        &mut self,
        registry: &EventContractRegistry,
        input: RecordingBundleInput,
        fault: PublishFault,
    ) -> Result<PublishedRecording, PublishError> {
        self.check_output()?;
        if input.capture_id != self.capture_id {
            return Err(PublishError::InvalidIdentity(
                "capture_id does not match staging".into(),
            ));
        }
        ensure_identity(&input)?;
        let events_path = self.events_path();
        regular_owned_member(&events_path)?;
        let source = Members::Directory(self.staging_path.clone());
        validate_input_movie(&source, &input.validation.request)?;
        super::publish_state::validate_initial_state_member(
            &self.staging_path,
            &input.validation.request,
            &input.runtime,
        )?;
        let mut snapshot_members =
            validate_initial_snapshot_members(&self.staging_path, &input.validation.request)?;
        snapshot_members.extend(validate_terminal_snapshot_members(
            &source,
            &input.validation.request,
        )?);
        if let Some(member) = validate_terminal_state_member(&source, &input.validation.request)? {
            snapshot_members.push(member);
        }
        if fs::symlink_metadata(&self.destination_path).is_ok() {
            let destination = self.destination_path.clone();
            return Err(PublishError::DestinationExists(destination));
        }
        let validated = match validate_recording(&events_path, registry, input.validation.clone()) {
            Ok(value) => value,
            Err(error) => return Err(PublishError::Validation(error)),
        };
        let manifest = build_manifest(&input, registry, &validated, snapshot_members)?;
        let mut manifest_bytes = match serde_json::to_vec_pretty(&manifest) {
            Ok(value) => value,
            Err(error) => return Err(PublishError::Manifest(error)),
        };
        manifest_bytes.push(b'\n');
        let manifest_sha256 = hex::encode(Sha256::digest(&manifest_bytes));
        self.check_output()?;
        let manifest_path = self.staging_path.join(MANIFEST_MEMBER);
        let mut manifest_file = match crate::private_fs::create_private_file(&manifest_path) {
            Ok(value) => value,
            Err(error) => return Err(PublishError::Io(error)),
        };
        if fault == PublishFault::ManifestWrite {
            return Err(PublishError::Injected("manifest_write"));
        }
        if fault == PublishFault::ManifestShortWrite {
            let _ = manifest_file.write(&manifest_bytes[..manifest_bytes.len() / 2]);
            return Err(PublishError::Injected("manifest_short_write"));
        }
        if let Err(error) = manifest_file.write_all(&manifest_bytes) {
            return Err(PublishError::Io(error));
        }
        if fault == PublishFault::ManifestSync {
            return Err(PublishError::Injected("manifest_sync"));
        }
        if let Err(error) = manifest_file.sync_all() {
            return Err(PublishError::Io(error));
        }
        drop(manifest_file);
        self.check_output()?;
        match fs::remove_file(self.staging_path.join(RECOVERY_OWNER_MEMBER)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(PublishError::Io(error)),
        }
        super::publish_layout::validate_final_layout(
            &self.staging_path,
            &input.validation.request,
        )?;
        if let Err(error) = crate::path_safety::sync_directory(&self.staging_path) {
            return Err(PublishError::Io(error));
        }
        if fs::symlink_metadata(&self.destination_path).is_ok() {
            let destination = self.destination_path.clone();
            return Err(PublishError::DestinationExists(destination));
        }
        if fault == PublishFault::Rename {
            return Err(PublishError::Injected("rename"));
        }
        self.check_output()?;
        if let Err(error) =
            crate::path_safety::rename_directory(&self.staging_path, &self.destination_path)
        {
            return Err(PublishError::Io(error));
        }
        self.staging_path = self.destination_path.clone();
        if let Err(error) = crate::path_safety::sync_directory(&self.output_root) {
            return Err(PublishError::Io(error));
        }
        Ok(PublishedRecording {
            bundle_path: self.destination_path.clone(),
            manifest_sha256,
            manifest,
        })
    }
}

fn build_manifest(
    input: &RecordingBundleInput,
    registry: &EventContractRegistry,
    validated: &ValidatedRecording,
    snapshot_members: Vec<MemberDescriptor>,
) -> Result<RecordingManifest, PublishError> {
    let mut clock_domains = BTreeSet::new();
    for identity in &input.validation.request.event_classes {
        clock_domains.insert(
            registry
                .validate_identity(identity)
                .map_err(|error| PublishError::InvalidIdentity(error.to_string()))?
                .clock_domain
                .clone(),
        );
    }
    let producer = validated.terminal();
    let stream = validated.stream();
    let mut members = vec![MemberDescriptor {
        role: MemberRole::Events,
        path: EVENTS_MEMBER.into(),
        sha256: stream.sha256.clone(),
        bytes: stream.physical_bytes,
        records: Some(stream.records),
    }];
    if let Some(identity) = &input.validation.request.input_movie {
        members.push(MemberDescriptor {
            role: MemberRole::InputMovie,
            path: INPUT_MOVIE_MEMBER.into(),
            sha256: identity.sha256.clone(),
            bytes: identity.bytes,
            records: Some(identity.frames),
        });
    }
    if let Some(identity) = input.validation.request.state_member() {
        members.push(super::publish_state::member_descriptor(&identity));
    }
    members.extend(snapshot_members);
    Ok(RecordingManifest {
        format_version: RECORDING_FORMAT_VERSION,
        capture_id: input.capture_id.clone(),
        capture_kind: super::recording_manifest::CaptureKind::RecordWindow,
        created_at_unix_ms: input.created_at_unix_ms,
        request_digest_sha256: input.request_digest_sha256.clone(),
        runtime: input.runtime.clone(),
        request: input.validation.request.clone(),
        scope: EffectiveScope {
            origin: input.validation.origin,
            f_origin: producer.f_origin,
            f_start: input.validation.f_start,
            f_end: input.validation.f_end,
            clock_domains: clock_domains.into_iter().collect(),
            event_order: input.event_order,
            observation_start: input.validation.observation_start.clone(),
        },
        terminal: TerminalFacts {
            operation_outcome: producer.operation_outcome,
            execution_outcome: producer.execution_outcome,
            integrity: validated.integrity(),
            publication: PublicationOutcome::Published,
            final_execution_state: producer.final_execution_state,
            final_frame: producer.final_frame,
            stop_event: producer.stop_event.clone(),
            reason: producer.reason.clone(),
            event_classes: producer.event_classes.clone(),
        },
        counters: RecordingCounters {
            frames: producer.counters.frames,
            events: stream.records,
            bytes: stream.physical_bytes,
            dropped: producer.counters.dropped,
        },
        loss: producer.loss.clone(),
        cleanup: producer.cleanup.clone(),
        members,
    })
}

pub(super) fn valid_snapshot_label(label: &str) -> bool {
    crate::path_safety::is_hyphenated_ascii_id(label, 64)
}

pub(super) fn valid_profile_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn terminal_snapshot_path(root: &Path, label: &str) -> PathBuf {
    root.join(SNAPSHOTS_DIR).join(format!("{label}.bin"))
}

fn initial_snapshot_path(root: &Path, label: &str) -> PathBuf {
    root.join(INITIAL_SNAPSHOTS_DIR)
        .join(format!("{label}.bin"))
}

fn validate_initial_snapshot_members(
    bundle_path: &Path,
    request: &super::recording_manifest::RecordingRequest,
) -> Result<Vec<MemberDescriptor>, PublishError> {
    let directory = bundle_path.join(INITIAL_SNAPSHOTS_DIR);
    if request.initial_snapshots.is_empty() {
        if fs::symlink_metadata(&directory).is_ok() {
            return Err(PublishError::InvalidIdentity(
                "unexpected initial snapshot directory".into(),
            ));
        }
        return Ok(Vec::new());
    }
    if request.initial_snapshots.len()
        > usize::try_from(crate::live::recording_capability::CORE_MAX_INITIAL_SNAPSHOT_MEMBERS)
            .unwrap_or(usize::MAX)
    {
        return Err(PublishError::InvalidIdentity(
            "initial snapshot member count exceeds the Core bound".into(),
        ));
    }
    let metadata = fs::symlink_metadata(&directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(PublishError::UnsafeMember(directory));
    }
    let mut labels = BTreeSet::new();
    let mut expected_names = BTreeSet::new();
    let mut members = Vec::with_capacity(request.initial_snapshots.len());
    let mut total_bytes = 0u64;
    for snapshot in &request.initial_snapshots {
        if !valid_snapshot_label(&snapshot.label)
            || snapshot.memory_type.is_empty()
            || snapshot.memory_type.len() > 128
            || snapshot.length == 0
            || snapshot.length
                > crate::live::recording_capability::CORE_MAX_INITIAL_SNAPSHOT_MEMBER_BYTES
            || snapshot.address.checked_add(snapshot.length).is_none()
            || !labels.insert(snapshot.label.as_str())
        {
            return Err(PublishError::InvalidIdentity(
                "initial snapshot request identity is invalid".into(),
            ));
        }
        total_bytes = total_bytes.checked_add(snapshot.length).ok_or_else(|| {
            PublishError::InvalidIdentity("initial snapshot byte total overflow".into())
        })?;
        if total_bytes > crate::live::recording_capability::CORE_MAX_INITIAL_SNAPSHOT_TOTAL_BYTES {
            return Err(PublishError::InvalidIdentity(
                "initial snapshot byte total exceeds the Core bound".into(),
            ));
        }
        let file_name = format!("{}.bin", snapshot.label);
        expected_names.insert(file_name.clone());
        let bytes = crate::path_safety::read_bounded_regular_member(
            bundle_path,
            &format!("{INITIAL_SNAPSHOTS_DIR}/{file_name}"),
            snapshot.length,
        )?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != snapshot.length {
            return Err(PublishError::InvalidIdentity(format!(
                "initial snapshot {} size mismatch",
                snapshot.label
            )));
        }
        members.push(MemberDescriptor {
            role: MemberRole::InitialSnapshot,
            path: format!("{INITIAL_SNAPSHOTS_DIR}/{file_name}"),
            sha256: hex::encode(Sha256::digest(&bytes)),
            bytes: snapshot.length,
            records: None,
        });
    }
    let actual_names = fs::read_dir(&directory)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if actual_names != expected_names {
        return Err(PublishError::InvalidIdentity(
            "initial snapshot directory contains missing or extra members".into(),
        ));
    }
    Ok(members)
}

fn validate_terminal_snapshot_members(
    source: &Members,
    request: &super::recording_manifest::RecordingRequest,
) -> Result<Vec<MemberDescriptor>, PublishError> {
    if request.terminal_snapshots.is_empty() {
        if source.contains(SNAPSHOTS_DIR) {
            return Err(PublishError::InvalidIdentity(
                "unexpected terminal snapshot directory".into(),
            ));
        }
        return Ok(Vec::new());
    }
    if request.terminal_snapshots.len()
        > usize::try_from(crate::live::recording_capability::CORE_MAX_TERMINAL_SNAPSHOT_MEMBERS)
            .unwrap_or(usize::MAX)
    {
        return Err(PublishError::InvalidIdentity(
            "terminal snapshot member count exceeds the Core bound".into(),
        ));
    }
    if let Some(root) = source.directory() {
        let directory = root.join(SNAPSHOTS_DIR);
        let metadata = fs::symlink_metadata(&directory)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(PublishError::UnsafeMember(directory));
        }
    }
    let mut labels = BTreeSet::new();
    let mut expected_names = BTreeSet::new();
    let mut members = Vec::with_capacity(request.terminal_snapshots.len());
    let mut total_bytes = 0u64;
    for snapshot in &request.terminal_snapshots {
        if !valid_snapshot_label(&snapshot.label)
            || snapshot.memory_type.is_empty()
            || snapshot.memory_type.len() > 128
            || snapshot.length == 0
            || snapshot.length
                > crate::live::recording_capability::CORE_MAX_TERMINAL_SNAPSHOT_MEMBER_BYTES
            || snapshot.address.checked_add(snapshot.length).is_none()
            || !labels.insert(snapshot.label.as_str())
        {
            return Err(PublishError::InvalidIdentity(
                "terminal snapshot request identity is invalid".into(),
            ));
        }
        total_bytes = total_bytes.checked_add(snapshot.length).ok_or_else(|| {
            PublishError::InvalidIdentity("terminal snapshot byte total overflow".into())
        })?;
        if total_bytes > crate::live::recording_capability::CORE_MAX_TERMINAL_SNAPSHOT_TOTAL_BYTES {
            return Err(PublishError::InvalidIdentity(
                "terminal snapshot byte total exceeds the Core bound".into(),
            ));
        }
        let file_name = format!("{}.bin", snapshot.label);
        expected_names.insert(file_name.clone());
        let bytes = source.read(&format!("{SNAPSHOTS_DIR}/{file_name}"), snapshot.length)?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != snapshot.length {
            return Err(PublishError::InvalidIdentity(format!(
                "terminal snapshot {} size mismatch",
                snapshot.label
            )));
        }
        members.push(MemberDescriptor {
            role: MemberRole::TerminalSnapshot,
            path: format!("{SNAPSHOTS_DIR}/{file_name}"),
            sha256: hex::encode(Sha256::digest(&bytes)),
            bytes: snapshot.length,
            records: None,
        });
    }
    // The archive codec already requires exactly the declared member names.
    if let Some(root) = source.directory() {
        let actual_names = fs::read_dir(root.join(SNAPSHOTS_DIR))?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<Result<BTreeSet<_>, _>>()?;
        if actual_names != expected_names {
            return Err(PublishError::InvalidIdentity(
                "terminal snapshot directory contains missing or extra members".into(),
            ));
        }
    }
    Ok(members)
}

fn validate_terminal_state_member(
    source: &Members,
    request: &super::recording_manifest::RecordingRequest,
) -> Result<Option<MemberDescriptor>, PublishError> {
    let Some(identity) = &request.terminal_state else {
        if source.contains(TERMINAL_STATE_MEMBER) {
            return Err(PublishError::InvalidIdentity(
                "unexpected terminal state member".into(),
            ));
        }
        return Ok(None);
    };
    if !valid_profile_id(&identity.profile) || !valid_hex_digest(&identity.contract_sha256, 32) {
        return Err(PublishError::InvalidIdentity(
            "terminal state request identity is invalid".into(),
        ));
    }
    let bytes = source.read(
        TERMINAL_STATE_MEMBER,
        crate::live::recording_capability::CORE_MAX_TERMINAL_STATE_BYTES,
    )?;
    if bytes.is_empty()
        || u64::try_from(bytes.len()).unwrap_or(u64::MAX)
            > crate::live::recording_capability::CORE_MAX_TERMINAL_STATE_BYTES
    {
        return Err(PublishError::InvalidIdentity(
            "terminal state member exceeds the Core bound".into(),
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| PublishError::InvalidIdentity(error.to_string()))?;
    if !value.is_object()
        || crate::track::observe::canonical_json(&value).as_bytes() != bytes.as_ref()
    {
        return Err(PublishError::InvalidIdentity(
            "terminal state member is not canonical object JSON".into(),
        ));
    }
    Ok(Some(MemberDescriptor {
        role: MemberRole::TerminalState,
        path: TERMINAL_STATE_MEMBER.into(),
        sha256: hex::encode(Sha256::digest(&bytes)),
        bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        records: None,
    }))
}

pub fn verify_published_recording(
    bundle_path: &Path,
    registry: &EventContractRegistry,
) -> Result<VerifiedPublishedRecording, PublishedBundleError> {
    verify_published_recording_checked(bundle_path, registry, |_, _| Ok(()))
}

pub(crate) fn verify_published_recording_checked(
    bundle_path: &Path,
    registry: &EventContractRegistry,
    check: impl FnOnce(&Path, &RecordingManifest) -> Result<(), PublishedBundleError>,
) -> Result<VerifiedPublishedRecording, PublishedBundleError> {
    let metadata = fs::symlink_metadata(bundle_path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(PublishedBundleError::Invalid(
            "bundle path must be a real directory".into(),
        ));
    }
    let bundle_path = fs::canonicalize(bundle_path)?;
    let manifest_path = bundle_path.join(MANIFEST_MEMBER);
    let manifest_metadata = fs::symlink_metadata(&manifest_path)
        .map_err(|_| PublishedBundleError::UnsafeManifest(manifest_path.clone()))?;
    if manifest_metadata.file_type().is_symlink() || !manifest_metadata.is_file() {
        return Err(PublishedBundleError::UnsafeManifest(manifest_path));
    }
    if manifest_metadata.len() > MAX_MANIFEST_BYTES {
        return Err(PublishedBundleError::ManifestTooLarge);
    }
    let manifest_bytes = crate::path_safety::read_bounded_regular_member(
        &bundle_path,
        MANIFEST_MEMBER,
        MAX_MANIFEST_BYTES,
    )?;
    let manifest = match parse_manifest(std::str::from_utf8(&manifest_bytes).map_err(|error| {
        PublishedBundleError::Invalid(format!("manifest is not UTF-8: {error}"))
    })?)? {
        BundleManifest::Legacy(_) => return Err(PublishedBundleError::LegacyFormat),
        BundleManifest::Recording(manifest) => *manifest,
    };
    check(&bundle_path, &manifest)?;
    let source = Members::Directory(bundle_path.clone());
    let validated = verify_recording_members(&source, &manifest, registry)?;
    Ok(VerifiedPublishedRecording {
        xbox_xid: validated.xbox_xid,
        np2kai_opna: validated.np2kai_opna,
        pcsx2_sio2: validated.pcsx2_sio2,
        dc_maple: validated.dc_maple,
        wii_acl: validated.wii_acl,
        gc_si: validated.gc_si,
        bundle_path,
        manifest_sha256: hex::encode(Sha256::digest(&manifest_bytes)),
        manifest,
    })
}

/// The directory reader checks the filesystem. The archive codec checks
/// canonical headers, layout, member lengths and hashes before this call.
/// Both sources must then pass the same publication and event contracts.
pub(super) fn verify_recording_members(
    source: &Members,
    manifest: &RecordingManifest,
    registry: &EventContractRegistry,
) -> Result<ValidatedRecording, PublishedBundleError> {
    if manifest.format_version != RECORDING_FORMAT_VERSION
        || manifest.capture_kind != super::recording_manifest::CaptureKind::RecordWindow
        || manifest.terminal.publication != PublicationOutcome::Published
        || manifest.members.len()
            != 1 + usize::from(manifest.request.input_movie.is_some())
                + usize::from(manifest.request.state_member().is_some())
                + manifest.request.terminal_snapshots.len()
                + manifest.request.initial_snapshots.len()
                + usize::from(manifest.request.terminal_state.is_some())
    {
        return Err(PublishedBundleError::Invalid(
            "recording manifest shape or publication state mismatch".into(),
        ));
    }
    let validation = RecordingValidationInput {
        request: manifest.request.clone(),
        origin: manifest.scope.origin,
        f_start: manifest.scope.f_start,
        f_end: manifest.scope.f_end,
        observation_start: manifest.scope.observation_start.clone(),
        terminal: ProducerTerminalReport {
            operation_outcome: manifest.terminal.operation_outcome,
            execution_outcome: manifest.terminal.execution_outcome,
            claimed_integrity: manifest.terminal.integrity,
            final_execution_state: manifest.terminal.final_execution_state,
            final_frame: manifest.terminal.final_frame,
            f_origin: manifest.scope.f_origin,
            counters: manifest.counters.clone(),
            loss: manifest.loss.clone(),
            cleanup: manifest.cleanup.clone(),
            stop_event: manifest.terminal.stop_event.clone(),
            reason: manifest.terminal.reason.clone(),
            event_classes: manifest.terminal.event_classes.clone(),
        },
    };
    ensure_identity(&RecordingBundleInput {
        capture_id: manifest.capture_id.clone(),
        created_at_unix_ms: manifest.created_at_unix_ms,
        request_digest_sha256: manifest.request_digest_sha256.clone(),
        runtime: manifest.runtime.clone(),
        event_order: manifest.scope.event_order,
        validation: validation.clone(),
    })
    .map_err(|error| PublishedBundleError::Invalid(error.to_string()))?;
    if let Some(root) = source.directory() {
        super::publish_layout::validate_final_layout(root, &manifest.request)
            .map_err(|error| PublishedBundleError::Invalid(error.to_string()))?;
    }
    let event_members: Vec<_> = manifest
        .members
        .iter()
        .filter(|member| member.role == MemberRole::Events)
        .collect();
    if event_members.len() != 1 || event_members[0].path != EVENTS_MEMBER {
        return Err(PublishedBundleError::Invalid(
            "unexpected recording member layout".into(),
        ));
    }
    let member = event_members[0];
    validate_input_movie(source, &manifest.request)
        .map_err(|error| PublishedBundleError::Invalid(error.to_string()))?;
    let initial_snapshot_members = if let Some(root) = source.directory() {
        super::publish_state::validate_initial_state_member(
            root,
            &manifest.request,
            &manifest.runtime,
        )
        .map_err(|error| PublishedBundleError::Invalid(error.to_string()))?;
        validate_initial_snapshot_members(root, &manifest.request)
            .map_err(|error| PublishedBundleError::Invalid(error.to_string()))?
    } else {
        // Direct archive replay supports windows without imported initial data.
        if manifest.request.state_member().is_some()
            || !manifest.request.initial_snapshots.is_empty()
        {
            return Err(PublishedBundleError::Invalid(
                "buffered replay cannot verify initial state or snapshots".into(),
            ));
        }
        Vec::new()
    };
    let snapshot_members = validate_terminal_snapshot_members(source, &manifest.request)
        .map_err(|error| PublishedBundleError::Invalid(error.to_string()))?;
    let terminal_state_member = validate_terminal_state_member(source, &manifest.request)
        .map_err(|error| PublishedBundleError::Invalid(error.to_string()))?;
    if let Some(identity) = &manifest.request.input_movie {
        let movie_members: Vec<_> = manifest
            .members
            .iter()
            .filter(|member| member.role == MemberRole::InputMovie)
            .collect();
        if movie_members.len() != 1
            || movie_members[0].path != INPUT_MOVIE_MEMBER
            || movie_members[0].sha256 != identity.sha256
            || movie_members[0].bytes != identity.bytes
            || movie_members[0].records != Some(identity.frames)
        {
            return Err(PublishedBundleError::Invalid(
                "input movie member descriptor mismatch".into(),
            ));
        }
    }
    if let Some(identity) = manifest.request.state_member() {
        if !super::publish_state::descriptor_matches(&manifest.members, &identity) {
            return Err(PublishedBundleError::Invalid(
                "initial state member descriptor mismatch".into(),
            ));
        }
    }
    let described_snapshots: Vec<_> = manifest
        .members
        .iter()
        .filter(|member| member.role == MemberRole::TerminalSnapshot)
        .collect();
    if described_snapshots != snapshot_members.iter().collect::<Vec<_>>() {
        return Err(PublishedBundleError::Invalid(
            "terminal snapshot member descriptor mismatch".into(),
        ));
    }
    let described_initial_snapshots: Vec<_> = manifest
        .members
        .iter()
        .filter(|member| member.role == MemberRole::InitialSnapshot)
        .collect();
    if described_initial_snapshots != initial_snapshot_members.iter().collect::<Vec<_>>() {
        return Err(PublishedBundleError::Invalid(
            "initial snapshot member descriptor mismatch".into(),
        ));
    }
    let described_terminal_state: Vec<_> = manifest
        .members
        .iter()
        .filter(|member| member.role == MemberRole::TerminalState)
        .collect();
    if described_terminal_state
        != terminal_state_member
            .as_ref()
            .into_iter()
            .collect::<Vec<_>>()
    {
        return Err(PublishedBundleError::Invalid(
            "terminal state member descriptor mismatch".into(),
        ));
    }
    if let Some(root) = source.directory() {
        regular_owned_member(&root.join(EVENTS_MEMBER))
            .map_err(|error| PublishedBundleError::Invalid(error.to_string()))?;
    }
    let validated =
        super::recording::validate_recording_stream(source.events()?, registry, validation)?;
    let stream = validated.stream();
    if validated.integrity() != manifest.terminal.integrity
        || stream.sha256 != member.sha256
        || stream.physical_bytes != member.bytes
        || member.records != Some(stream.records)
        || manifest.counters.events != stream.records
        || manifest.counters.bytes != stream.physical_bytes
    {
        return Err(PublishedBundleError::Invalid(
            "recording member hash, counters, or integrity mismatch".into(),
        ));
    }
    Ok(validated)
}
