//! Verify one native SNES interval, resolving data dependencies in guest order.
//! A renderer read need not contribute to the final composited pixel.
use super::event::{read_bounded_line, EventEnvelope};
use super::recording_manifest::{
    EventOrder, ExecutionOutcome, FinalExecutionState, Integrity, MemberRole, OperationOutcome,
    RecordingManifest, RecordingOrigin,
};
use super::snes_fetch::{read_cartridge, Cartridge};
use crate::event_contracts::EventContractRegistry;
use anyhow::{bail, ensure, Context, Result};
use campaign::Window;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::BufReader, path::Path};

mod alu;
mod archive;
mod campaign;
mod compare;
mod initial;
mod ledger;
mod pixels;
mod power;
mod report;
mod row;
mod sram;
pub use archive::{pack_campaign, restore_campaign};
pub use campaign::{lookup_campaign, Campaign};
pub use compare::{compare_campaigns, compare_campaigns_checked};
pub use ledger::Gap;
use ledger::{Ledger, Row};
pub use pixels::{PixelPoint, PixelRequests, PrgOffsets};
pub use report::{Query, Reader};

const BLOCK: &str = "snes_ppu_lineage_block";
const CPU_BLOCK: &str = "snes_ppu_lineage_cpu_block";
const STACK_BLOCK: &str = "snes_ppu_lineage_stack_block";
const INDEX_BLOCK: &str = "snes_ppu_lineage_index_block";
const IMMEDIATE_BLOCK: &str = "snes_ppu_lineage_immediate_block";
const FIELD_BLOCK: &str = "snes_ppu_lineage_field_block";
const FIELD_FENCE: &str = "snes_ppu_lineage_field_fence";
const FIELD_OUTPUT: &str = "snes_ppu_field_output_block";
const DISPLAY_BLOCK: &str = "snes_ppu_lineage_display_block";
const DISPLAY_FENCE: &str = "snes_ppu_lineage_display_fence";
const DISPLAY_OUTPUT: &str = "snes_ppu_display_output_block";
const PIXEL_BLOCK: &str = "snes_ppu_lineage_pixel_block";
const PIXEL_FENCE: &str = "snes_ppu_lineage_pixel_fence";
const OUTPUT_BLOCK: &str = "snes_ppu_output_block";
const POWER_BLOCK: &str = "snes_ppu_lineage_power_block";
const POWER_FENCE: &str = "snes_ppu_lineage_power_fence";
const INDEXED_ALU_BLOCK: &str = "snes_ppu_lineage_indexed_alu_block";
const ALU_BLOCK: &str = "snes_ppu_lineage_alu_block";
const ALU_FENCE: &str = "snes_ppu_lineage_alu_fence";
const SRAM_BLOCK: &str = "snes_ppu_lineage_sram_block";
const SRAM_FENCE: &str = "snes_ppu_lineage_sram_fence";
const FENCE: &str = "snes_ppu_lineage_fence";
const CLOCK: &str = "mesen.snes_ppu_lineage";
const WIDTH: usize = 32;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
struct Position {
    ordinal: u32,
    cpu: u64,
    writes: u64,
    commits: u64,
    samples: u64,
    master: u64,
    epoch: u64,
    host_write_generation: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    sram_reads: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sram_writes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alu_begins: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alu_ends: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alu_reads: Option<u64>,
}

fn block(manifest: &RecordingManifest) -> &'static str {
    let classes = &manifest.request.event_classes;
    [
        FIELD_BLOCK,
        DISPLAY_BLOCK,
        PIXEL_BLOCK,
        POWER_BLOCK,
        INDEXED_ALU_BLOCK,
        ALU_BLOCK,
        SRAM_BLOCK,
        IMMEDIATE_BLOCK,
        INDEX_BLOCK,
        STACK_BLOCK,
        CPU_BLOCK,
    ]
    .into_iter()
    .find(|name| classes.iter().any(|c| c.id == *name))
    .unwrap_or(BLOCK)
}

fn output(block: &str) -> Option<&'static str> {
    match block {
        FIELD_BLOCK => Some(FIELD_OUTPUT),
        DISPLAY_BLOCK => Some(DISPLAY_OUTPUT),
        PIXEL_BLOCK => Some(OUTPUT_BLOCK),
        _ => None,
    }
}

fn observes_power(block: &str) -> bool {
    block == POWER_BLOCK || output(block).is_some()
}

fn observes_indexed_alu(block: &str) -> bool {
    block == INDEXED_ALU_BLOCK || observes_power(block)
}

fn observes_alu(block: &str) -> bool {
    block == ALU_BLOCK || observes_indexed_alu(block)
}

