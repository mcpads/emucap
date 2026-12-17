//! Neo Bomberman slot-one fixed program ROM and observed 68000 decoder words.
use super::{
    dispatch_samples::Samples,
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, mame_rom_identity, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    path::Path,
};

const CART: &str = "neobombe";
const MEMBER: &str = "093-p1.p1";
const TAG: &str = ":cslot1:maincpu";
const MEMBER_SHA: &str = "3f03f52904f8e26af42c77e087b8f5ba50c5e42091eabfe469f08e8e8d1e6454";
const SIZE: usize = 0x100000;

fn program(zip_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes))?;
    let end = zip_bytes
        .get(zip_bytes.len().saturating_sub(22)..)
        .context("missing cartridge ZIP trailer")?;
    ensure!(
        end.len() == 22
            && end.starts_with(b"PK\x05\x06")
            && end[4..8] == [0; 4]
            && end[8..10] == end[10..12]
            && end[20..] == [0; 2]
            && usize::from(u16::from_le_bytes(end[10..12].try_into()?)) == archive.len()
            && archive.offset() == 0
            && !archive.has_overlapping_files()?,
        "unsupported or ambiguous cartridge ZIP directory"
    );
    let indices: Vec<_> = (0..archive.len())
        .filter(|&i| {
            archive
                .name_for_index(i)
                .is_some_and(|n| n.eq_ignore_ascii_case(MEMBER))
        })
        .collect();
    let &[index] = indices.as_slice() else {
        anyhow::bail!("expected one Neo Bomberman program member");
    };
    let member = archive.by_index(index)?;
    ensure!(
        member.size() == SIZE as u64 && member.is_file(),
        "invalid cartridge member extent"
    );
    let mut bytes = Vec::with_capacity(SIZE);
    member.take(SIZE as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() == SIZE && hex::encode(Sha256::digest(&bytes)) == MEMBER_SHA,
        "program ROM identity differs"
    );
    Ok(bytes)
}

fn verify_region(info: &Value, system: &str, expected: &str, bytes: &[u8]) -> Result<()> {
    let driver = if system == "neogeo_aes" { "aes" } else { CART };
    let software = (system == "neogeo_aes").then_some(("neogeo", CART));
    let table = info
        .get("loaded_rom_regions")
        .context("missing get_rom_info ROM table")?;
    let (table, digest) =
        mame_rom_identity::parse(&serde_json::to_string(table)?, driver, software)
            .map_err(anyhow::Error::msg)?;
    ensure!(
        expected == digest && info["loaded_rom_regions_sha256"].as_str() == Some(&digest),
        "ROM table digest differs from archive or response"
    );
    if system == "neogeo_aes" {
        ensure!(
            table["software"]
                .as_array()
                .is_some_and(|s| s.len() == 1 && s[0]["device"] == ":cslot1"),
            "unexpected AES cartridge topology"
        );
    } else {
        ensure!(
            table["software"].as_array().is_some_and(Vec::is_empty),
            "unexpected MVS software"
        );
    }
    let region = table["regions"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["tag"] == TAG))
        .context("missing primary program ROM region")?;
    ensure!(
        region["size"] == SIZE && region["byte_width"] == 2 && region["byte_order"] == "big",
        "unexpected MAME program ROM geometry"
    );
    let mut hash = Sha256::new();
    if table["storage_byte_order"] == "little" {
        hash.update(bytes);
    } else {
        for [a, b] in bytes.as_chunks::<2>().0 {
            hash.update([*b, *a]);
        }
    }
    ensure!(
        region["sha256"] == hex::encode(hash.finalize()),
        "native program region differs from cartridge bytes"
    );
    Ok(())
}

