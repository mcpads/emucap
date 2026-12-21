//! Compare the two dispatched boot words with their declared NDS cartridge load ranges.
use super::instruction_trace::verify_window;
use super::nds_instruction_interval::EntryOpcode;
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};

#[derive(Serialize)]
pub struct Comparison {
    entry: EntryOpcode,
    rom_offset: u32,
    load_address: u32,
    segment_bytes: u32,
    file_offset: Option<u64>,
    raw_opcode: Option<u32>,
    matches_image: Option<bool>,
}

impl Comparison {
    fn from_header(header: &[u8], entry: EntryOpcode, bytes: u64) -> Result<Self> {
        let word = |i| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
        let rom_offset = word(0);
        let entry_address = word(4);
        let load_address = word(8);
        let segment_bytes = word(12);
        let width = u32::from(entry.width);
        ensure!(
            entry.pc == entry_address & !1 && width == if entry_address & 1 == 1 { 2 } else { 4 },
            "cartridge header and captured entry PC or mode disagree"
        );
        ensure!(
            u64::from(rom_offset) + u64::from(segment_bytes) <= bytes
                && u64::from(load_address) + u64::from(segment_bytes) <= 1u64 << 32,
            "cartridge load range exceeds the image or address space"
        );
        let file_offset = entry
            .pc
            .checked_sub(load_address)
            .filter(|&delta| u64::from(delta) + u64::from(width) <= u64::from(segment_bytes))
            .map(|delta| u64::from(rom_offset) + u64::from(delta));
        Ok(Self {
            entry,
            rom_offset,
            load_address,
            segment_bytes,
            file_offset,
            raw_opcode: None,
            matches_image: None,
        })
    }
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    arm9: Comparison,
    arm7: Comparison,
}

pub fn compare(bundle: &Path, digest: &str, media: &Path) -> Result<Receipt> {
    let verified = verify_window(bundle, digest, &EventContractRegistry::builtin()?, None)?;
    let receipt = verified.receipt;
    let entries = receipt
        .scheduler
        .and_then(|s| s.direct_entry)
        .context("expected a complete dual-CPU direct cartridge entry recording")?;
    let content = &verified.runtime.content;
    let mut file = path_safety::open_regular_file_no_follow(media)?;
    ensure!(
        file.metadata()?.len() == content.bytes,
        "NDS cartridge size differs from launch"
    );
    let mut header = [0; 64];
    file.read_exact(&mut header)?;
    let mut comparisons = [
        Comparison::from_header(&header[0x20..0x30], entries.arm9, content.bytes)?,
        Comparison::from_header(&header[0x30..0x40], entries.arm7, content.bytes)?,
    ];
    // Hash and sample the same byte stream, including entries that straddle read buffers.
    let mut stream = header.as_slice().chain(file.take(content.bytes));
    let mut hash = Sha256::new();
    let mut raw = [[0; 4]; 2];
    let mut offset = 0u64;
    let mut buffer = [0; 32 * 1024];
    loop {
        let n = stream.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let end = offset
            .checked_add(n as u64)
            .context("NDS file offset overflow")?;
        ensure!(end <= content.bytes, "NDS cartridge grew while reading");
        hash.update(&buffer[..n]);
        for (comparison, data) in comparisons.iter().zip(&mut raw) {
            if let Some(pos) = comparison.file_offset {
                let a = offset.max(pos);
                let b = end.min(pos + u64::from(comparison.entry.width));
                if a < b {
                    data[(a - pos) as usize..(b - pos) as usize]
                        .copy_from_slice(&buffer[(a - offset) as usize..(b - offset) as usize]);
                }
            }
        }
        offset = end;
    }
    let media_sha256 = hex::encode(hash.finalize());
    ensure!(
        offset == content.bytes && content.sha256.as_deref() == Some(&media_sha256),
        "NDS cartridge SHA-256 differs from launch"
    );
    for (comparison, data) in comparisons.iter_mut().zip(raw) {
        if comparison.file_offset.is_some() {
            let opcode = u32::from_le_bytes(data);
            comparison.raw_opcode = Some(opcode);
            comparison.matches_image = Some(opcode == comparison.entry.opcode);
        }
    }
    let [arm9, arm7] = comparisons;
    Ok(Receipt {
        manifest_sha256: receipt.manifest_sha256,
        media_sha256,
        arm9,
        arm7,
    })
}
