//! Carry the physical byte history through consecutive native frame halts.
use super::{check_snapshots, linear_cartridge, qualify, scan, Ledger, Query};
use crate::bundle::instruction_campaign::{read_row, Scope, WindowRef};
use crate::bundle::publish::{valid_hex_digest, verify_published_recording};
use crate::bundle::publish_members::Members;
use crate::bundle::publish_movie::validate_input_movie;
use crate::bundle::recording_manifest::{RecordingManifest, RecordingOrigin};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufReader, Read, Seek},
    path::Path,
};

pub fn lookup_campaign(
    index: &Path,
    rom: &Path,
    copier_header: bool,
    query: Query,
    expected_movie_sha256: Option<&str>,
) -> Result<Value> {
    Campaign {
        index,
        rom,
        copier_header,
        chain_sha256: None,
    }
    .lookup(query, expected_movie_sha256)
}

/// The original cartridge stays outside the evidence. A chain pin authenticates
/// the order and exact bytes of every manifest, independently of local paths.
#[derive(Clone, Copy)]
pub struct Campaign<'a> {
    /// Path to a JSONL campaign index or a zstd campaign archive.
    pub index: &'a Path,
    pub rom: &'a Path,
    pub copier_header: bool,
    pub chain_sha256: Option<&'a str>,
}

pub(super) trait Observer {
    fn frame(
        &mut self,
        _window: &Window,
        _frame: u64,
        _opening: super::Position,
        _fence: &Value,
        _buffers: super::pixels::FrameBuffers<'_>,
    ) -> Result<()> {
        Ok(())
    }
    fn window(&mut self, _window: &Window) -> Result<()> {
        Ok(())
    }
}

impl Observer for () {}

pub(super) fn extend_chain(previous: [u8; 32], manifest: &str) -> Result<[u8; 32]> {
    let mut bytes = [0u8; 32];
    hex::decode_to_slice(manifest, &mut bytes).context("invalid campaign manifest SHA-256")?;
    let mut digest = Sha256::new();
    digest.update(b"emucap-snes-ppu-lineage-campaign-v1\0");
    digest.update(previous);
    digest.update(bytes);
    Ok(digest.finalize().into())
}

/// A single window is held until its last observation has been verified.
pub(super) struct Window {
    pub manifest: RecordingManifest,
    pub manifest_sha256: String,
    pub source: Members,
}

impl Window {
    pub(super) fn published(
        path: &Path,
        pin: &str,
        registry: &EventContractRegistry,
    ) -> Result<Self> {
        let checked = verify_published_recording(path, registry)?;
        ensure!(checked.manifest_sha256 == pin, "manifest digest mismatch");
        qualify(&checked.manifest)?;
        Ok(Self {
            manifest: checked.manifest,
            manifest_sha256: checked.manifest_sha256,
            source: Members::Directory(checked.bundle_path),
        })
    }
}

enum Format {
    Index,
    Archive {
        chain: String,
        sha256: Option<String>,
    },
}

pub(super) struct Source<'a> {
    campaign: Campaign<'a>,
    file: File,
    format: Format,
}

impl Source<'_> {
    pub(super) fn replay(
        &mut self,
        query: Query,
        expected_movie_sha256: Option<&str>,
        observer: &mut dyn Observer,
    ) -> Result<Value> {
        if let Some(digest) = expected_movie_sha256 {
            ensure!(
                valid_hex_digest(digest, 32),
                "invalid SNES campaign SHA-256"
            );
        }
        self.file.rewind()?;
        match &mut self.format {
            Format::Index => {
                let mut input = BufReader::new(&self.file);
                let parent = self.campaign.index.parent().unwrap_or(Path::new("."));
                let scope: Scope = serde_json::from_slice(
                    &read_row(&mut input)?.context("empty lineage campaign")?,
                )?;
                self.campaign
                    .replay(scope, query, expected_movie_sha256, observer, |registry| {
                        let Some(row) = read_row(&mut input)? else {
                            return Ok(None);
                        };
                        let reference: WindowRef = serde_json::from_slice(&row)?;
                        Window::published(
                            &parent.join(reference.bundle_path),
                            &reference.manifest_sha256,
                            registry,
                        )
                        .map(Some)
                    })
            }
            Format::Archive { chain, sha256 } => {
                let (scope, mut reader) =
                    super::archive::Reader::open(&mut self.file, chain, None)?;
                let report = self.campaign.replay(
                    scope,
                    query,
                    expected_movie_sha256,
                    observer,
                    |registry| reader.window(registry),
                )?;
                // A retained reverse hit can require a second full pass. Bind
                // it to the same compressed bytes even without an external pin.
                *sha256 = Some(reader.finish(sha256.as_deref())?);
                Ok(report)
            }
        }
    }
}

