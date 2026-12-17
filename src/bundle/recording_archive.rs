//! Offline storage for published v2 recordings. A single checksummed zstd
//! frame holds a deterministic ustar stream, manifest first. Archive headers
//! are compared to the expected headers, never used as extraction paths.
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::publish::{
    valid_capture_id, valid_hex_digest, valid_snapshot_label, verify_published_recording,
    EVENTS_MEMBER, INITIAL_SNAPSHOTS_DIR, INPUT_MOVIE_MEMBER, MANIFEST_MEMBER, MAX_MANIFEST_BYTES,
    SNAPSHOTS_DIR, TERMINAL_STATE_MEMBER,
};
use super::publish_members::Buffered;
use super::publish_state::INITIAL_STATE_MEMBER;
use super::recording_manifest::{
    Integrity, MemberRole, PublicationOutcome, RecordingManifest, RECORDING_FORMAT_VERSION,
};
use crate::event_contracts::EventContractRegistry;
use crate::live::recording_capability as limits;
use crate::{path_safety, private_fs};

const WINDOW_LOG: u32 = 23;
const TAR_BLOCK: usize = 512;

// Create private objects at birth. A default Windows security descriptor can
// select a group owner, which we must never try to take over after creation.
pub(super) struct ArchiveFile {
    // Close the handle before TempPath removes an unpublished file on Windows.
    pub(super) file: File,
    path: tempfile::TempPath,
}

impl ArchiveFile {
    pub(super) fn new(root: &Path) -> io::Result<Self> {
        let (file, path) = tempfile::Builder::new()
            .make_in(root, private_fs::create_private_file)?
            .into_parts();
        Ok(Self { file, path })
    }

    pub(super) fn publish(self, destination: &Path) -> io::Result<()> {
        drop(self.file);
        self.path
            .persist_noclobber(destination)
            .map_err(|e| e.error)
    }
}

pub(super) struct RestoreStage {
    path: PathBuf,
    published: bool,
}