fn fence(block: &str) -> &'static str {
    if block == FIELD_BLOCK {
        FIELD_FENCE
    } else if block == DISPLAY_BLOCK {
        DISPLAY_FENCE
    } else if block == PIXEL_BLOCK {
        PIXEL_FENCE
    } else if block == POWER_BLOCK {
        POWER_FENCE
    } else if observes_alu(block) {
        ALU_FENCE
    } else if block == SRAM_BLOCK {
        SRAM_FENCE
    } else {
        FENCE
    }
}

fn qualify(m: &RecordingManifest) -> Result<()> {
    let r = &m.request;
    let profile = block(m);
    if observes_power(profile) {
        power::qualify(&m.runtime, m.scope.origin, m.scope.f_start)?;
    }
    ensure!(
        m.runtime.system == "snes"
            && m.runtime.adapter_id == "mesen2-live"
            && m.runtime.runtime_components_sha256.is_some()
            && m.scope.event_order == Some(EventOrder::GuestEmission)
            && matches!(
                m.scope.origin,
                RecordingOrigin::NextFrameBoundary | RecordingOrigin::ResetRelease
            )
            && r.frames > 0
            && m.scope.f_start.checked_add(r.frames) == Some(m.scope.f_end)
            && r.warmup_frames == 0
            && r.poll_replay.is_none()
            && r.initial_state.is_none()
            && r.initial_snapshots.is_empty()
            && r.save_start.is_none()
            && r.event_arming.is_empty()
            && r.event_filters.is_empty()
            && r.start_on.is_none()
            && r.stop_on.is_none()
            && r.event_classes.len() == 4 + usize::from(output(profile).is_some())
            && output(profile).is_none_or(|id| r.event_classes.iter().any(|c| c.id == id))
            && [profile, fence(profile), "frame_boundary", "frame_completed"]
                .iter()
                .all(|id| r.event_classes.iter().any(|c| c.id == *id))
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.operation_outcome == OperationOutcome::Completed
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.terminal.final_execution_state == FinalExecutionState::Frozen
            && m.terminal
                .event_classes
                .iter()
                .all(|c| c.armed && c.dropped == 0),
        "expected a complete, frozen, unfiltered SNES PPU lineage recording"
    );
    Ok(())
}

#[derive(PartialEq)]
enum Phase {
    Boundary,
    Opening,
    Rows,
    Pixels,
    Completed,
}

