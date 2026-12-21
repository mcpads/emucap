//! Compare first Z80 M1 fetches with the original GG/SMS cartridge file.
use anyhow::{ensure, Result};
use serde_json::Value;
use std::path::Path;

pub fn lookup(dir: &Path, digest: &str, rom: &Path, pc: u16) -> Result<Value> {
    super::mesen_cartridge::lookup(dir, digest, rom, pc, true)
}

pub(super) fn image_identity(raw: &[u8]) -> Result<(u64, Option<u8>, u32, u32)> {
    let header = if raw.len() % 0x400 == 512 { 512 } else { 0 };
    let data = &raw[header..];
    ensure!(
        (0x400..=0x400000).contains(&data.len()) && data.len().is_multiple_of(256),
        "invalid SMS cartridge file size"
    );
    let code = data.len() > 0x8000
        && u32::from(u16::from_le_bytes(data[0x7fe6..0x7fe8].try_into()?))
            + u32::from(u16::from_le_bytes(data[0x7fe8..0x7fea].try_into()?))
            == 0x10000;
    if !code {
        // These CRC overrides precede the flat/Sega fallback in SmsConsole::InitCart.
        let mut crc = flate2::Crc::new();
        crc.update(data);
        ensure!(
            !matches!(
                crc.sum(),
                0x77efe84a
                    | 0x06965ed9
                    | 0xf89af3cc
                    | 0x0a77fa5e
                    | 0x445525e2
                    | 0x83f0eede
                    | 0x9195c34c
                    | 0xa05258f5
                    | 0xe316c06d
                    | 0x89b79e77
                    | 0x97d03541
                    | 0x929222c4
                    | 0x18fb98a3
            ),
            "unsupported special SMS mapper"
        );
    }
    let mapper = if code {
        2
    } else if data.len() <= 0xc000 {
        0
    } else {
        1
    };
    Ok((mapper, None, header as u32, data.len() as u32))
}

pub(super) fn verify_offset(mapper: u64, size: u32, offset: u32, addr: u16) -> Result<()> {
    let bus = u32::from(addr);
    let allocation = size.next_power_of_two();
    ensure!(
        addr < 0xc000
            && offset < size
            && offset % allocation.min(0x4000) == bus % allocation.min(0x4000)
            && (mapper != 0 || offset == bus % allocation)
            && (mapper != 1 || addr >= 0x400 || offset == bus),
        "SMS M1 cartridge offset contradicts mapper geometry"
    );
    Ok(())
}

pub(super) fn non_rom_source(
    mapper: u64,
    addr: u16,
    kind: u8,
    size: u32,
    value: u8,
) -> Result<&'static str> {
    Ok(match kind {
        0 => "register_or_open_bus",
        2 if addr >= 0xc000 => "work_ram",
        3 if (mapper == 1 && addr >= 0x8000)
            || (mapper == 2 && (0xa000..0xc000).contains(&addr)) =>
        {
            "cartridge_ram"
        }
        4 if addr < 0xc000 => "bios",
        5 if value == 0 && addr < 0xc000 && !size.is_power_of_two() && {
            let allocation = size.next_power_of_two();
            let highest = if mapper == 0 {
                u32::from(addr) % allocation
            } else if mapper == 1 && addr < 0x400 {
                u32::from(addr)
            } else {
                allocation - 0x4000 + u32::from(addr) % 0x4000
            };
            highest >= size
        } =>
        {
            "loader_padding"
        }
        _ => anyhow::bail!("invalid SMS non-PRG source"),
    })
}

#[cfg(test)]
#[path = "sms_cartridge_fetch_tests.rs"]
mod tests;
