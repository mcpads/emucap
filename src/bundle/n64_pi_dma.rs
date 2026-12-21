//! Compare bounded PI copy samples and subsequent executed words without asserting memory lineage.
use super::event::{read_bounded_line, EventEnvelope};
use super::instruction_trace::{number, verify_checked_window};
use super::publish::verify_published_recording;
use super::recording_manifest::{MemberRole, RecordingOrigin};
use crate::{
    event_contracts::EventContractRegistry,
    n64_cartridge::{ByteOrder, MAX_CART_BYTES},
    path_safety,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{io::BufReader, path::Path};

const COPY: &str = "n64_pi_rom_dma";
const FENCE: &str = "n64_pi_rom_dma_fence";
const CPU: &str = "n64_r4300_instruction";
const CPU_FENCE: &str = "n64_r4300_instruction_fence";
#[derive(Serialize)]
struct Fetch {
    ordinal: u64,
    pc: u64,
    opcode: u32,
    tick: u64,
}
#[derive(Serialize)]
struct WordComparison {
    sequence: u64,
    frame: u64,
    next_dispatch_ordinal: u64,
    committed_tick: u64,
    cart_address: u64,
    rom_offset: u64,
    rdram_address: u64,
    length: u64,
    backed_length: u64,
    file_byte_offsets: [usize; 4],
    copied_word: u32,
    equal_fetches: u64,
    different_fetches: u64,
    first_fetch: Option<Fetch>,
    first_different_fetch: Option<Fetch>,
}
#[derive(Serialize)]
pub struct Receipt {
    format: &'static str,
    manifest_sha256: String,
    media_sha256: String,
    byte_order: ByteOrder,
    physical_address: u64,
    clock_epoch: u64,
    f_start: u64,
    f_end: u64,
    opening_count: u64,
    closing_count: u64,
    instruction_records: u64,
    verified_prefix_bytes: u64,
    fetches_without_in_window_sample: u64,
    copies_covering_word: Vec<WordComparison>,
}

pub fn lookup(bundle: &Path, digest: &str, rom: &Path, address: u64) -> Result<Receipt> {
    ensure!(
        address < 0x800000 && address.is_multiple_of(4),
        "expected aligned physical RDRAM word"
    );
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    let classes = [
        "frame_boundary",
        "frame_completed",
        CPU,
        CPU_FENCE,
        COPY,
        FENCE,
    ];
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest)
            && m.runtime.system == "n64"
            && m.runtime.adapter_id == "mupen64plus-native"
            && m.scope.origin == RecordingOrigin::NextFrameBoundary
            && m.request.event_filters.is_empty()
            && m.request.event_classes.len() == classes.len()
            && classes
                .iter()
                .all(|id| m.request.event_classes.iter().any(|c| c.id == *id)),
        "expected a bounded R4300 and PI ROM DMA archive"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(rom, MAX_CART_BYTES)?;
    let order = ByteOrder::from_image(&image)?;
    let media_sha256 = hex::encode(Sha256::digest(&image));
    ensure!(
        m.runtime.content.sha256.as_deref() == Some(&media_sha256)
            && m.runtime.content.bytes == image.len() as u64,
        "ROM_OPEN cartridge identity differs"
    );
    let member = m
        .members
        .iter()
        .find(|e| e.role == MemberRole::Events)
        .context("missing PI DMA event member")?;
    let mut reader = BufReader::new(path_safety::open_regular_member_no_follow(
        bundle,
        &member.path,
    )?);
    let (mut hash, mut bytes, mut seq) = (Sha256::new(), 0, 0);
    let (mut first_count, mut next, mut epoch) = (None, None, None);
    let (mut dma_count, mut last_tick, mut active_frame, mut phase) = (0, None, None, 0);
    let (mut copies, mut current): (Vec<WordComparison>, Option<usize>) = (vec![], None);
    let (mut without, mut verified_bytes) = (0, 0);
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
            complete && seq == e.sequence,
            "PI DMA transport seam differs"
        );
        seq += 1;
        let field = |k: &str| number(&e, k);
        if e.class == "frame_boundary" {
            ensure!(
                active_frame.replace(e.frame).is_none(),
                "unclosed PI DMA frame"
            );
            phase = 0;
            continue;
        }
        ensure!(active_frame == Some(e.frame), "event outside PI DMA frame");
        match e.class.as_str() {
            CPU_FENCE => {
                let ep = field("epoch")?;
                let n = field("ordinal")?;
                if e.payload["closing"] == false {
                    ensure!(epoch.replace(ep).is_none(), "duplicate R4300 opening");
                    next = Some(n);
                } else {
                    ensure!(
                        epoch == Some(ep) && next == Some(n) && phase == 2,
                        "invalid R4300 close"
                    );
                }
            }
            FENCE | COPY => {
                let n = field("sequence")?;
                let ordinal = field("next_dispatch_ordinal")?;
                ensure!(
                    Some(field("epoch")?) == epoch
                        && Some(ordinal) == next
                        && last_tick.is_none_or(|v| v <= e.clock.tick),
                    "PI DMA outside native dispatch order"
                );
                if e.class == FENCE {
                    if e.payload["closing"] == false {
                        ensure!(
                            phase == 0
                                && (first_count.is_none()
                                    || (dma_count == n && last_tick == Some(e.clock.tick))),
                            "PI DMA opening seam differs"
                        );
                        first_count.get_or_insert(n);
                        dma_count = n;
                        phase = 1;
                    } else {
                        ensure!(phase == 1 && dma_count == n, "PI DMA closing count differs");
                        phase = 2;
                    }
                } else {
                    ensure!(
                        phase == 1 && dma_count.checked_add(1) == Some(n),
                        "missing native PI DMA transfer"
                    );
                    dma_count = n;
                    let (bus, offset, start, length, backed) = (
                        field("cart_address")?,
                        field("rom_offset")?,
                        field("rdram_address")?,
                        field("length")?,
                        field("backed_length")?,
                    );
                    ensure!(
                        (0x1000_0000..=u64::from(u32::MAX)).contains(&bus)
                            && bus.is_multiple_of(2)
                            && offset == (bus & 0x03ff_ffff)
                            && start <= 0xff_fffe
                            && start.is_multiple_of(2)
                            && length <= 0x0100_0000
                            && backed == length.min((image.len() as u64).saturating_sub(offset)),
                        "invalid PI copy bounds"
                    );
                    let supplied = hex::decode(
                        e.payload["rom_prefix"]
                            .as_str()
                            .context("PI DMA ROM sample absent")?,
                    )?;
                    let destination = hex::decode(
                        e.payload["rdram_prefix"]
                            .as_str()
                            .context("PI DMA RDRAM sample absent")?,
                    )?;
                    ensure!(
                        supplied.len() as u64 == backed.min(64) && supplied == destination,
                        "PI DMA sampled source or destination bytes differ"
                    );
                    for (i, b) in supplied.iter().enumerate() {
                        ensure!(
                            image.get(order.file_offset(offset as usize + i)) == Some(b),
                            "PI DMA source differs from raw cartridge"
                        );
                    }
                    verified_bytes += supplied.len() as u64;
                    if length > 0 && start < address + 4 && start + length > address {
                        current = None;
                        if start <= address && address + 4 <= start + supplied.len() as u64 {
                            let i = (address - start) as usize;
                            let copied_word = u32::from_be_bytes(supplied[i..i + 4].try_into()?);
                            current = Some(copies.len());
                            copies.push(WordComparison {
                                sequence: n,
                                frame: e.frame,
                                next_dispatch_ordinal: ordinal,
                                committed_tick: e.clock.tick,
                                cart_address: bus,
                                rom_offset: offset,
                                rdram_address: start,
                                length,
                                backed_length: backed,
                                file_byte_offsets: [0, 1, 2, 3]
                                    .map(|j| order.file_offset(offset as usize + i + j)),
                                copied_word,
                                equal_fetches: 0,
                                different_fetches: 0,
                                first_fetch: None,
                                first_different_fetch: None,
                            });
                        }
                    }
                }
                last_tick = Some(e.clock.tick);
            }
            CPU => {
                let n = field("ordinal")?;
                ensure!(
                    phase == 1 && next == Some(n) && Some(field("epoch")?) == epoch,
                    "R4300 outside PI DMA fences"
                );
                next = Some(n.checked_add(1).context("R4300 ordinal overflow")?);
                if field("physical_address")? == address {
                    if let Some(idx) = current {
                        let row = &mut copies[idx];
                        let opcode = u32::try_from(field("opcode")?)?;
                        let pc = field("pc")?;
                        let observed = || Fetch {
                            ordinal: n,
                            pc,
                            opcode,
                            tick: e.clock.tick,
                        };
                        row.first_fetch.get_or_insert_with(observed);
                        if opcode == row.copied_word {
                            row.equal_fetches += 1;
                        } else {
                            row.different_fetches += 1;
                            row.first_different_fetch.get_or_insert_with(observed);
                        }
                    } else {
                        without += 1;
                    }
                }
            }
            "frame_completed" => {
                ensure!(phase == 2, "PI DMA fences missing");
                active_frame = None;
            }
            _ => anyhow::bail!("unexpected PI DMA class"),
        }
    }
    ensure!(
        active_frame.is_none()
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "PI DMA events changed"
    );
    let trace = verify_checked_window(checked, digest, &registry, None)?.receipt;
    ensure!(
        trace.producer_coverage.verified(),
        "native R4300 fences required"
    );
    Ok(Receipt {
        format: "emucap-n64-pi-dma-fetch-1",
        manifest_sha256: digest.to_owned(),
        media_sha256,
        byte_order: order,
        physical_address: address,
        clock_epoch: epoch.context("missing CPU epoch")?,
        f_start: trace.f_start,
        f_end: trace.f_end,
        opening_count: first_count.context("missing PI DMA fence")?,
        closing_count: dma_count,
        instruction_records: trace.instruction_records,
        verified_prefix_bytes: verified_bytes,
        fetches_without_in_window_sample: without,
        copies_covering_word: copies,
    })
}