#[derive(Serialize)]
struct Coordinate {
    classification: &'static str,
    high_byte_member_offset: Option<u32>,
    low_byte_member_offset: Option<u32>,
    file_opcode: Option<u16>,
}
fn coordinate(pc: u32, bytes: &[u8]) -> Coordinate {
    let class = match pc {
        0..=0x7f => "switched_vectors",
        0x80..=0x0ffffe => "slot1_fixed_program",
        0x200000..=0x2fffff => "banked_cartridge",
        _ => "outside_fixed_program",
    };
    let fixed = class == "slot1_fixed_program";
    Coordinate {
        classification: class,
        high_byte_member_offset: fixed.then(|| pc + 1),
        low_byte_member_offset: fixed.then_some(pc),
        file_opcode: fixed
            .then(|| u16::from_le_bytes([bytes[pc as usize], bytes[pc as usize + 1]])),
    }
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    system: String,
    cartridge_sha256: String,
    loaded_rom_regions_sha256: String,
    region_tag: &'static str,
    member: &'static str,
    member_sha256: &'static str,
    pc: u32,
    initial_program: Coordinate,
    instruction_records: u64,
    hits: u64,
    observations: Vec<Group>,
    native_fetch_pointer_observed: bool,
}
#[derive(Serialize)]
struct Group {
    file_opcode_equal: Option<bool>,
    samples: Samples,
}
pub fn lookup(
    dir: &Path,
    digest: &str,
    cart: &Path,
    rom_info: &Path,
    address: u64,
) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    ensure!(
        pc <= 0xff_ffff && pc.is_multiple_of(2),
        "expected even 24-bit 68000 address"
    );
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest),
        "manifest digest mismatch"
    );
    let m = &checked.manifest;
    let r = &m.runtime;
    ensure!(
        matches!(r.system.as_str(), "neogeo_aes" | "neogeo_mvs")
            && r.adapter_id == "mame-neogeo-rust-gdb"
            && m.request
                .event_classes
                .iter()
                .any(|c| c.id == "neogeo_m68k_instruction"),
        "expected Neo Geo cartridge 68000 native interval"
    );
    let system = r.system.clone();
    let bytes = path_safety::read_bounded_regular_file_no_follow(cart, 128 << 20)?;
    let cartridge_sha256 = hex::encode(Sha256::digest(&bytes));
    ensure!(
        r.content.bytes == bytes.len() as u64
            && r.content.sha256.as_deref() == Some(&cartridge_sha256),
        "cartridge archive differs from recorded media"
    );
    let rom = program(&bytes)?;
    let loaded_rom_regions_sha256 = r
        .loaded_rom_regions_sha256
        .clone()
        .context("capture lacks loaded ROM identity")?;
    let info = path_safety::read_bounded_regular_file_no_follow(rom_info, 2 << 20)?;
    verify_region(
        &serde_json::from_slice(&info)?,
        &system,
        &loaded_rom_regions_sha256,
        &rom,
    )?;
    let initial_program = coordinate(pc, &rom);
    let mut groups = BTreeMap::new();
    let mut records = 0;
    let mut hits = 0;
    let verified = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        ensure!(
            e.class == "neogeo_m68k_instruction",
            "unexpected instruction class"
        );
        records += 1;
        if number(e, "pc")? == u64::from(pc) {
            hits += 1;
            let opcode = u32::try_from(number(e, "opcode")?)?;
            let equal = initial_program.file_opcode.map(|v| u32::from(v) == opcode);
            groups
                .entry(equal)
                .or_insert_with(|| Group {
                    file_opcode_equal: equal,
                    samples: Samples::default(),
                })
                .samples
                .record(number(e, "ordinal")?, e.clock.tick, opcode);
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        verified.producer_coverage.verified() && records == verified.instruction_records,
        "incomplete 68000 native coverage"
    );
    Ok(Receipt {
        manifest_sha256: verified.manifest_sha256,
        system,
        cartridge_sha256,
        loaded_rom_regions_sha256,
        region_tag: TAG,
        member: MEMBER,
        member_sha256: MEMBER_SHA,
        pc,
        initial_program,
        instruction_records: records,
        hits,
        observations: groups.into_values().collect(),
        native_fetch_pointer_observed: false,
    })
}

#[cfg(test)]
#[path = "neogeo_cart_fetch_tests.rs"]
mod tests;