impl<'a> Campaign<'a> {
    pub(super) fn open(self, archive_sha256: Option<&str>) -> Result<Source<'a>> {
        for digest in [self.chain_sha256, archive_sha256].into_iter().flatten() {
            ensure!(
                valid_hex_digest(digest, 32),
                "invalid SNES campaign SHA-256"
            );
        }
        let mut file = path_safety::open_regular_file_no_follow(self.index)?;
        let mut magic = [0; 4];
        file.read_exact(&mut magic)
            .context("truncated SNES campaign input")?;
        let format = if u32::from_le_bytes(magic) == zstd::zstd_safe::MAGICNUMBER {
            let chain = self
                .chain_sha256
                .context("a SNES campaign archive requires a trusted manifest chain SHA-256")?;
            Format::Archive {
                chain: chain.to_owned(),
                sha256: archive_sha256.map(str::to_owned),
            }
        } else {
            ensure!(
                archive_sha256.is_none(),
                "archive SHA-256 requires a compressed campaign"
            );
            Format::Index
        };
        Ok(Source {
            campaign: self,
            file,
            format,
        })
    }

    /// Replay a JSONL index or a packed campaign. Packed inputs require a chain pin.
    pub fn lookup(self, query: Query, expected_movie_sha256: Option<&str>) -> Result<Value> {
        self.lookup_checked(query, expected_movie_sha256, None)
    }

    /// Additionally bind a compressed input to the SHA-256 from its pack receipt.
    pub fn lookup_checked(
        self,
        query: Query,
        expected_movie_sha256: Option<&str>,
        archive_sha256: Option<&str>,
    ) -> Result<Value> {
        let mut source = self.open(archive_sha256)?;
        super::pixels::with_example(query, |request| {
            source.replay(request, expected_movie_sha256, &mut ())
        })
    }

    fn replay(
        self,
        scope: Scope,
        query: Query,
        expected_movie_sha256: Option<&str>,
        observer: &mut dyn Observer,
        mut next: impl FnMut(&EventContractRegistry) -> Result<Option<Window>>,
    ) -> Result<Value> {
        let Self {
            rom,
            copier_header,
            chain_sha256,
            ..
        } = self;
        ensure!(
            scope.f_start < scope.f_end,
            "lineage campaign interval is empty"
        );
        query.validate(scope.f_start, scope.f_end)?;
        let registry = EventContractRegistry::builtin()?;
        let mut window = next(&registry)?.context("lineage campaign has no recordings")?;
        let runtime = window.manifest.runtime.clone();
        let block = super::block(&window.manifest);
        let cart = linear_cartridge(&window, rom, copier_header)?;
        super::pixels::require_profile(&query, block, cart.image.len() - cart.prefix)?;
        let mut ledger = Ledger::new(&cart.image[cart.prefix..], query, block);
        let mut next_frame = scope.f_start;
        let mut next_origin = scope.origin;
        let mut opening = None;
        let mut previous = None;
        let mut native = Sha256::new();
        let mut chain = [0u8; 32];
        let mut windows = 0u64;
        let mut checked_snapshots = 0u64;
        let mut compared_bytes = 0u64;
        let mut movie = window
            .manifest
            .request
            .input_movie
            .as_ref()
            .map(|_| Sha256::new());
        let final_snapshots = loop {
            let m = &window.manifest;
            ensure!(
                super::block(&window.manifest) == block,
                "lineage observation profile changed"
            );
            ensure!(
                runtime == m.runtime,
                "lineage launch, build or cartridge changed"
            );
            ensure!(
                m.scope.origin == next_origin
                    && m.scope.f_start == next_frame
                    && m.scope.f_end <= scope.f_end,
                "lineage origin or frame seam differs"
            );
            let chunk = validate_input_movie(&window.source, &m.request)?;
            ensure!(
                chunk.is_some() == movie.is_some(),
                "lineage input movie coverage changed"
            );
            if let (Some(hasher), Some(chunk)) = (&mut movie, chunk) {
                // Each member starts at offset zero. Rebase dense, canonical frame
                // inputs before comparing independent window partitions.
                let base = next_frame - scope.f_start;
                for row in chunk.frames {
                    hasher.update(format!("{}:{}\n", base + row.frame, row.buttons.join(",")));
                }
            }
            let (first, last) = scan(
                &window,
                &mut ledger,
                previous,
                &mut native,
                cart.prefix,
                observer,
            )?;
            opening.get_or_insert(first);
            previous = Some(last);
            let snapshots = check_snapshots(&window, &mut ledger)?;
            checked_snapshots += snapshots.len() as u64;
            for snapshot in &snapshots {
                compared_bytes += snapshot["compared_bytes"]
                    .as_u64()
                    .context("invalid terminal comparison")?;
            }
            observer.window(&window)?;
            chain = extend_chain(chain, &window.manifest_sha256)?;
            windows += 1;
            next_frame = m.scope.f_end;
            next_origin = RecordingOrigin::NextFrameBoundary;
            drop(window);
            let Some(following) = next(&registry)? else {
                break snapshots;
            };
            ledger.compact();
            window = following;
        };
        ensure!(
            next_frame == scope.f_end,
            "lineage campaign ends before the requested boundary"
        );
        let chain = hex::encode(chain);
        ensure!(
            chain_sha256.is_none_or(|pin| pin == chain),
            "lineage campaign manifest chain differs"
        );
        let movie = movie.map(|hash| hex::encode(hash.finalize()));
        if let Some(expected) = expected_movie_sha256 {
            ensure!(
                movie.as_deref() == Some(expected),
                "lineage campaign input movie differs"
            );
        }
        let opening = opening.context("missing opening fence")?;
        let closing = previous.context("missing closing fence")?;
        let report = ledger.report(cart.prefix)?;
        Ok(json!({
            "format":"emucap-snes-ppu-lineage-campaign-1","windows":windows,
            "event_block":block,
            "origin":scope.origin,"f_start":scope.f_start,"f_end":scope.f_end,
            "launch_id":runtime.launch_id,"runtime_components_sha256":runtime.runtime_components_sha256,
            "media_sha256":cart.sha256,"declared_copier_header_bytes":cart.prefix,
            "manifest_chain_sha256":chain,"input_movie_sha256":movie,
            "opening":opening,"closing":closing,"native_rows_sha256":hex::encode(native.finalize()),
            "native_rows":closing.ordinal-opening.ordinal,"renderer_reads":closing.samples-opening.samples,
            "prior_snapshot_ppu":ledger.initial,
            "checked_snapshot_members":checked_snapshots,"compared_snapshot_bytes":compared_bytes,
            "terminal_snapshots":final_snapshots,"query":query,"result":report
        }))
    }
}
