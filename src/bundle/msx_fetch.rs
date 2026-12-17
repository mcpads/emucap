//! Resolve the initial M1 byte of each verified Z80 dispatch using its native fetch backing.
use super::event::EventEnvelope;
use super::instruction_trace::InstructionProfile;
use super::instruction_trace::{number, verify_checked_window_observing};
use super::publish::verify_published_recording;
use super::recording_manifest::{RecordingManifest, RecordingOrigin};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

pub(super) fn check_reset_fence(
    event: &EventEnvelope,
    closing: bool,
    first_seen: bool,
    epoch: u64,
    ordinal: u64,
) -> Result<()> {
    ensure!(
        epoch > 0
            && if closing {
                first_seen
            } else {
                ordinal == 0 && event.frame == 0
            },
        "MSX reset fence lacks the first Z80 dispatch"
    );
    Ok(())
}

pub(super) fn check_reset_dispatch(event: &EventEnvelope, ordinal: u64) -> Result<()> {
    ensure!(
        ordinal == 0
            && number(event, "pc")? == 0
            && number(event, "sp")? == 0xffff
            && number(event, "af")? == 0xffff
            && number(event, "im")? == 0
            && number(event, "i")? == 0
            && number(event, "r")? == 0
            && event.payload["iff1"] == false
            && event.payload["iff2"] == false,
        "first Z80 instruction disagrees with hardware reset state"
    );
    Ok(())
}

#[derive(Serialize)]
pub struct Location {
    mapper: &'static str,
    primary_slot: u64,
    expanded: bool,
    secondary_slot: u64,
    bank_bytes: u64,
    bank: u64,
    file_offset: u64,
    opcode: u8,
    occurrences: u64,
}

#[derive(Serialize)]
pub struct Receipt {
    media_sha256: String,
    manifest_sha256: String,
    virtual_pc: u16,
    instruction_records: u64,
    verified_cartridge_fetches: u64,
    other_cached_fetches: u64,
    padding_fetches: u64,
    device_read_fetches: u64,
    locations: Vec<Location>,
}

