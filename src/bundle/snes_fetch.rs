//! Look up serviced SNES PRG opcode reads in a declared, linear cartridge image.
use std::collections::BTreeMap;
use std::io::BufReader;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::event::{read_bounded_line, EventEnvelope};
use super::publish::verify_published_recording;
use super::recording_manifest::{ExecutionOutcome, Integrity, MemberRole};
use crate::{event_contracts::EventContractRegistry, path_safety};

const CONTENT_READ: &str = "snes_content_read";
const EXEC_OPCODE: u64 = 2;

pub(super) struct Cartridge {
    pub image: Vec<u8>,
    pub sha256: String,
    pub prefix: usize,
}

pub(super) fn read_cartridge(
    media: &Path,
    copier_header: bool,
    content: &super::recording_manifest::ContentIdentity,
) -> Result<Cartridge> {
    let prefix = if copier_header { 512 } else { 0 };
    let image = path_safety::read_bounded_regular_file_no_follow(media, 0x1000000 + 512)?;
    ensure!(
        image.len() > prefix,
        "no cartridge data after the declared header"
    );
    let sha256 = hex::encode(Sha256::digest(&image));
    ensure!(
        content.sha256.as_deref() == Some(&sha256) && content.bytes == image.len() as u64,
        "recorded cartridge identity differs"
    );
    Ok(Cartridge {
        image,
        sha256,
        prefix,
    })
}

#[derive(Debug, Serialize)]
pub struct FetchLocation {
    pub prg_offset: u64,
    pub file_offset: u64,
    pub value: u8,
    pub occurrences: u64,
    pub first_sequence: u64,
    pub last_sequence: u64,
}

#[derive(Debug, Serialize)]
pub struct FetchLookup {
    pub manifest_sha256: String,
    pub media_sha256: String,
    pub declared_copier_header_bytes: usize,
    pub verified_prg_reads: u64,
    pub bus_address: u64,
    pub opcode_locations: Vec<FetchLocation>,
}

/// Look up a 65816 bus address after checking every recorded PRG read against
/// the same media bytes. An empty lookup makes no claim about execution in RAM.
pub fn lookup(
    bundle: &Path,
    manifest_sha256: &str,
    media: &Path,
    copier_header: bool,
    bus_address: u64,
) -> Result<FetchLookup> {
    ensure!(
        bus_address <= 0xffffff,
        "expected a 24-bit SNES bus address"
    );
    let mut locations = BTreeMap::new();
    let stream = visit_cartridge_events(
        bundle,
        manifest_sha256,
        media,
        copier_header,
        |event, read| {
            let Some(read) = read else { return Ok(()) };
            if read.operation == EXEC_OPCODE && read.bus_address == bus_address {
                let location = locations.entry(read.prg_offset).or_insert(FetchLocation {
                    prg_offset: read.prg_offset,
                    file_offset: read.file_offset,
                    value: read.value,
                    occurrences: 0,
                    first_sequence: event.sequence,
                    last_sequence: event.sequence,
                });
                location.last_sequence = event.sequence;
                location.occurrences += 1;
            }

            Ok(())
        },
    )?;
    Ok(FetchLookup {
        manifest_sha256: stream.manifest_sha256,
        media_sha256: stream.media_sha256,
        declared_copier_header_bytes: stream.header_bytes,
        verified_prg_reads: stream.reads,
        bus_address,
        opcode_locations: locations.into_values().collect(),
    })
}

pub(super) struct PrgRead {
    pub operation: u64,
    pub bus_address: u64,
    pub prg_offset: u64,
    pub file_offset: u64,
    pub value: u8,
}

pub(super) struct CartridgeStream {
    pub manifest_sha256: String,
    pub media_sha256: String,
    pub header_bytes: usize,
    pub reads: u64,
    pub event_order: Option<super::recording_manifest::EventOrder>,
}

pub(super) fn visit_cartridge_events(
    bundle: &Path,
    manifest_sha256: &str,
    media: &Path,
    copier_header: bool,
    mut visit: impl FnMut(&EventEnvelope, Option<PrgRead>) -> Result<()>,
) -> Result<CartridgeStream> {
    let verified = verify_published_recording(bundle, &EventContractRegistry::builtin()?)?;
    let m = &verified.manifest;
    ensure!(
        verified
            .manifest_sha256
            .eq_ignore_ascii_case(manifest_sha256),
        "manifest digest mismatch"
    );
    ensure!(
        m.runtime.system == "snes" && m.runtime.adapter_id == "mesen2-live",
        "expected a Mesen SNES recording"
    );
    ensure!(
        m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.terminal.integrity == Integrity::Complete
            && m.terminal
                .event_classes
                .iter()
                .any(|c| c.id == CONTENT_READ && c.armed && c.dropped == 0)
            && !m
                .request
                .event_filters
                .iter()
                .any(|f| f.event_class == CONTENT_READ)
            && m.request.warmup_frames == 0
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none(),
        "expected a complete interval with unfiltered SNES PRG reads"
    );
    let Cartridge {
        image,
        sha256: media_sha256,
        prefix,
    } = read_cartridge(media, copier_header, &m.runtime.content)?;
    let member = m
        .members
        .iter()
        .find(|m| m.role == MemberRole::Events)
        .context("missing event member")?;
    let mut reader = BufReader::new(path_safety::open_regular_member_no_follow(
        &verified.bundle_path,
        &member.path,
    )?);
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut sequence = 0;
    let mut verified_prg_reads = 0;
    while let Some((line, complete)) = read_bounded_line(
        &mut reader,
        sequence + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut hash,
    )? {
        ensure!(complete, "incomplete event during fetch lookup");
        let event: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            sequence == event.sequence,
            "event sequence changed during lookup"
        );
        sequence += 1;
        if event.class != CONTENT_READ {
            visit(&event, None)?;
            continue;
        }
        let field = |name: &str| {
            event.payload[name]
                .as_u64()
                .with_context(|| format!("missing {name} at event {}", event.sequence))
        };
        let prg_offset = field("content_offset")?;
        let file_offset = prg_offset
            .checked_add(prefix as u64)
            .context("PRG offset overflow")?;
        let value = u8::try_from(field("value")?)?;
        ensure!(
            usize::try_from(file_offset)
                .ok()
                .and_then(|offset| image.get(offset))
                == Some(&value),
            "recorded PRG read at event {} differs from media offset {file_offset:#x}",
            event.sequence
        );
        verified_prg_reads += 1;
        visit(
            &event,
            Some(PrgRead {
                operation: field("operation")?,
                bus_address: field("bus_address")?,
                prg_offset,
                file_offset,
                value,
            }),
        )?;
    }
    ensure!(
        bytes == member.bytes && hex::encode(hash.finalize()) == member.sha256,
        "event stream changed during fetch lookup"
    );
    Ok(CartridgeStream {
        manifest_sha256: verified.manifest_sha256,
        media_sha256,
        header_bytes: prefix,
        reads: verified_prg_reads,
        event_order: m.scope.event_order,
    })
}
