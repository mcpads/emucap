//! Parked V30MZ state and the cartridge byte mapped at CS:IP before any interrupt service.
use super::{mednafen_fetch::wswan_file_offset, mednafen_saved_fields::NativeFields};
use crate::path_safety::read_bounded_regular_file_no_follow;
use anyhow::{bail, ensure, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Serialize)]
pub struct ParkedV30 {
    pub source_phase: &'static str,
    pub source_frame: u64,
    pub source_clock_tick: u64,
    pub local_tick: u32,
    pub remaining_cycles: i32,
    pub halted: bool,
    pub rep_refetch: bool,
    pub pc: u32,
    pub ip: u16,
    pub flags: u16,
    pub regs: [u16; 8],
    pub segments: [u16; 4],
    pub banks: [u8; 4],
    pub mapped_content_offset: Option<u64>,
    pub mapped_cartridge_byte: Option<u8>,
    pub keypad_selector: u8,
    pub keypad_latch: u8,
    pub save_sha256: String,
    pub save_bytes: usize,
    pub content_sha256: String,
    pub content_md5: String,
}

fn words<const N: usize>(fields: &NativeFields, key: &[u8]) -> Result<[u16; N]> {
    let bytes = fields.field(b"V30", key)?;
    ensure!(bytes.len() == 2 * N, "invalid V30MZ register array");
    let mut result = [0; N];
    for (dest, &pair) in result.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *dest = if fields.big_endian {
            u16::from_be_bytes(pair)
        } else {
            u16::from_le_bytes(pair)
        };
    }
    Ok(result)
}

pub fn inspect(save: &Path, rom: &Path) -> Result<ParkedV30> {
    let save = read_bounded_regular_file_no_follow(save, 512 << 20)?;
    let rom = read_bounded_regular_file_no_follow(rom, 64 << 20)?;
    ensure!(rom.len() >= 65536, "short WonderSwan cartridge");
    decode(&save, Some(&rom))
}

pub(super) fn decode(save: &[u8], rom: Option<&[u8]>) -> Result<ParkedV30> {
    let fields = NativeFields::read(save, &[b"V30", b"MEMR", b"GFX"])?;
    let w = fields.wrapper;
    ensure!(
        w.len() >= 152 && w[8..24] == *b"wswan\0\0\0\0\0\0\0\0\0\0\0",
        "missing WonderSwan save origin"
    );
    let phase = match &w[..8] {
        b"ECHWSCPU" => "cpu",
        b"ECHWSFRM" => "frame",
        _ => bail!("unmarked WonderSwan save"),
    };
    let origin = fields.bound_origin(save, rom, "WonderSwan")?;
    let regs = words(&fields, b"regs")?;
    let segments: [u16; 4] = words(&fields, b"sregs")?;
    let ip = fields.scalar(b"V30", b"IP", 2)? as u16;
    let pc = ((u32::from(segments[1]) << 4) + u32::from(ip)) & 0xfffff;
    let banks: [u8; 4] = fields.field(b"MEMR", b"BankSelector")?.try_into()?;
    let page = (pc >> 16) as u8;
    let selected = match page {
        2 | 3 => Some(banks[usize::from(page)]),
        4..=15 => Some((banks[0] << 4) | page),
        _ => None,
    };
    let mapped_content_offset = rom.and_then(|bytes| {
        selected.and_then(|bank| wswan_file_offset(pc, bank, bytes.len() as u64))
    });
    let local_tick = fields.scalar(b"V30", b"v30mz_timestamp", 4)? as u32;
    let source_clock_tick = origin.tick;
    ensure!(
        source_clock_tick >= u64::from(local_tick),
        "impossible saved V30MZ clock"
    );
    let flag = |key: &[u8]| -> Result<bool> {
        match fields.field(b"V30", key)? {
            [0] => Ok(false),
            [1] => Ok(true),
            _ => bail!("invalid V30MZ state flag"),
        }
    };
    let pending = flag(b"EmucapRepPending")?;
    let keypad_selector = fields.scalar(b"MEMR", b"ButtonWhich", 1)? as u8;
    let keypad_latch = fields.scalar(b"MEMR", b"ButtonReadLatch", 1)? as u8;
    ensure!(
        keypad_selector < 16 && keypad_latch < 16,
        "invalid saved keypad latch"
    );
    let remaining_cycles = fields.scalar(b"V30", b"ICount", 4)? as u32 as i32;
    let halted = flag(b"InHLT")?;
    let phase_valid = if phase == "cpu" {
        remaining_cycles > 0 && !halted
    } else {
        remaining_cycles <= 0
            && local_tick == 0
            && fields.field(b"GFX", b"weppy")? == [0]
            && fields.field(b"GFX", b"line_frame_complete")? == [1]
    };
    ensure!(
        phase_valid,
        "serialized V30MZ or scanline phase differs from save origin"
    );
    Ok(ParkedV30 {
        source_phase: phase,
        source_frame: origin.frame,
        source_clock_tick,
        local_tick,
        remaining_cycles,
        halted,
        rep_refetch: pending
            && fields.scalar(b"V30", b"EmucapResumeCS", 2)? == u64::from(segments[1])
            && fields.scalar(b"V30", b"EmucapResumeIP", 2)? == u64::from(ip),
        pc,
        ip,
        flags: fields.scalar(b"V30", b"PSW", 2)? as u16,
        regs,
        segments,
        banks,
        mapped_content_offset,
        mapped_cartridge_byte: rom
            .and_then(|bytes| mapped_content_offset.map(|i| bytes[i as usize])),
        keypad_selector,
        keypad_latch,
        save_sha256: hex::encode(Sha256::digest(save)),
        save_bytes: save.len(),
        content_sha256: origin.content_sha256,
        content_md5: origin.content_md5,
    })
}