pub fn lookup(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    let virtual_pc = u16::try_from(address)?;
    let registry = EventContractRegistry::builtin()?;
    let verified = verify_published_recording(bundle, &registry)?;
    let runtime = &verified.manifest.runtime;
    ensure!(
        verified.manifest_sha256.eq_ignore_ascii_case(digest)
            && runtime.adapter_id == "openmsx-rust-xml"
            && matches!(runtime.system.as_str(), "msx" | "msx1" | "msx2" | "msx2p")
            && verified
                .manifest
                .request
                .event_classes
                .iter()
                .any(|class| class.id == "msx_z80_cartridge_instruction"),
        "expected a digest-bound openMSX cartridge fetch view"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(media, 64 * 1024 * 1024)?;
    let media_sha256 = hex::encode(Sha256::digest(&image));
    ensure!(
        runtime.content.bytes == image.len() as u64
            && runtime.content.sha256.as_deref() == Some(media_sha256.as_str()),
        "raw cartridge differs from declared openMSX content"
    );
    let mut counts = [0; 4];
    let mut locations = BTreeMap::new();
    let mut selected_mapper = None;
    let trace = verify_checked_window_observing(verified, digest, &registry, None, |e| {
        let mapper = number(e, "mapper")?;
        ensure!(
            selected_mapper.replace(mapper).is_none_or(|m| m == mapper),
            "cartridge mapper changed within window"
        );
        let (name, bank_bytes) = match mapper {
            1 => ("plain", 8192),
            2 => ("generic8", 8192),
            3 => ("generic16", 16384),
            4 => ("ascii8", 8192),
            5 => ("ascii16", 16384),
            6 => ("konami", 8192),
            7 => ("konami-scc", 8192),
            _ => anyhow::bail!("unknown cartridge mapper"),
        };
        let kind = usize::try_from(number(e, "source_kind")?)?;
        ensure!(kind < counts.len(), "invalid source kind");
        counts[kind] += 1;
        let offset = number(e, "rom_offset")?;
        if kind != 1 {
            ensure!(offset == 0, "non-image source carries an offset");
            return Ok(());
        }
        let opcode = u8::try_from(number(e, "opcode")?)?;
        let pc = number(e, "pc")?;
        ensure!(
            pc % bank_bytes == offset % bank_bytes
                && image.get(usize::try_from(offset)?) == Some(&opcode),
            "first M1 byte or bank position differs at {pc:#06x}"
        );
        if pc == address {
            let primary_slot = number(e, "primary_slot")?;
            let secondary_slot = number(e, "secondary_slot")?;
            let expanded = e.payload["expanded"] == true;
            let loc = locations
                .entry((primary_slot, expanded, secondary_slot, offset))
                .or_insert(Location {
                    mapper: name,
                    primary_slot,
                    secondary_slot,
                    expanded,
                    bank_bytes,
                    bank: offset / bank_bytes,
                    file_offset: offset,
                    opcode,
                    occurrences: 0,
                });
            loc.occurrences += 1;
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified(),
        "native Z80 dispatch fences required"
    );
    Ok(Receipt {
        media_sha256,
        manifest_sha256: trace.manifest_sha256,
        virtual_pc,
        instruction_records: trace.instruction_records,
        other_cached_fetches: counts[0],
        verified_cartridge_fetches: counts[1],
        padding_fetches: counts[2],
        device_read_fetches: counts[3],
        locations: locations.into_values().collect(),
    })
}

pub(super) fn profile(
    manifest: &RecordingManifest,
    selected: impl Fn(&str) -> bool,
) -> Result<InstructionProfile> {
    let reset = manifest.scope.origin == RecordingOrigin::ResetRelease;
    let fence = if reset {
        "msx_z80_reset_fence"
    } else {
        "msx_z80_instruction_fence"
    };
    ensure!(
        reset
            || manifest.scope.origin == RecordingOrigin::NextFrameBoundary
            || (manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                && manifest
                    .request
                    .save_start
                    .as_ref()
                    .and_then(|s| s.z80())
                    .is_some_and(|a| a.matches_runtime(&manifest.runtime)
                        && a.vdp_frame == manifest.scope.f_start)
                && super::msx_save_boundary::profile(
                    &manifest.request.event_classes,
                    manifest.request.poll_replay.as_ref()
                )),
        "openMSX Z80 trace requires a reset or VDP frame boundary"
    );
    ensure!(
        selected("msx_z80_reset_fence") == reset,
        "openMSX reset origin and fence disagree"
    );
    if reset {
        ensure!(
            manifest.runtime.adapter_id == "openmsx-rust-xml"
                && manifest.scope.f_start == 0
                && manifest.scope.f_origin.unwrap_or(0) == 0
                && manifest.request.event_classes.len() == 4
                && !selected("msx_z80_instruction_fence")
                && selected("frame_completed")
                && selected("frame_boundary")
                && manifest.request.event_filters.is_empty(),
            "openMSX reset requires a complete native instruction interval from frame zero"
        );
    }
    let mut classes = [
        "msx_z80_instruction",
        "msx_z80_slot_instruction",
        "msx_z80_cartridge_instruction",
        super::msx_bios::CLASS,
        super::msx_decode::CLASS,
    ]
    .into_iter()
    .filter(|class| selected(class));
    let class = classes.next().unwrap_or("msx_z80_instruction");
    ensure!(classes.next().is_none(), "ambiguous Z80 instruction view");
    Ok(InstructionProfile {
        cpu: "z80",
        class,
        fence: Some(fence),
    })
}

pub(super) fn validate_coordinates(event: &EventEnvelope) -> Result<()> {
    if event.class == super::msx_bios::CLASS {
        super::msx_bios::validate(event)?;
    }
    if matches!(
        event.class.as_str(),
        "msx_z80_cartridge_instruction" | super::msx_decode::CLASS
    ) {
        ensure!(
            number(event, "source_kind")? == 1 || number(event, "rom_offset")? == 0,
            "non-cartridge source carries a ROM coordinate"
        );
    }
    if matches!(
        event.class.as_str(),
        "msx_z80_slot_instruction"
            | "msx_z80_cartridge_instruction"
            | super::msx_bios::CLASS
            | super::msx_decode::CLASS
    ) {
        ensure!(
            event.payload["expanded"] == true || number(event, "secondary_slot")? == 0,
            "unexpanded MSX primary slot has a secondary selector"
        );
    }
    Ok(())
}
