//! Whole SNES campaigns use the private single-recording tar codec. Only
//! published members and the portable index are copied. Packing replays the
//! source, restoration replays the staged campaign before the exclusive rename.
use super::{
    campaign::{Observer, Window},
    Campaign, Query,
};
use crate::bundle::{
    instruction_campaign::Scope,
    publish::{valid_hex_digest, verify_recording_members, MANIFEST_MEMBER},
    publish_members::{Buffered, Members},
    recording_archive as codec,
    recording_manifest::RecordingManifest,
};
use crate::{event_contracts::EventContractRegistry, path_safety, private_fs};
use anyhow::{ensure, Context, Result};
use index::{Index, INDEX, MAX_INDEX_BYTES};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufReader, Read, Seek},
    path::{Path, PathBuf},
};

mod index;
const MAX_EXPANDED_BYTES: u64 = 64 * 1024 * 1024 * 1024;

struct Compressed<'a> {
    file: &'a mut File,
    digest: Sha256,
    bytes: u64,
}

impl Read for Compressed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.digest.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
}

struct Stats {
    archive_bytes: u64,
    archive_sha256: String,
    index_sha256: String,
    expanded_bytes: u64,
    files: u64,
}

fn reserve(size: u64, additional: u64) -> Result<u64> {
    size.checked_add(additional)
        .filter(|&n| n <= MAX_EXPANDED_BYTES)
        .context("expanded SNES campaign exceeds 64 GiB")
}

fn target(output: &Path) -> Result<(PathBuf, PathBuf)> {
    let parent = codec::directory(output.parent().context("missing output directory")?)?;
    let destination = parent.join(output.file_name().context("missing output name")?);
    codec::require_absent(&destination)?;
    Ok((parent, destination))
}

/// The same decoder drives the post-pack check, restoration and direct
/// replay. Paths in the portable index are never opened as local paths.
pub(super) struct Reader<'a> {
    input: zstd::Decoder<'static, BufReader<Compressed<'a>>>,
    pins: std::iter::Enumerate<std::vec::IntoIter<String>>,
    archive_bytes: u64,
    index_sha256: String,
    expanded_bytes: u64,
    files: u64,
}

struct Header {
    name: String,
    pin: String,
    manifest: RecordingManifest,
    raw: Vec<u8>,
}

impl<'a> Reader<'a> {
    pub(super) fn open(
        file: &'a mut File,
        chain: &str,
        staging: Option<&Path>,
    ) -> Result<(Scope, Self)> {
        let archive_bytes = file.metadata()?.len();
        let mut input = codec::decoder(Compressed {
            file,
            digest: Sha256::new(),
            bytes: 0,
        })?;
        let raw = codec::metadata(&mut input, INDEX, MAX_INDEX_BYTES)?;
        let index = index::read(&mut raw.as_slice(), chain, |_| Ok(()))?;
        ensure!(
            raw == index.bytes,
            "noncanonical SNES campaign archive index"
        );
        if let Some(root) = staging {
            private_fs::write_private_file(&root.join(INDEX), &raw)?;
        }
        Ok((
            index.scope,
            Self {
                input,
                pins: index.pins.into_iter().enumerate(),
                archive_bytes,
                index_sha256: hex::encode(Sha256::digest(&raw)),
                expanded_bytes: raw.len() as u64,
                files: 1,
            },
        ))
    }

    fn header(&mut self) -> Result<Option<Header>> {
        let Some((i, pin)) = self.pins.next() else {
            return Ok(None);
        };
        let name = index::directory(i);
        let (manifest, raw) = codec::read_manifest(&mut self.input, &format!("{name}/"), &pin)?;
        self.expanded_bytes = reserve(self.expanded_bytes, raw.len() as u64)?;
        for member in &manifest.members {
            self.expanded_bytes = reserve(self.expanded_bytes, member.bytes)?;
        }
        self.files += 1 + manifest.members.len() as u64;
        Ok(Some(Header {
            name,
            pin,
            manifest,
            raw,
        }))
    }

    fn members(&mut self, header: &Header, target: codec::Destination<'_>) -> Result<()> {
        codec::read_members(
            &mut self.input,
            &format!("{}/", header.name),
            &header.manifest,
            target,
        )?;
        Ok(())
    }

