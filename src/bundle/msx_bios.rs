//! Verify the first Z80 M1 supplied by a pinned MSX machine's main BIOS.
use super::event::EventEnvelope;
use super::instruction_trace::{number, verify_checked_window_observing};
use super::publish::verify_published_recording;
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(crate) const CLASS: &str = "msx_z80_main_bios_instruction";

pub(crate) struct Image {
    pub device: &'static str,
    pub sha256: &'static str,
}

pub(crate) fn image(system: &str) -> Option<Image> {
    let sha256 = match system {
        "msx" => "f65adce74b52836f1e2a54d2f7e269859baa688b61c18bafbcf7496adfb440e3",
        "msx1" => "04fd77f02f652770cbb3cc6b4a594cc736d56486a106c1068965f1fe090746a5",
        "msx2" => "4bc4ae85ca5f28246cd3e7b7e017d298ddd375603657f84ef2c7954bc2d9b919",
        "msx2p" => "cc5b5b461e24be70ebea4dc2762ec98c2e6db850acf646eb88450ab6354d8b26",
        _ => return None,
    };
    let device = if system == "msx" {
        "{C-BIOS Main ROM}"
    } else {
        "{MSX BIOS with BASIC ROM}"
    };
    Some(Image { device, sha256 })
}

pub(super) fn validate(row: &EventEnvelope) -> Result<()> {
    let pc = number(row, "pc")?;
    let offset = number(row, "rom_offset")?;
    let mapped =
        number(row, "primary_slot")? == 0 && number(row, "secondary_slot")? == 0 && pc < 0x8000;
    let native = number(row, "source_kind")? == 1;
    ensure!(
        native == mapped && offset == if native { pc } else { 0 },
        "native main BIOS fetch disagrees with machine slot or offset"
    );
    Ok(())
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    main_bios_sha256: String,
    instruction_records: u64,
    verified_main_bios_fetches: u64,
    virtual_pc: u16,
    file_offset: Option<u16>,
    opcode: Option<u8>,
    occurrences: u64,
}

pub fn lookup(bundle: &Path, digest: &str, bios: &Path, address: u64) -> Result<Receipt> {
    let virtual_pc = u16::try_from(address)?;
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest)
            && m.runtime.adapter_id == "openmsx-rust-xml"
            && m.runtime.firmware_manifest_sha256.is_some()
            && m.request.event_classes.iter().any(|c| c.id == CLASS),
        "expected a digest-bound main BIOS instruction view"
    );
    let identity = image(&m.runtime.system).context("unsupported main BIOS machine")?;
    let bytes = path_safety::read_bounded_regular_file_no_follow(bios, 32768)?;
    let main_bios_sha256 = hex::encode(Sha256::digest(&bytes));
    ensure!(
        bytes.len() == 32768 && main_bios_sha256 == identity.sha256,
        "raw main BIOS differs from the pinned machine image"
    );
    let mut count = 0;
    let mut occurrences = 0;
    let receipt = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        if number(e, "source_kind")? == 1 {
            let offset = usize::try_from(number(e, "rom_offset")?)?;
            ensure!(
                bytes.get(offset).copied() == Some(u8::try_from(number(e, "opcode")?)?),
                "main BIOS opcode differs at file offset {offset:#06x}"
            );
            count += 1;
            if offset == usize::from(virtual_pc) {
                occurrences += 1;
            }
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        receipt.producer_coverage.verified(),
        "native Z80 dispatch fences required"
    );
    let file_offset = (occurrences > 0).then_some(virtual_pc);
    Ok(Receipt {
        manifest_sha256: receipt.manifest_sha256,
        main_bios_sha256,
        instruction_records: receipt.instruction_records,
        verified_main_bios_fetches: count,
        virtual_pc,
        file_offset,
        opcode: file_offset.map(|n| bytes[usize::from(n)]),
        occurrences,
    })
}