fn scan(
    checked: &Window,
    ledger: &mut Ledger<'_>,
    previous: Option<Position>,
    all: &mut Sha256,
    prefix: usize,
    observer: &mut dyn campaign::Observer,
) -> Result<(Position, Position)> {
    let m = &checked.manifest;
    let member = m
        .members
        .iter()
        .find(|x| x.role == MemberRole::Events)
        .context("missing events")?;
    let mut stream = BufReader::new(checked.source.events()?);
    let (mut hash, mut native) = (Sha256::new(), Sha256::new());
    let (mut size, mut seq, mut frame) = (0, 0, m.scope.f_start);
    let mut phase = Phase::Boundary;
    let expected_block = block(m);
    if observes_power(expected_block) && previous.is_none() {
        ensure!(
            !matches!(expected_block, DISPLAY_BLOCK | FIELD_BLOCK)
                || m.scope.origin == RecordingOrigin::ResetRelease,
            "display writers require a continuous campaign from reset release"
        );
        ledger.power.start(m.scope.origin);
    }
    let mut first = None;
    let mut opening = Position::default();
    let mut current = Position::default();
    while let Some((line, complete)) = read_bounded_line(
        &mut stream,
        seq + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut size,
        &mut hash,
    )? {
        let event: EventEnvelope = serde_json::from_slice(&line)?;
        let p = &event.payload;
        ensure!(
            complete && event.sequence == seq && event.frame == frame && frame < m.scope.f_end,
            "lineage frame or event sequence differs"
        );
        seq += 1;
        match event.class.as_str() {
            "frame_boundary" if phase == Phase::Boundary => {
                ensure!(
                    event.clock.tick == frame,
                    "lineage opening frame tick differs"
                );
                phase = Phase::Opening;
            }
            id if id == fence(expected_block)
                && matches!(phase, Phase::Opening | Phase::Rows | Phase::Pixels) =>
            {
                let pos: Position = serde_json::from_value(p.clone())?;
                ledger.check_fence(p, pos)?;
                ensure!(
                    event.clock.domain == CLOCK
                        && event.clock.tick == u64::from(pos.ordinal)
                        && p["closing"] == (phase != Phase::Opening)
                        && pos.epoch != 0,
                    "lineage native fence identity differs"
                );
                ensure!(
                    p["rows_sha256"] == hex::encode(native.finalize_reset()),
                    "lineage native row digest differs"
                );
                if phase == Phase::Opening {
                    ensure!(
                        first.is_none() || current == pos,
                        "lineage frame seam differs"
                    );
                    if first.is_none() {
                        ensure!(
                            previous.is_none_or(|end| pos == end),
                            "lineage window seam differs"
                        );
                        first = Some(pos);
                    }
                    opening = pos;
                    ledger.start_frame(pos.cpu);
                    if let Some(pixels) = &mut ledger.pixels {
                        pixels.begin(p, frame)?;
                    }
                    phase = Phase::Rows;
                } else {
                    // Dispatches without data accesses need no rows. All WRAM commits,
                    // PPU commits and renderer multiplicities have independent totals.
                    ensure!(
                        pos.master >= current.master
                            && pos.cpu >= current.cpu
                            && pos
                                .ordinal
                                .checked_sub(opening.ordinal)
                                .is_some_and(|n| n <= 100_000)
                            && pos
                                == Position {
                                    master: pos.master,
                                    cpu: pos.cpu,
                                    ..current
                                },
                        "lineage native counts, clock, host generation or epoch differ"
                    );
                    if output(expected_block).is_some() {
                        ensure!(phase == Phase::Pixels, "missing SNES output blocks");
                        ledger
                            .close_pixels(p, frame, opening, pos, prefix)
                            .with_context(|| format!("SNES output frame {frame}"))?;
                    }
                    let buffers = ledger
                        .pixels
                        .as_deref()
                        .map(pixels::Replay::buffers)
                        .unwrap_or_default();
                    observer.frame(checked, frame, opening, p, buffers)?;
                    phase = Phase::Completed;
                }
                current = pos;
            }
            id if id == expected_block && phase == Phase::Rows => {
                let data = hex::decode(p["data"].as_str().context("missing lineage data")?)?;
                let count = p["rows"].as_u64().context("missing lineage count")?;
                ensure!(
                    (1..=256).contains(&count)
                        && data.len() == WIDTH * count as usize
                        && event.clock.domain == CLOCK
                        && event.clock.tick == u64::from(current.ordinal)
                        && p["ordinal"] == current.ordinal,
                    "lineage block ordinal or length differs"
                );
                native.update(&data);
                all.update(&data);
                for raw in data.as_chunks::<WIDTH>().0 {
                    let row = Row::decode(raw, frame, &mut current)?;
                    ledger.observe(row).with_context(|| {
                        format!("lineage row {} in frame {frame}", current.ordinal)
                    })?;
                }
            }
            id if Some(id) == output(expected_block)
                && matches!(phase, Phase::Rows | Phase::Pixels) =>
            {
                ensure!(
                    event.clock.domain == CLOCK && event.clock.tick == u64::from(current.ordinal),
                    "SNES output clock differs from the closing ordinal"
                );
                ledger
                    .pixels
                    .as_mut()
                    .context("missing pixel profile")?
                    .append(p)?;
                phase = Phase::Pixels;
            }
            "frame_completed" if phase == Phase::Completed => {
                frame += 1;
                ensure!(
                    event.clock.tick == frame,
                    "lineage closing frame tick differs"
                );
                phase = Phase::Boundary;
            }
            _ => bail!("unexpected event in SNES PPU lineage interval"),
        }
    }
    ensure!(
        phase == Phase::Boundary
            && frame == m.scope.f_end
            && size == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "incomplete or changed lineage member"
    );
    Ok((first.context("missing lineage opening fence")?, current))
}