impl RestoreStage {
    pub(super) fn new(root: &Path) -> io::Result<Self> {
        let path = root.join(format!(".restore-{}", ulid::Ulid::generate()));
        private_fs::create_private_dir(&path)?;
        Ok(Self {
            path,
            published: false,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn publish(mut self, destination: &Path) -> io::Result<()> {
        publish_directory(&self.path, destination)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for RestoreStage {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub path: PathBuf,
    pub manifest_sha256: String,
    pub capture_id: String,
    pub integrity: Integrity,
    pub members: usize,
    pub expanded_bytes: u64,
    pub archive_bytes: u64,
}

pub(super) fn directory(path: &Path) -> Result<PathBuf> {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "expected a real output directory"
    );
    Ok(fs::canonicalize(path)?)
}

pub(super) fn require_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => anyhow::bail!("output already exists: {}", path.display()),
    }
}

pub(super) fn header(path: &str, size: u64) -> Result<tar::Header> {
    let mut h = tar::Header::new_ustar();
    h.set_path(path)?;
    h.set_entry_type(tar::EntryType::Regular);
    h.set_mode(0o600);
    h.set_mtime(0);
    h.set_uid(0);
    h.set_gid(0);
    h.set_size(size);
    h.set_cksum();
    Ok(h)
}

fn check_layout(m: &RecordingManifest) -> Result<()> {
    ensure!(
        m.format_version == RECORDING_FORMAT_VERSION
            && m.terminal.publication == PublicationOutcome::Published
            && valid_capture_id(&m.capture_id),
        "expected a published v2 recording"
    );
    limits::validate_recording_class_limits(
        &m.request.limits,
        m.request.event_classes.iter().map(|c| c.id.as_str()),
    )?;
    ensure!(
        m.request.initial_snapshots.len() as u64 <= limits::CORE_MAX_INITIAL_SNAPSHOT_MEMBERS
            && m.request.terminal_snapshots.len() as u64
                <= limits::CORE_MAX_TERMINAL_SNAPSHOT_MEMBERS,
        "too many recording snapshots"
    );
    let mut expected = std::collections::BTreeMap::new();
    expected.insert(
        EVENTS_MEMBER.to_owned(),
        (MemberRole::Events, m.request.limits.max_bytes),
    );
    if m.request.input_movie.is_some() {
        expected.insert(
            INPUT_MOVIE_MEMBER.to_owned(),
            (MemberRole::InputMovie, limits::CORE_MAX_INPUT_MOVIE_BYTES),
        );
    }
    if m.request.state_member().is_some() {
        expected.insert(
            INITIAL_STATE_MEMBER.to_owned(),
            (
                MemberRole::InitialState,
                limits::CORE_MAX_RECORDING_STATE_BYTES,
            ),
        );
    }
    if m.request.terminal_state.is_some() {
        expected.insert(
            TERMINAL_STATE_MEMBER.to_owned(),
            (
                MemberRole::TerminalState,
                limits::CORE_MAX_TERMINAL_STATE_BYTES,
            ),
        );
    }
    for snapshot in &m.request.initial_snapshots {
        ensure!(
            valid_snapshot_label(&snapshot.label),
            "invalid initial snapshot label"
        );
        expected.insert(
            format!("{INITIAL_SNAPSHOTS_DIR}/{}.bin", snapshot.label),
            (
                MemberRole::InitialSnapshot,
                limits::CORE_MAX_INITIAL_SNAPSHOT_MEMBER_BYTES,
            ),
        );
    }
    for snapshot in &m.request.terminal_snapshots {
        ensure!(
            valid_snapshot_label(&snapshot.label),
            "invalid terminal snapshot label"
        );
        expected.insert(
            format!("{SNAPSHOTS_DIR}/{}.bin", snapshot.label),
            (
                MemberRole::TerminalSnapshot,
                limits::CORE_MAX_TERMINAL_SNAPSHOT_MEMBER_BYTES,
            ),
        );
    }
    for member in &m.members {
        let (role, max) = expected
            .remove(&member.path)
            .context("unexpected or duplicate member")?;
        ensure!(
            role == member.role && member.bytes <= max && valid_hex_digest(&member.sha256, 32),
            "invalid recording member type, size or digest"
        );
    }
    ensure!(expected.is_empty(), "missing recording member");
    Ok(())
}

/// Publish only after re-reading the compressed bytes against the original pin.
pub fn pack(bundle: &Path, pin: &str, output: &Path) -> Result<Receipt> {
    let root = directory(output.parent().context("missing archive parent")?)?;
    let output = root.join(output.file_name().context("missing archive name")?);
    require_absent(&output)?;
    ensure!(
        !root.starts_with(fs::canonicalize(bundle)?),
        "archive would modify its source bundle"
    );
    let verified = verify_published_recording(bundle, &EventContractRegistry::builtin()?)?;
    ensure!(verified.manifest_sha256 == pin, "manifest digest mismatch");
    let mut temp = ArchiveFile::new(&root)?;
    let mut archive = writer(&mut temp.file)?;
    append_recording(
        &mut archive,
        "",
        &verified.bundle_path,
        &verified.manifest,
        pin,
    )?;
    archive.into_inner()?.finish()?.sync_all()?;
    temp.file.rewind()?;
    let receipt = decode(&mut temp.file, pin, None, output.clone())?;
    temp.publish(&output)?;
    path_safety::sync_directory(&root)?;
    Ok(receipt)
}

pub(super) type Writer<'a> = tar::Builder<zstd::Encoder<'static, &'a mut File>>;

pub(super) fn writer(file: &mut File) -> Result<Writer<'_>> {
    let mut encoder = zstd::Encoder::new(file, 3)?;
    encoder.window_log(WINDOW_LOG)?;
    encoder.include_checksum(true)?;
    Ok(tar::Builder::new(encoder))
}

pub(super) fn append_recording(
    archive: &mut Writer<'_>,
    prefix: &str,
    root: &Path,
    recording: &RecordingManifest,
    pin: &str,
) -> Result<()> {
    check_layout(recording)?;
    let manifest =
        path_safety::read_bounded_regular_member(root, MANIFEST_MEMBER, MAX_MANIFEST_BYTES)?;
    ensure!(
        hex::encode(Sha256::digest(&manifest)) == pin,
        "source manifest changed"
    );
    archive.append(
        &header(&format!("{prefix}{MANIFEST_MEMBER}"), manifest.len() as u64)?,
        manifest.as_slice(),
    )?;
    for member in &recording.members {
        let file = path_safety::open_regular_member_no_follow(root, &member.path)?;
        ensure!(
            file.metadata()?.len() == member.bytes,
            "source member size changed"
        );
        archive.append(
            &header(&format!("{prefix}{}", member.path), member.bytes)?,
            file.take(member.bytes),
        )?;
    }
    Ok(())
}

fn check_padding(input: &mut impl Read, bytes: u64) -> Result<()> {
    let mut block = [0; TAR_BLOCK];
    input.read_exact(&mut block[..(TAR_BLOCK - bytes as usize % TAR_BLOCK) % TAR_BLOCK])?;
    ensure!(block == [0; TAR_BLOCK], "nonzero tar padding");
    Ok(())
}

pub(super) fn decoder<R: Read>(source: R) -> Result<zstd::Decoder<'static, BufReader<R>>> {
    let mut input = zstd::Decoder::with_buffer(BufReader::new(source))?.single_frame();
    input.window_log_max(WINDOW_LOG)?;
    Ok(input)
}

