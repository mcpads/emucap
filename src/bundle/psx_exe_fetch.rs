//! Compare a dispatched R3000A word with the original standalone executable's load image.
use super::{
    dispatch_samples::Samples,
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

const HEADER: usize = 0x800;
const RAM_SIZE: u32 = 2 << 20;
const CPU: &str = "psx_cpu_instruction";

struct Text<'a> {
    start: u32,
    bytes: &'a [u8],
}

impl<'a> Text<'a> {
    fn parse(image: &'a [u8]) -> Result<Self> {
        ensure!(
            image.len() >= HEADER && image.starts_with(b"PS-X EXE"),
            "expected a standalone PS-X EXE"
        );
        let start = u32::from_le_bytes(image[0x18..0x1c].try_into()?);
        let len = u32::from_le_bytes(image[0x1c..0x20].try_into()?);
        ensure!(
            len <= RAM_SIZE && image.len() == HEADER + len as usize,
            "invalid PS-X EXE text size"
        );
        Ok(Self {
            start: start & (RAM_SIZE - 1),
            bytes: &image[HEADER..],
        })
    }

    fn ram(pc: u32) -> Option<u32> {
        // Mednafen maps four 2 MiB mirrors in each of these three CPU segments.
        match pc {
            0..=0x007fffff | 0x80000000..=0x807fffff | 0xa0000000..=0xa07fffff => {
                Some(pc & (RAM_SIZE - 1))
            }
            _ => None,
        }
    }

    fn word(&self, pc: u32) -> Option<([u32; 4], u32)> {
        let first = Self::ram(pc)?.wrapping_sub(self.start);
        let mut offsets = [0; 4];
        let mut raw = [0; 4];
        for i in 0..4 {
            let offset = first.wrapping_add(i as u32) & (RAM_SIZE - 1);
            raw[i] = *self.bytes.get(offset as usize)?;
            offsets[i] = HEADER as u32 + offset;
        }
        Some((offsets, u32::from_le_bytes(raw)))
    }
}

#[derive(Serialize)]
pub struct Receipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_dispatch: Option<super::mips_decode::Dispatch>,
    manifest_sha256: String,
    exe_sha256: String,
    instruction_records: u64,
    matching_text_dispatches: u64,
    differing_text_dispatches: u64,
    outside_text_dispatches: u64,
    pc: u32,
    ram_offset: Option<u32>,
    text_file_offset: Option<u32>,
    text_byte_file_offsets: Option<[u32; 4]>,
    text_opcode: Option<u32>,
    matched: Samples,
    differed: Samples,
    outside_text: Samples,
}

pub fn lookup(dir: &Path, digest: &str, exe: &Path, address: u64) -> Result<Receipt> {
    lookup_dispatch(dir, digest, exe, address, None)
}

pub fn lookup_dispatch(
    dir: &Path,
    digest: &str,
    exe: &Path,
    address: u64,
    typed_ordinal: Option<u64>,
) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    ensure!(
        pc & 3 == 0,
        "expected a word-aligned R3000A instruction address"
    );
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let m = &checked.manifest;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest)
            && m.runtime.system == "psx"
            && m.runtime.adapter_id == "mednafen"
            && m.request.event_classes.iter().any(|e| e.id == CPU),
        "expected a digest-bound Mednafen PSX instruction interval"
    );
    let image =
        path_safety::read_bounded_regular_file_no_follow(exe, HEADER as u64 + u64::from(RAM_SIZE))?;
    let exe_sha256 = hex::encode(Sha256::digest(&image));
    ensure!(
        m.runtime.content.bytes == image.len() as u64
            && m.runtime.content.sha256.as_deref() == Some(&exe_sha256),
        "PS-X EXE differs from the primary launch image"
    );
    let text = Text::parse(&image)?;
    let expected = text.word(pc);
    let mut r = Receipt {
        manifest_sha256: checked.manifest_sha256.clone(),
        exe_sha256,
        instruction_records: 0,
        matching_text_dispatches: 0,
        differing_text_dispatches: 0,
        outside_text_dispatches: 0,
        pc,
        ram_offset: Text::ram(pc),
        text_file_offset: expected
            .and_then(|(offsets, _)| (offsets[3] == offsets[0] + 3).then_some(offsets[0])),
        text_byte_file_offsets: expected.map(|w| w.0),
        text_opcode: expected.map(|w| w.1),
        typed_dispatch: None,
        matched: Samples::default(),
        differed: Samples::default(),
        outside_text: Samples::default(),
    };
    let mut selection = super::mips_decode::Selection::new(typed_ordinal, address);
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let observed_pc = u32::try_from(number(e, "pc")?)?;
        let opcode = u32::try_from(number(e, "opcode")?)?;
        let source = text.word(observed_pc);
        selection.observe(e, observed_pc, || {
            let relation = match source {
                Some((_, word)) if word == opcode => "matches_exe_text",
                Some(_) => "differs_from_exe_text",
                None => "outside_exe_text",
            };
            super::mips_decode::psx(observed_pc, opcode, relation)
        })?;
        let samples = match source {
            Some((_, raw)) if raw == opcode => {
                r.matching_text_dispatches += 1;
                &mut r.matched
            }
            Some(_) => {
                r.differing_text_dispatches += 1;
                &mut r.differed
            }
            None => {
                r.outside_text_dispatches += 1;
                &mut r.outside_text
            }
        };
        if observed_pc == pc {
            samples.record(number(e, "ordinal")?, e.clock.tick, opcode);
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified()
            && trace.instruction_records
                == r.matching_text_dispatches
                    + r.differing_text_dispatches
                    + r.outside_text_dispatches,
        "expected all native R3000A dispatches"
    );
    r.instruction_records = trace.instruction_records;
    r.typed_dispatch = selection.finish()?;
    Ok(r)
}

#[cfg(test)]
#[path = "psx_exe_fetch_tests.rs"]
mod tests;
