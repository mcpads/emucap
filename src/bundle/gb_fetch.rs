//! Identify physical raw cartridge bytes actually fetched by Mesen's SM83.
use super::event::{read_bounded_line, EventEnvelope};
use super::instruction_trace::{verify_checked_window, ProducerCoverage};
use super::publish::verify_published_recording;
use super::recording_manifest::{MemberRole, RecordingOrigin};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::BufReader, path::Path};

const CLASS: &str = "gb_cartridge_fetch";
const FETCH_FENCE: &str = "gb_cartridge_fetch_fence";
const CPU: &str = "gb_sm83_dispatch";
const FENCE: &str = "mesen_instruction_counter_fence";
const BANK: u64 = 0x4000;

#[derive(Serialize)]
pub struct Location {
    pub file_offset: u64,
    pub bank: u64,
    pub operand: bool,
    pub value: u8,
    pub occurrences: u64,
    pub first_sequence: u64,
    pub last_sequence: u64,
}
#[derive(Serialize)]
pub struct Receipt {
    pub manifest_sha256: String,
    pub media_sha256: String,
    pub media_bytes: u64,
    pub clock_epoch: u64,
    pub instruction_records: u64,
    pub verified_opcode_fetches: u64,
    pub verified_operand_fetches: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_fetch_sha256: Option<String>,
    pub serviced_bus_address: u64,
    pub locations: Vec<Location>,
}

pub fn lookup(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    ensure!(
        address < 2 * BANK,
        "expected a cartridge bus address in 0000–7fff"
    );
    visit(bundle, digest, media, Some(address), |_| Ok(()))
}

