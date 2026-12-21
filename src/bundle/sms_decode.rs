//! Decode Game Gear and SMS instructions from the Z80's serviced cartridge reads.
use super::mesen_cartridge;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

pub fn verify(dir: &Path, digest: &str, rom: &Path, ordinal: u64) -> Result<Value> {
    let mut first = None;
    let mut bytes = Vec::new();
    let mut next = None;
    let receipt = mesen_cartridge::visit(dir, digest, rom, 0, true, true, |row| {
        if row.ordinal == ordinal {
            if !row.operand {
                ensure!(first.is_none(), "duplicate primary Z80 M1");
                first = Some(row);
            }
            ensure!(bytes.len() < 4, "outside documented Z80 encoding width");
            bytes.push(row);
        } else if Some(row.ordinal) == ordinal.checked_add(1) && !row.operand {
            next = Some(row);
        }
        Ok(())
    })?;
    let first = first.context("selected primary Z80 M1 outside verified interval")?;
    let mut encoded = Vec::new();
    let mut offsets = Vec::new();
    for (i, row) in bytes.iter().enumerate() {
        ensure!(
            row.pc == first.pc.wrapping_add(i as u16) && row.operand == (i != 0),
            "serviced Z80 read lacks contiguous owner-relative bus address"
        );
        offsets.push(
            row.file_offset
                .context("selected Z80 program byte has non-cartridge backing")?,
        );
        encoded.push(row.opcode);
    }
    let mut selected = super::z80_decode::placed(first.pc, &encoded)?;
    selected["ordinal"] = json!(ordinal);
    selected["file_offsets"] = json!(offsets);
    selected["program_reads"] = json!(bytes);
    Ok(
        json!({"manifest_sha256":digest,"image_sha256":receipt["image_sha256"],"prg_base":receipt["prg_base"],
        "mapper":receipt["mapper"],"model":receipt["effective_submapper"],"profile":z80::PROFILE_ID,
        "opening":receipt["opening"],"closing":receipt["closing"],"selected":selected,"observed_successor":next}),
    )
}