    pub(super) fn window(&mut self, registry: &EventContractRegistry) -> Result<Option<Window>> {
        let Some(header) = self.header()? else {
            return Ok(None);
        };
        // Qualify the event classes before reserving any member buffers.
        // Other recording profiles can have much larger per-window limits.
        super::qualify(&header.manifest)?;
        let mut files = Buffered::new();
        self.members(&header, codec::Destination::Buffer(&mut files))?;
        let source = Members::Buffered(files);
        verify_recording_members(&source, &header.manifest, registry)?;
        Ok(Some(Window {
            manifest: header.manifest,
            manifest_sha256: header.pin,
            source,
        }))
    }

    fn complete(self) -> Result<Stats> {
        ensure!(self.pins.len() == 0, "incomplete SNES campaign archive");
        let compressed = codec::finish(self.input)?;
        ensure!(
            compressed.bytes == self.archive_bytes,
            "campaign archive size changed"
        );
        Ok(Stats {
            archive_bytes: self.archive_bytes,
            archive_sha256: hex::encode(compressed.digest.finalize()),
            index_sha256: self.index_sha256,
            expanded_bytes: self.expanded_bytes,
            files: self.files,
        })
    }

    pub(super) fn finish(self, expected: Option<&str>) -> Result<String> {
        let digest = self.complete()?.archive_sha256;
        ensure!(
            expected.is_none_or(|pin| pin == digest),
            "campaign archive digest mismatch"
        );
        Ok(digest)
    }
}

fn decode(file: &mut File, chain: &str, staging: Option<&Path>) -> Result<Stats> {
    let (_, mut reader) = Reader::open(file, chain, staging)?;
    while let Some(header) = reader.header()? {
        let path = staging.map(|root| root.join(&header.name));
        let target = if let Some(path) = &path {
            private_fs::create_private_dir(path)?;
            private_fs::write_private_file(&path.join(MANIFEST_MEMBER), &header.raw)?;
            codec::Destination::Directory(path)
        } else {
            codec::Destination::Check
        };
        reader.members(&header, target)?;
        if let Some(path) = &path {
            path_safety::sync_directory(path)?;
        }
    }
    reader.complete()
}

struct Packer<'a, 'b> {
    archive: codec::Writer<'a>,
    index: &'b Index,
    windows: usize,
    expanded_bytes: u64,
    root: &'b Path,
}

impl Observer for Packer<'_, '_> {
    fn window(&mut self, window: &Window) -> Result<()> {
        ensure!(
            self.index.pins.get(self.windows) == Some(&window.manifest_sha256),
            "campaign manifest changed while packing"
        );
        let source = window
            .source
            .directory()
            .context("expected an unpacked source window")?;
        ensure!(
            !self.root.starts_with(fs::canonicalize(source)?),
            "archive would modify a source recording"
        );
        let prefix = format!("{}/", index::directory(self.windows));
        let size = path_safety::open_regular_member_no_follow(source, MANIFEST_MEMBER)?
            .metadata()?
            .len();
        self.expanded_bytes = reserve(self.expanded_bytes, size)?;
        for member in &window.manifest.members {
            self.expanded_bytes = reserve(self.expanded_bytes, member.bytes)?;
        }
        codec::append_recording(
            &mut self.archive,
            &prefix,
            source,
            &window.manifest,
            &window.manifest_sha256,
        )?;
        self.windows += 1;
        Ok(())
    }
}

fn receipt(stats: Stats, report: &Value, path: &Path) -> Value {
    json!({
        "format":"emucap-snes-ppu-campaign-archive-1",
        "path":path,"archive_bytes":stats.archive_bytes,"archive_sha256":stats.archive_sha256,
        "index_sha256":stats.index_sha256,"expanded_bytes":stats.expanded_bytes,"files":stats.files,
        "origin":report["origin"],"f_start":report["f_start"],"f_end":report["f_end"],
        "event_block":report["event_block"],"windows":report["windows"],
        "manifest_chain_sha256":report["manifest_chain_sha256"],
        "media_sha256":report["media_sha256"],"input_movie_sha256":report["input_movie_sha256"],
        "native_rows_sha256":report["native_rows_sha256"],
        "output_stream_sha256":report["result"]["pixels"]["output_stream_sha256"]
    })
}

