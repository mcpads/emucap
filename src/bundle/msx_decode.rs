//! Typed Z80 placement from serviced program reads with native cartridge backing.
use super::instruction_trace::{number, verify_checked_window_observing};
use super::{
    event::EventEnvelope, publish::verify_published_recording, recording_manifest::RecordingOrigin,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const CLASS: &str = "msx_z80_program_instruction";

fn source(image: &[u8], bank: u64, pc: u16, byte: u8, kind: u64, offset: u64) -> Result<()> {
    ensure!(
        kind <= 3 && (kind == 1 || offset == 0),
        "invalid Z80 program source"
    );
    if kind == 1 {
        ensure!(
            u64::from(pc) % bank == offset % bank
                && image.get(usize::try_from(offset)?) == Some(&byte),
            "serviced Z80 cartridge byte or bank position differs at {pc:#06x}"
        );
    }
    Ok(())
}

fn row(event: &EventEnvelope, image: &[u8], selected: bool) -> Result<Option<Value>> {
    let mapper = number(event, "mapper")?;
    let bank = match mapper {
        1 | 2 | 4 | 6 | 7 => 8192,
        3 | 5 => 16384,
        _ => anyhow::bail!("unsupported Z80 program mapper"),
    };
    let pc = u16::try_from(number(event, "pc")?)?;
    let opcode = u8::try_from(number(event, "opcode")?)?;
    let first_kind = number(event, "source_kind")?;
    let first_offset = number(event, "rom_offset")?;
    source(image, bank, pc, opcode, first_kind, first_offset)?;
    let mut bytes = vec![opcode];
    let mut offsets = vec![first_offset];
    let mut cartridge = first_kind == 1;
    if event.class == CLASS {
        let raw = hex::decode(
            event.payload["program_reads"]
                .as_str()
                .context("missing program reads")?,
        )?;
        ensure!(
            !raw.is_empty() && usize::from(raw[0]) <= 3 && raw.len() == 1 + 8 * usize::from(raw[0]),
            "invalid serviced Z80 read count"
        );
        for r in raw[1..].as_chunks::<8>().0 {
            let address = u16::from_le_bytes([r[0], r[1]]);
            let offset = u64::from(u32::from_le_bytes(r[4..8].try_into()?));
            let kind = u64::from(r[3]);
            source(image, bank, address, r[2], kind, offset)?;
            if selected {
                ensure!(
                    address == pc.wrapping_add(bytes.len() as u16),
                    "selected Z80 read does not follow instruction PC"
                );
            }
            cartridge &= kind == 1;
            bytes.push(r[2]);
            offsets.push(offset);
        }
    }
    if !selected {
        return Ok(None);
    }
    ensure!(
        cartridge,
        "selected instruction includes non-cartridge program reads"
    );
    let mut selected = super::z80_decode::placed(pc, &bytes)?;
    selected["ordinal"] = json!(number(event, "ordinal")?);
    selected["file_offsets"] = json!(offsets);
    selected["primary_slot"] = event.payload["primary_slot"].clone();
    selected["secondary_slot"] = event.payload["secondary_slot"].clone();
    selected["expanded"] = event.payload["expanded"].clone();
    selected["mapper"] = json!(mapper);
    Ok(Some(selected))
}

pub fn verify(dir: &Path, digest: &str, media: &Path, ordinal: u64) -> Result<Value> {
    let registry = EventContractRegistry::builtin()?;
    let verified = verify_published_recording(dir, &registry)?;
    let m = &verified.manifest;
    let program = m.request.event_classes.iter().any(|c| c.id == CLASS);
    ensure!(
        verified.manifest_sha256 == digest
            && m.runtime.adapter_id == "openmsx-rust-xml"
            && matches!(m.runtime.system.as_str(), "msx" | "msx1" | "msx2" | "msx2p")
            && (if program {
                m.scope.origin == RecordingOrigin::NextFrameBoundary
                    && m.request.event_classes.len() == 4
                    && [
                        "frame_boundary",
                        "frame_completed",
                        "msx_z80_instruction_fence",
                    ]
                    .iter()
                    .all(|name| m.request.event_classes.iter().any(|c| c.id == *name))
            } else {
                m.request
                    .event_classes
                    .iter()
                    .any(|c| c.id == "msx_z80_cartridge_instruction")
            }),
        "expected a digest-bound Z80 cartridge view"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(media, 64 * 1024 * 1024)?;
    let sha = hex::encode(Sha256::digest(&image));
    ensure!(
        m.runtime.content.sha256.as_ref() == Some(&sha)
            && m.runtime.content.bytes == image.len() as u64,
        "raw MSX cartridge differs"
    );
    let mut chosen = None;
    let mut successor = None;
    let mut mapper = None;
    let trace = verify_checked_window_observing(verified, digest, &registry, None, |event| {
        let n = number(event, "ordinal")?;
        let current = number(event, "mapper")?;
        ensure!(
            mapper.replace(current).is_none_or(|m| m == current),
            "cartridge mapper changed"
        );
        if let Some(result) = row(event, &image, n == ordinal)? {
            chosen = Some(result);
        }
        if ordinal.checked_add(1) == Some(n) {
            successor = Some(number(event, "pc")?);
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified(),
        "native Z80 dispatch fences required"
    );
    Ok(
        json!({"manifest_sha256":digest,"media_sha256":sha,"profile":z80::PROFILE_ID,"instruction_records":trace.instruction_records,
       "selected":chosen.context("selected ordinal outside verified interval")?,"observed_next_pc":successor}),
    )
}

#[cfg(test)]
#[path = "msx_decode_tests.rs"]
mod tests;
