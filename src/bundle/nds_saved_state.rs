//! Parked scheduler and interpreter pipelines from a managed DeSmuME v12 state.
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::BTreeMap};

pub const MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SavedCpu {
    pub pc: u32,
    pub opcode: u32,
    pub next_instruction: u32,
    pub cpsr: u32,
    pub registers: [u32; 16],
    /// Covers the full serialized CPU section, including inactive banks and wait state.
    pub cpu_chunk_sha256: String,
}

impl SavedCpu {
    pub fn width(&self) -> u32 {
        if self.cpsr & 32 == 0 {
            4
        } else {
            2
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SchedulerBoundary {
    pub content_sha256: String,
    pub firmware_manifest_sha256: String,
    pub cartridge_bytes: u32,
    pub scheduler_tick: u64,
    pub arm9_tick: u64,
    pub arm7_tick: u64,
    pub arm9: SavedCpu,
    pub arm7: SavedCpu,
}

fn take<'a>(src: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (v, rest) = src
        .split_at_checked(n)
        .context("truncated NDS save field")?;
    *src = rest;
    Ok(v)
}
fn word(src: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(src, 4)?.try_into()?))
}
fn wide(src: &mut &[u8]) -> Result<u64> {
    Ok(u64::from_le_bytes(take(src, 8)?.try_into()?))
}

fn payload(bytes: &[u8]) -> Result<Cow<'_, [u8]>> {
    let mut src = bytes;
    ensure!(
        take(&mut src, 16)? == b"DeSmuME SState\0\0" && word(&mut src)? == 12,
        "expected DeSmuME v12 save"
    );
    let _build = word(&mut src)?;
    let len = word(&mut src)? as usize;
    let compressed = word(&mut src)?;
    ensure!((1..=MAX_BYTES).contains(&len), "invalid NDS payload size");
    if compressed == u32::MAX {
        ensure!(len == bytes.len(), "invalid uncompressed NDS save length");
        return Ok(Cow::Borrowed(src));
    }
    ensure!(
        compressed as usize == src.len() && src.len() <= MAX_BYTES,
        "invalid compressed NDS save length"
    );
    let out = super::save_zlib::inflate(src, len)?;
    Ok(Cow::Owned(out))
}

struct Fields<'a>(BTreeMap<[u8; 4], (u32, &'a [u8])>);
impl<'a> Fields<'a> {
    fn parse(mut src: &'a [u8]) -> Result<Self> {
        let mut fields = BTreeMap::new();
        while !src.is_empty() {
            let tag = take(&mut src, 4)?.try_into()?;
            let width = word(&mut src)?;
            let count = word(&mut src)?;
            let bytes = width
                .checked_mul(count)
                .context("NDS field length overflow")?;
            let data = take(&mut src, bytes as usize)?;
            ensure!(
                fields.len() < 128 && fields.insert(tag, (width, data)).is_none(),
                "invalid or duplicate NDS field"
            );
        }
        Ok(Self(fields))
    }
    fn get<const N: usize>(&self, tag: [u8; 4], width: u32) -> Result<&[u8; N]> {
        let (w, bytes) = self
            .0
            .get(&tag)
            .context("missing required NDS save field")?;
        ensure!(*w == width, "incorrect NDS field element size");
        Ok((*bytes).try_into()?)
    }
}

fn cpu(bytes: &[u8], id: u8) -> Result<SavedCpu> {
    let fields = Fields::parse(bytes)?;
    let tag = |key: &[u8; 3]| [id, key[0], key[1], key[2]];
    let register = |key| -> Result<u32> { Ok(u32::from_le_bytes(*fields.get(tag(key), 4)?)) };
    let registers = fields.get::<64>(tag(b"REG"), 4)?.as_chunks::<4>().0;
    let state = SavedCpu {
        pc: register(b"INA")?,
        opcode: register(b"INS")?,
        next_instruction: register(b"INN")?,
        cpsr: register(b"CPS")?,
        registers: std::array::from_fn(|i| u32::from_le_bytes(registers[i])),
        cpu_chunk_sha256: hex::encode(Sha256::digest(bytes)),
    };
    ensure!(
        state.pc.is_multiple_of(state.width()) && (state.width() == 4 || state.opcode <= 0xffff),
        "invalid NDS interpreter prefetch"
    );
    Ok(state)
}

impl SchedulerBoundary {
    pub fn from_save(bytes: &[u8]) -> Result<Self> {
        let body = payload(bytes)?;
        let mut src = body.as_ref();
        let mut sections = BTreeMap::new();
        loop {
            let id = word(&mut src)?;
            if id == u32::MAX {
                ensure!(src.is_empty(), "trailing NDS save payload");
                break;
            }
            let len = word(&mut src)?;
            let data = take(&mut src, len as usize)?;
            ensure!(
                sections.len() < 128 && sections.insert(id, data).is_none(),
                "duplicate or excessive NDS save chunks"
            );
        }
        // The pinned managed writer emits these device sections even when a device
        // is idle. The native loader otherwise permits omitted input sections.
        for id in [
            1, 2, 3, 4, 5, 51, 60, 61, 7, 8, 81, 90, 91, 100, 101, 111, 120, 130, 140, 150, 160,
            170, 180,
        ] {
            ensure!(
                sections.contains_key(&id),
                "missing NDS device section {id}"
            );
        }
        let section = |id| {
            sections
                .get(&id)
                .copied()
                .context("missing NDS save section")
        };
        let mut scheduler = section(51)?;
        ensure!(
            word(&mut scheduler)? == 4,
            "unsupported NDS scheduler state"
        );
        let info = Fields::parse(section(130)?)?;
        let digest = |tag| -> Result<String> {
            let hex = info.get::<64>(tag, 1)?;
            ensure!(
                hex.iter()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)),
                "missing managed NDS media or firmware identity"
            );
            Ok(std::str::from_utf8(hex)?.into())
        };
        Ok(Self {
            content_sha256: digest(*b"ECAR")?,
            firmware_manifest_sha256: digest(*b"EFWM")?,
            cartridge_bytes: u32::from_le_bytes(*info.get(*b"GRSZ", 1)?),
            scheduler_tick: wide(&mut scheduler)?,
            arm9_tick: wide(&mut scheduler)?,
            arm7_tick: wide(&mut scheduler)?,
            arm9: cpu(section(1)?, b'9')?,
            arm7: cpu(section(2)?, b'7')?,
        })
    }
}
