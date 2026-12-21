//! Native decoder reads and resolved memory services in the NeoPop interpreter.
use super::{
    event::EventEnvelope,
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) const ROW: &str = "ngp_tlcs_program_instruction";
pub(super) const FENCE: &str = "ngp_tlcs_program_fence";

fn field(e: &EventEnvelope, key: &str) -> Result<Vec<u8>> {
    Ok(hex::decode(
        e.payload[key].as_str().context("expected a hex string")?,
    )?)
}

fn cartridge_offset(address: u32) -> Option<u32> {
    match address {
        0x200000..=0x3fffff => Some(address - 0x200000),
        0x800000..=0x9fffff => Some(address - 0x600000),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Observed {
    rows: u64,
    bytes: u64,
    digest: Sha256,
}

impl Observed {
    pub(super) fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        if e.class == FENCE {
            ensure!(
                number(e, "program_rows")? == self.rows
                    && number(e, "program_byte_count")? == self.bytes
                    && field(e, "native_program_sha256")?
                        == self.digest.clone().finalize().as_slice(),
                "native TLCS-900/H program read count or digest differs"
            );
            return Ok(());
        }
        let pc = u32::try_from(number(e, "pc")?)?;
        let bytes = field(e, "program_bytes")?;
        let sources = field(e, "program_sources")?;
        ensure!(
            (1..=16).contains(&bytes.len())
                && bytes.len() == sources.len()
                && u64::from(bytes[0]) == number(e, "opcode")?,
            "invalid TLCS-900/H instruction read extent"
        );
        self.digest.update(number(e, "ordinal")?.to_le_bytes());
        self.digest.update(e.clock.tick.to_le_bytes());
        self.digest.update(pc.to_le_bytes());
        self.digest
            .update(u16::try_from(number(e, "sr")?)?.to_le_bytes());
        self.digest.update([u8::try_from(number(e, "f_dash")?)?]);
        for bank in 0..4 {
            for reg in ["xwa", "xbc", "xde", "xhl"] {
                self.digest
                    .update(u32::try_from(number(e, &format!("{reg}{bank}"))?)?.to_le_bytes());
            }
        }
        for reg in ["xix", "xiy", "xiz", "xsp"] {
            self.digest
                .update(u32::try_from(number(e, reg)?)?.to_le_bytes());
        }
        self.digest.update([bytes.len() as u8]);
        for (i, (&b, &s)) in bytes.iter().zip(&sources).enumerate() {
            let address = (pc + i as u32) & 0xffffff;
            let valid = match s {
                0 => !(0x4000..=0x7fff).contains(&address) && address < 0xff0000,
                1 => cartridge_offset(address).is_some(),
                2 => {
                    b == 255
                        && (matches!(address, 0x220000 | 0x230000)
                            || (matches!(address, 0x220001 | 0x230001)
                                && i > 0
                                && sources[i - 1] == 2))
                }
                3 => (0x4000..=0x7fff).contains(&address),
                4 => address >= 0xff0000,
                _ => false,
            };
            ensure!(
                valid,
                "invalid native TLCS memory service at {address:#08x}"
            );
            self.digest.update([b, s]);
        }
        self.rows += 1;
        self.bytes += bytes.len() as u64;
        Ok(())
    }
}

fn registers(e: &EventEnvelope) -> Result<Value> {
    let mut values = serde_json::Map::new();
    for key in ["sr", "f_dash", "xix", "xiy", "xiz", "xsp"] {
        values.insert(key.to_owned(), json!(number(e, key)?));
    }
    for bank in 0..4 {
        for name in ["xwa", "xbc", "xde", "xhl"] {
            let key = format!("{name}{bank}");
            values.insert(key.clone(), json!(number(e, &key)?));
        }
    }
    Ok(Value::Object(values))
}

/// Look up a dispatch and its observed successor, with source classification for every byte.
pub fn lookup(dir: &Path, digest: &str, rom: &Path, ordinal: u64) -> Result<Value> {
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    ensure!(
        checked
            .manifest
            .request
            .event_classes
            .iter()
            .any(|c| c.id == ROW),
        "TLCS consumed-byte archive required"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(rom, 4 << 20)?;
    let sha = hex::encode(Sha256::digest(&image));
    let media = &checked.manifest.runtime.content;
    ensure!(
        image.len() >= 0x30
            && media.bytes == image.len() as u64
            && media.sha256.as_ref() == Some(&sha),
        "NGP cartridge SHA or length differs"
    );
    let mut selected = None;
    let mut successor = None;
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let position = number(e, "ordinal")?;
        if position == ordinal {
            let pc = u32::try_from(number(e, "pc")?)?;
            let sr = u16::try_from(number(e, "sr")?)?;
            let bytes = field(e, "program_bytes")?;
            let codes = field(e, "program_sources")?;
            let mut services = Vec::new();
            for (i, (&b, &source)) in bytes.iter().zip(&codes).enumerate() {
                let a = (pc + i as u32) & 0xffffff;
                let mut lane = json!({"address":a,"value":b});
                lane["source"] = json!(match source {
                    0 => "other_or_unmapped",
                    1 => {
                        let offset =
                            cartridge_offset(a).context("cartridge address outside map")?;
                        let original = image
                            .get(offset as usize)
                            .context("cartridge byte exceeds original image")?;
                        lane["offset"] = json!(offset);
                        lane["original_byte"] = json!(original);
                        lane["matches_original"] = json!(*original == b);
                        "cartridge_backing"
                    }
                    2 => "flash_status",
                    3 => "work_ram",
                    4 => "hle_bios",
                    _ => anyhow::bail!("unknown TLCS memory service"),
                });
                services.push(lane);
            }
            selected = Some(
                json!({"ordinal":ordinal,"tick":e.clock.tick,"pc":pc,"sr":sr,"registers":registers(e)?,"services":services,
                "typed":super::tlcs900h_decode::decode(&bytes,pc,sr)?}),
            );
        } else if position.checked_sub(1) == Some(ordinal) {
            successor = Some(json!({"ordinal":position,"tick":e.clock.tick,"pc":number(e,"pc")?, "registers":registers(e)?}));
        }
        Ok(())
    })?
    .receipt;
    Ok(
        json!({"manifest_sha256":trace.manifest_sha256,"media_sha256":sha,"instruction_records":trace.instruction_records,
        "dispatch":selected.context("TLCS ordinal absent")?,"next_dispatch":successor}),
    )
}