/// Stream a complete verified campaign to a new archive, then independently
/// decode its exact index, manifests and members before publication.
pub fn pack_campaign(
    index_path: &Path,
    chain: &str,
    rom: &Path,
    copier_header: bool,
    output: &Path,
) -> Result<Value> {
    ensure!(valid_hex_digest(chain, 32), "invalid SNES campaign SHA-256");
    let (root, destination) = target(output)?;
    let parent = index_path.parent().unwrap_or(Path::new("."));
    let source = path_safety::open_regular_file_no_follow(index_path)?;
    let index = index::read(&mut BufReader::new(source), chain, |path| {
        ensure!(
            !root.starts_with(fs::canonicalize(parent.join(path))?),
            "archive would modify a source recording"
        );
        Ok(())
    })?;
    let mut temp = tempfile::NamedTempFile::new_in(&root)?;
    private_fs::privatize_file(temp.path())?;
    let (report, expanded_bytes) = {
        let mut archive = codec::writer(temp.as_file_mut())?;
        let size = index.bytes.len() as u64;
        archive.append(&codec::header(INDEX, size)?, index.bytes.as_slice())?;
        let mut packer = Packer {
            archive,
            index: &index,
            windows: 0,
            expanded_bytes: size,
            root: &root,
        };
        let campaign = Campaign {
            index: index_path,
            rom,
            copier_header,
            chain_sha256: Some(chain),
        };
        let report = campaign.open(None)?.replay(
            Query {
                examples: 0,
                ..Query::default()
            },
            None,
            &mut packer,
        )?;
        ensure!(
            packer.windows == index.pins.len()
                && report["origin"] == json!(index.scope.origin)
                && report["f_start"] == index.scope.f_start
                && report["f_end"] == index.scope.f_end,
            "campaign index changed while packing"
        );
        packer.archive.into_inner()?.finish()?.sync_all()?;
        (report, packer.expanded_bytes)
    };
    temp.as_file_mut().rewind()?;
    let stats = decode(temp.as_file_mut(), chain, None)?;
    ensure!(
        stats.expanded_bytes == expanded_bytes
            && stats.index_sha256 == hex::encode(Sha256::digest(index.bytes)),
        "campaign archive differs from the verified input"
    );
    let result = receipt(stats, &report, &destination);
    temp.persist_noclobber(&destination).map_err(|e| e.error)?;
    path_safety::sync_directory(&root)?;
    Ok(result)
}

/// Verify all members in a new private directory. A campaign with a bad
/// seam, wrong cartridge or failed terminal check never becomes visible there.
pub fn restore_campaign(
    archive: &Path,
    chain: &str,
    rom: &Path,
    copier_header: bool,
    output: &Path,
    archive_sha256: Option<&str>,
) -> Result<Value> {
    ensure!(
        valid_hex_digest(chain, 32) && archive_sha256.is_none_or(|s| valid_hex_digest(s, 32)),
        "invalid SNES campaign SHA-256"
    );
    let mut file = path_safety::open_regular_file_no_follow(archive)?;
    let (root, destination) = target(output)?;
    let staging = tempfile::Builder::new()
        .prefix(".restore-campaign-")
        .tempdir_in(&root)?;
    private_fs::privatize_dir(staging.path())?;
    let stats = decode(&mut file, chain, Some(staging.path()))?;
    ensure!(
        archive_sha256.is_none_or(|digest| digest == stats.archive_sha256),
        "campaign archive digest mismatch"
    );
    let index = staging.path().join(INDEX);
    let campaign = Campaign {
        index: &index,
        rom,
        copier_header,
        chain_sha256: Some(chain),
    };
    let report = campaign.lookup(
        Query {
            examples: 0,
            ..Query::default()
        },
        None,
    )?;
    let result = receipt(stats, &report, &destination);
    path_safety::sync_directory(staging.path())?;
    codec::publish_directory(staging.path(), &destination)?;
    let _ = staging.keep();
    path_safety::sync_directory(&root)?;
    Ok(result)
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