fn check_snapshots(checked: &Window, ledger: &mut Ledger<'_>) -> Result<Vec<Value>> {
    let m = &checked.manifest;
    let mut matches = Vec::new();
    for snapshot in &m.request.terminal_snapshots {
        let oam = ledger
            .pixels
            .as_ref()
            .and_then(|p| p.display.as_ref())
            .filter(|_| snapshot.memory_type == "snesSpriteRam");
        let memory = ledger.memory(&snapshot.memory_type);
        if memory.is_none() && oam.is_none() {
            continue;
        }
        let path = format!("snapshots/{}.bin", snapshot.label);
        let member = m
            .members
            .iter()
            .find(|x| x.role == MemberRole::TerminalSnapshot && x.path == path)
            .context("missing lineage snapshot")?;
        let data = checked.source.read(&path, snapshot.length)?;
        ensure!(
            data.len() as u64 == snapshot.length
                && hex::encode(Sha256::digest(&data)) == member.sha256,
            "terminal snapshot changed during lineage replay"
        );
        let end = snapshot
            .address
            .checked_add(snapshot.length)
            .context("snapshot address overflow")?;
        let range = usize::try_from(snapshot.address)?..usize::try_from(end)?;
        if let Some(display) = oam {
            ensure!(
                display.oam_bytes().get(range) == Some(data.as_ref()),
                "terminal snesSpriteRam differs from display history"
            );
            matches.push(
                json!({"memory_type":snapshot.memory_type,"address":snapshot.address,
                "length":snapshot.length,"compared_bytes":data.len(),"sha256":member.sha256}),
            );
            continue;
        }
        let expected = memory
            .context("missing lineage memory")?
            .get(range)
            .context("terminal snapshot outside physical memory")?;
        let mut compared = 0;
        let image = ledger
            .power
            .attached()
            .filter(|_| matches!(snapshot.memory_type.as_str(), "snesVideoRam" | "snesCgRam"));
        for (i, (byte, observed)) in data.iter().zip(expected).enumerate() {
            // A hardware commit always supersedes the boot byte, even if equal.
            let byte_at_boot = || {
                image.map(|boot| {
                    boot.cell(
                        snapshot.memory_type == "snesCgRam",
                        snapshot.address as usize + i,
                    )
                })
            };
            if let Some(cell) = observed.or_else(byte_at_boot) {
                ensure!(
                    cell.value == *byte,
                    "terminal {} differs at byte {:#x}",
                    snapshot.memory_type,
                    snapshot.address + i as u64
                );
                compared += 1;
            }
        }
        ledger.remember_initial(
            &snapshot.memory_type,
            usize::try_from(snapshot.address)?,
            &data,
        )?;
        matches.push(
            json!({"memory_type":snapshot.memory_type,"address":snapshot.address,
            "length":snapshot.length,"compared_bytes":compared,"sha256":member.sha256}),
        );
    }
    Ok(matches)
}

fn linear_cartridge(checked: &Window, rom: &Path, copier_header: bool) -> Result<Cartridge> {
    let m = &checked.manifest;
    let cart = read_cartridge(rom, copier_header, &m.runtime.content)?;
    ensure!(
        (cart.image.len() - cart.prefix).is_multiple_of(0x8000),
        "expected a linear cartridge in 32 KiB banks with the declared header"
    );
    Ok(cart)
}

/// The external manifest pin, cartridge, per-frame native digests and final
/// observed bytes are checked even when the query selects just one word.
pub fn lookup(
    bundle: &Path,
    digest: &str,
    rom: &Path,
    copier_header: bool,
    query: Query,
) -> Result<Value> {
    pixels::with_example(query, |request| {
        lookup_once(bundle, digest, rom, copier_header, request)
    })
}

fn lookup_once(
    bundle: &Path,
    digest: &str,
    rom: &Path,
    copier_header: bool,
    query: Query,
) -> Result<Value> {
    let checked = Window::published(bundle, digest, &EventContractRegistry::builtin()?)?;
    let m = &checked.manifest;
    query.validate(m.scope.f_start, m.scope.f_end)?;
    let Cartridge {
        image,
        sha256,
        prefix,
    } = linear_cartridge(&checked, rom, copier_header)?;
    pixels::require_profile(&query, block(m), image.len() - prefix)?;
    let mut ledger = Ledger::new(&image[prefix..], query, block(m));
    let mut native = Sha256::new();
    let (opening, closing) = scan(&checked, &mut ledger, None, &mut native, prefix, &mut ())?;
    let native_sha256 = hex::encode(native.finalize());
    let snapshots = check_snapshots(&checked, &mut ledger)?;
    let report = ledger.report(prefix)?;
    Ok(json!({
        "format":"emucap-snes-ppu-lineage-1",
        "event_block":block(m),
        "manifest_sha256":digest,"media_sha256":sha256,"declared_copier_header_bytes":prefix,
        "capture_id":m.capture_id,"launch_id":m.runtime.launch_id,
        "runtime_components_sha256":m.runtime.runtime_components_sha256,
        "input_movie":m.request.input_movie, "scope":m.scope,
        "opening":opening,"closing":closing,"native_rows_sha256":native_sha256,
        "native_rows":closing.ordinal-opening.ordinal,"renderer_reads":closing.samples-opening.samples,
        "terminal_snapshots":snapshots,"query":query,"result":report
    }))
}

#[cfg(test)]
#[path = "snes_ppu_lineage_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "snes_ppu_lineage/campaign_tests.rs"]
mod campaign_tests;