// Only bounded metadata may be read before the independent pin matches.
// Member names are regenerated locally, never taken from tar metadata.
pub(super) fn metadata(input: &mut impl Read, name: &str, limit: u64) -> Result<Vec<u8>> {
    let mut h = tar::Header::new_ustar();
    input.read_exact(h.as_mut_bytes())?;
    let size = h.size()?;
    ensure!(
        size <= limit && h.as_bytes() == header(name, size)?.as_bytes(),
        "invalid recording archive metadata header for {name}"
    );
    let mut raw = vec![0; usize::try_from(size)?];
    input.read_exact(&mut raw)?;
    check_padding(input, size)?;
    Ok(raw)
}

pub(super) fn read_manifest(
    input: &mut impl Read,
    prefix: &str,
    pin: &str,
) -> Result<(RecordingManifest, Vec<u8>)> {
    let raw = metadata(
        input,
        &format!("{prefix}{MANIFEST_MEMBER}"),
        MAX_MANIFEST_BYTES,
    )?;
    ensure!(
        hex::encode(Sha256::digest(&raw)) == pin,
        "manifest digest mismatch"
    );
    let m: RecordingManifest = serde_json::from_slice(&raw)?;
    check_layout(&m)?;
    Ok((m, raw))
}

pub(super) enum Destination<'a> {
    Check,
    Directory(&'a Path),
    Buffer(&'a mut Buffered),
}

pub(super) fn read_members(
    input: &mut impl Read,
    prefix: &str,
    m: &RecordingManifest,
    mut destination: Destination<'_>,
) -> Result<u64> {
    let mut expanded_bytes = 0u64;
    let mut h = tar::Header::new_ustar();
    let mut dirs = BTreeSet::new();
    let mut buffer = vec![0; 64 * 1024];
    for member in &m.members {
        input.read_exact(h.as_mut_bytes())?;
        ensure!(
            h.as_bytes() == header(&format!("{prefix}{}", member.path), member.bytes)?.as_bytes(),
            "archive header mismatch for {}",
            member.path
        );
        let mut copy = |output: &mut dyn Write| -> Result<()> {
            let mut digest = Sha256::new();
            let mut remaining = member.bytes;
            while remaining > 0 {
                let n = remaining.min(buffer.len() as u64) as usize;
                input.read_exact(&mut buffer[..n])?;
                digest.update(&buffer[..n]);
                output.write_all(&buffer[..n])?;
                remaining -= n as u64;
            }
            ensure!(
                hex::encode(digest.finalize()) == member.sha256,
                "member digest mismatch for {}",
                member.path
            );
            check_padding(input, member.bytes)?;
            Ok(())
        };
        match &mut destination {
            Destination::Check => copy(&mut io::sink())?,
            Destination::Directory(root) => {
                let dest = root.join(&member.path);
                let parent = dest.parent().context("missing member parent")?;
                if parent != *root && dirs.insert(parent.to_owned()) {
                    private_fs::create_private_dir(parent)?;
                }
                let mut file = private_fs::create_private_file(&dest)?;
                copy(&mut file)?;
                file.sync_all()?;
            }
            Destination::Buffer(files) => {
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(usize::try_from(member.bytes)?)?;
                copy(&mut bytes)?;
                files.insert(member.path.clone(), std::sync::Arc::new(bytes));
            }
        }
        expanded_bytes += member.bytes;
    }
    for dir in dirs {
        path_safety::sync_directory(&dir)?;
    }
    Ok(expanded_bytes)
}

pub(super) fn finish<R: Read>(mut input: zstd::Decoder<'_, BufReader<R>>) -> Result<R> {
    let mut end = [0; TAR_BLOCK * 2];
    input.read_exact(&mut end)?;
    ensure!(
        end == [0; TAR_BLOCK * 2] && input.read(&mut [0])? == 0,
        "invalid tar end or trailing member"
    );
    let mut source = input.finish();
    ensure!(
        source.fill_buf()?.is_empty(),
        "trailing data or additional zstd frame"
    );
    Ok(source.into_inner())
}

fn decode(
    file: &mut File,
    pin: &str,
    staging: Option<&Path>,
    mut path: PathBuf,
) -> Result<Receipt> {
    let archive_bytes = file.metadata()?.len();
    let mut input = decoder(file)?;
    let (m, raw) = read_manifest(&mut input, "", pin)?;
    if let Some(root) = staging {
        path.push(&m.capture_id);
        require_absent(&path)?;
        private_fs::write_private_file(&root.join(MANIFEST_MEMBER), &raw)?;
    }
    let target = staging.map_or(Destination::Check, Destination::Directory);
    let expanded_bytes = raw.len() as u64 + read_members(&mut input, "", &m, target)?;
    finish(input)?;
    Ok(Receipt {
        path,
        manifest_sha256: pin.to_owned(),
        capture_id: m.capture_id,
        integrity: m.terminal.integrity,
        members: m.members.len(),
        expanded_bytes,
        archive_bytes,
    })
}

/// Decode into a fresh private staging directory. The normal bundle verifier
/// replays the original publication checks before an exclusive rename.
pub fn restore(archive: &Path, pin: &str, output_root: &Path) -> Result<Receipt> {
    let mut file = path_safety::open_regular_file_no_follow(archive)?;
    let root = directory(output_root)?;
    let staging = RestoreStage::new(&root)?;
    let receipt = decode(&mut file, pin, Some(staging.path()), root.clone())?;
    let verified = verify_published_recording(staging.path(), &EventContractRegistry::builtin()?)?;
    ensure!(
        verified.manifest_sha256 == pin,
        "restored manifest mismatch"
    );
    path_safety::sync_directory(staging.path())?;
    staging.publish(&receipt.path)?;
    path_safety::sync_directory(&root)?;
    Ok(receipt)
}

fn publish_directory(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        path_safety::rename_directory(source, destination)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (source, destination);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "exclusive recording restore is unavailable",
        ))
    }
}