pub(super) fn visit(
    bundle: &Path,
    digest: &str,
    media: &Path,
    address: Option<u64>,
    mut consume: impl FnMut(&EventEnvelope) -> Result<()>,
) -> Result<Receipt> {
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    let required = ["frame_boundary", "frame_completed", CLASS, CPU, FENCE];
    let sealed = m.request.event_classes.iter().any(|e| e.id == FETCH_FENCE);
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest)
            && matches!(m.runtime.system.as_str(), "gb" | "gbc")
            && m.runtime.adapter_id == "mesen2-live"
            && m.scope.origin == RecordingOrigin::NextFrameBoundary
            && m.request.warmup_frames == 0
            && m.request.event_arming.is_empty()
            && m.request.event_filters.is_empty()
            && m.request.event_classes.len() == required.len() + usize::from(sealed)
            && required
                .iter()
                .all(|id| m.request.event_classes.iter().any(|c| &c.id == id))
            && m.terminal.event_classes.iter().any(|c| c.id == CLASS
                && c.armed
                && c.dropped == 0
                && c.armed_interval
                    .as_ref()
                    .is_none_or(|v| v.f_start == m.scope.f_start && v.f_end == m.scope.f_end)),
        "expected an unfiltered complete Mesen GB/GBC raw cartridge fetch window"
    );
    if address.is_none() {
        ensure!(
            sealed
                && m.scope.event_order
                    == Some(super::recording_manifest::EventOrder::GuestEmission),
            "typed SM83 decode requires guest-ordered native cartridge fetch fences"
        );
    }
    let image = path_safety::read_bounded_regular_file_no_follow(media, 8 * 1024 * 1024)?;
    let sha = hex::encode(Sha256::digest(&image));
    let size = image.len() as u64;
    ensure!(
        size >= 2 * BANK
            && size.is_multiple_of(BANK)
            && m.runtime.content.bytes == size
            && m.runtime.content.sha256.as_deref() == Some(&sha),
        "raw cartridge bytes or SHA-256 differ"
    );
    let member = m
        .members
        .iter()
        .find(|m| m.role == MemberRole::Events)
        .context("missing event member")?;
    let mut reader = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let mut hash = Sha256::new();
    let (mut bytes, mut seq) = (0, 0);
    let (mut epoch, mut next, mut last_tick) = (None, None, None);
    let (mut opcodes, mut operands) = (0, 0);
    let mut locations = BTreeMap::new();
    let mut native_hash = Sha256::new();
    let mut opened = false;
    let mut native_fetch_sha256 = None;
    let mut closing_cpu_seq = None;
    while let Some((line, complete)) = read_bounded_line(
        &mut reader,
        seq + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            complete && e.sequence == seq,
            "invalid event sequence during GB lookup"
        );
        seq += 1;
        let field = |key: &str| {
            e.payload[key]
                .as_u64()
                .with_context(|| format!("missing {key} at event {}", e.sequence))
        };
        let prior_tick = last_tick;
        if matches!(e.class.as_str(), FENCE | CPU | CLASS | FETCH_FENCE) {
            ensure!(
                last_tick.is_none_or(|t| t <= e.clock.tick),
                "GB CPU/fetch clocks regressed"
            );
            last_tick = Some(e.clock.tick);
        }
        if e.class == FETCH_FENCE {
            let closing = e.payload["closing"]
                .as_bool()
                .context("missing fetch fence phase")?;
            ensure!(
                sealed
                    && next == Some(field("cpu_boundary_count")?)
                    && epoch == Some(field("epoch")?)
                    && field("opcodes")? == opcodes
                    && field("operands")? == operands,
                "native GB fetch counts or CPU endpoint differ"
            );
            let hash = hex::encode(native_hash.clone().finalize());
            ensure!(
                e.payload["native_fetch_sha256"].as_str() == Some(&hash),
                "native GB serviced fetch stream SHA-256 differs"
            );
            if closing {
                ensure!(
                    opened
                        && native_fetch_sha256.is_none()
                        && e.frame.checked_add(1) == Some(m.scope.f_end),
                    "unexpected closing GB fetch fence"
                );
                native_fetch_sha256 = Some(hash);
                closing_cpu_seq = e.sequence.checked_add(1);
            } else {
                ensure!(
                    !opened
                        && e.sequence == 2
                        && e.frame == m.scope.f_start
                        && prior_tick == Some(e.clock.tick),
                    "unexpected opening GB fetch fence"
                );
                opened = true;
            }
        } else if e.class == FENCE {
            if sealed && epoch.is_some() {
                ensure!(
                    closing_cpu_seq == Some(e.sequence) && prior_tick == Some(e.clock.tick),
                    "GB fetch and CPU closing fences must coincide"
                );
            }
            let stamp = field("epoch")?;
            let n = field("native_count")?;
            ensure!(
                n == next.unwrap_or(n) && epoch.is_none_or(|old| old == stamp),
                "GB native fence changed"
            );
            epoch = Some(stamp);
            next = Some(n);
        } else if e.class == CPU {
            next = Some(
                next.context("missing GB opening CPU fence")?
                    .checked_add(1)
                    .context("GB counter overflow")?,
            );
        } else if e.class == CLASS {
            let offset = field("content_offset")?;
            let bus = field("bus_address")?;
            let value = u8::try_from(field("value")?)?;
            let operand = e.payload["operand"]
                .as_bool()
                .context("missing fetch kind")?;
            ensure!(
                epoch == Some(field("epoch")?)
                    && next == Some(field("cpu_boundary_count")?)
                    && offset % BANK == bus % BANK
                    && image.get(usize::try_from(offset)?) == Some(&value),
                "GB fetch at event {} differs from native CPU position or raw image offset {offset:#x}", e.sequence
            );
            if sealed {
                ensure!(
                    opened && native_fetch_sha256.is_none(),
                    "GB fetch outside its native fences"
                );
                native_hash.update(e.clock.tick.to_le_bytes());
                native_hash.update(u16::try_from(bus)?.to_le_bytes());
                native_hash.update(u32::try_from(offset)?.to_le_bytes());
                native_hash.update([value, u8::from(operand)]);
            }
            if operand {
                operands += 1
            } else {
                opcodes += 1
            }
            if Some(bus) == address {
                let location = locations.entry((offset, operand)).or_insert(Location {
                    file_offset: offset,
                    bank: offset / BANK,
                    operand,
                    value,
                    occurrences: 0,
                    first_sequence: e.sequence,
                    last_sequence: e.sequence,
                });
                location.last_sequence = e.sequence;
                location.occurrences += 1;
            }
        }
        consume(&e)?;
    }
    ensure!(
        bytes == member.bytes && hex::encode(hash.finalize()) == member.sha256,
        "event member changed during GB lookup"
    );
    ensure!(
        !sealed || native_fetch_sha256.is_some(),
        "missing native cartridge fetch fences"
    );
    let verified = verify_checked_window(checked, digest, &registry, None)?.receipt;
    let ProducerCoverage::NativeOrdinals { clock_epoch, .. } = verified.producer_coverage else {
        anyhow::bail!("missing fenced GB dispatch coverage")
    };
    ensure!(Some(clock_epoch) == epoch, "GB fetch epoch differs");
    Ok(Receipt {
        manifest_sha256: verified.manifest_sha256,
        media_sha256: sha,
        media_bytes: size,
        clock_epoch,
        instruction_records: verified.instruction_records,
        verified_opcode_fetches: opcodes,
        verified_operand_fetches: operands,
        native_fetch_sha256,
        serviced_bus_address: address.unwrap_or_default(),
        locations: locations.into_values().collect(),
    })
}
