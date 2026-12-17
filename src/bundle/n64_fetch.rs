//! Resolve R4300 instruction words fetched from the cartridge aperture to raw ROM bytes.
use super::instruction_trace::{number, verify_checked_window_observing};
use super::publish::verify_published_recording;
use crate::n64_cartridge::{ByteOrder, MAX_CART_BYTES};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

#[derive(Serialize)]
pub struct Location {
    physical_address: u64,
    file_byte_offsets: [usize; 4],
    opcode: u32,
    occurrences: u64,
    first_ordinal: u64,
    last_ordinal: u64,
}

#[derive(Serialize)]
pub struct Receipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_dispatch: Option<super::mips_decode::Dispatch>,
    manifest_sha256: String,
    media_sha256: String,
    byte_order: ByteOrder,
    virtual_pc: u32,
    instruction_records: u64,
    verified_cartridge_fetches: u64,
    pc_fetches_outside_image: u64,
    locations: Vec<Location>,
}

pub fn lookup(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    lookup_dispatch(bundle, digest, media, address, None)
}

pub fn lookup_dispatch(
    bundle: &Path,
    digest: &str,
    media: &Path,
    address: u64,
    typed_ordinal: Option<u64>,
) -> Result<Receipt> {
    let virtual_pc = u32::try_from(address)?;
    ensure!(virtual_pc.is_multiple_of(4), "expected an aligned R4300 PC");
    let registry = EventContractRegistry::builtin()?;
    let verified = verify_published_recording(bundle, &registry)?;
    let runtime = &verified.manifest.runtime;
    ensure!(
        verified.manifest_sha256.eq_ignore_ascii_case(digest)
            && runtime.system == "n64"
            && runtime.adapter_id == "mupen64plus-native",
        "expected a digest-bound Mupen64Plus recording"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(media, MAX_CART_BYTES)?;
    let byte_order = ByteOrder::from_image(&image)?;
    let media_sha256 = hex::encode(Sha256::digest(&image));
    ensure!(
        runtime.content.bytes == image.len() as u64
            && runtime.content.sha256.as_deref() == Some(media_sha256.as_str()),
        "raw N64 cartridge differs from ROM_OPEN input"
    );
    let mut locations = BTreeMap::new();
    let mut verified_cartridge_fetches = 0;
    let mut pc_fetches_outside_image = 0;
    let mut selection = super::mips_decode::Selection::new(typed_ordinal, address);
    let trace = verify_checked_window_observing(verified, digest, &registry, None, |e| {
        let pc = number(e, "pc")?;
        let physical = number(e, "physical_address")?;
        ensure!(
            pc <= u64::from(u32::MAX)
                && physical <= 0x1fff_fffc
                && pc.is_multiple_of(4)
                && physical.is_multiple_of(4)
                && pc & 0xfff == physical & 0xfff
                && (!(0x8000_0000..0xc000_0000).contains(&pc) || pc & 0x1fff_ffff == physical),
            "inconsistent R4300 instruction and fetch addresses"
        );
        let source = byte_order.fetch(&image, physical);
        selection.observe(e, pc as u32, || {
            let opcode = u32::try_from(number(e, "opcode")?)?;
            let status = u32::try_from(number(e, "cp0_12")?)?;
            let relation = if source.is_some() {
                "matches_cartridge"
            } else {
                "outside_cartridge"
            };
            super::mips_decode::n64(pc as u32, opcode, status, relation)
        })?;
        let Some((offsets, opcode)) = source else {
            pc_fetches_outside_image += u64::from(pc == address);
            return Ok(());
        };
        ensure!(
            u64::from(opcode) == number(e, "opcode")?,
            "R4300 fetch differs from cartridge at physical address {physical:#x}"
        );
        verified_cartridge_fetches += 1;
        if pc == address {
            let ordinal = number(e, "ordinal")?;
            let loc = locations.entry(physical).or_insert(Location {
                physical_address: physical,
                file_byte_offsets: offsets,
                opcode,
                occurrences: 0,
                first_ordinal: ordinal,
                last_ordinal: ordinal,
            });
            loc.occurrences += 1;
            loc.last_ordinal = ordinal;
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified(),
        "R4300 dispatch fences required"
    );
    Ok(Receipt {
        typed_dispatch: selection.finish()?,
        manifest_sha256: trace.manifest_sha256,
        media_sha256,
        byte_order,
        virtual_pc,
        instruction_records: trace.instruction_records,
        verified_cartridge_fetches,
        pc_fetches_outside_image,
        locations: locations.into_values().collect(),
    })
}
