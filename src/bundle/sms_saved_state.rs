//! Inspect the serialized Z80 pre-M1 boundary independently of the debugger callback.
use crate::path_safety::read_bounded_regular_file_no_follow;
use anyhow::{bail, ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::BTreeMap, path::Path};

const MAX_PAYLOAD: usize = 10 * 1024 * 1024 - 1;
const MAX_CARTRIDGE: u64 = 64 * 1024 * 1024 + 512;

#[derive(Serialize)]
pub struct SavedZ80 {
    pub mapper: &'static str,
    #[serde(flatten)]
    pub coordinate: SmsCoordinate,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SmsCoordinate {
    pub model: String,
    pub save_sha256: String,
    pub save_bytes: usize,
    pub content_sha256: String,
    pub cartridge_bytes: u32,
    pub copier_header_bytes: u32,
    pub bios_sha256: String,
    pub repeatable_start: bool,
    pub native_frame: u32,
    pub clock_tick: u64,
    pub pc: u16,
    pub opcode: u8,
    pub prg_offset: u32,
    pub content_offset: u32,
    pub registers: BTreeMap<String, serde_json::Value>,
}

fn take<'a>(src: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (value, rest) = src.split_at_checked(n).context("truncated Mesen save")?;
    *src = rest;
    Ok(value)
}

fn word(src: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(src, 4)?.try_into()?))
}

fn payload(mut src: &[u8]) -> Result<Cow<'_, [u8]>> {
    ensure!(take(&mut src, 3)? == b"MSS", "expected a Mesen save");
    let _build = word(&mut src)?;
    ensure!(
        word(&mut src)? == 4 && word(&mut src)? == 4,
        "expected SMS console MSS v4"
    );
    take(&mut src, 16)?; // Rendered frame size, geometry and display scale.
    let preview = word(&mut src)?;
    take(&mut src, preview as usize)?;
    let name = word(&mut src)?;
    take(&mut src, name as usize)?;
    match take(&mut src, 1)?[0] {
        0 if src.len() <= MAX_PAYLOAD => Ok(Cow::Borrowed(src)),
        1 => {
            let n = word(&mut src)? as usize;
            let compressed = word(&mut src)? as usize;
            ensure!(
                n <= MAX_PAYLOAD && compressed <= MAX_PAYLOAD && compressed == src.len(),
                "invalid Mesen compressed save extent"
            );
            Ok(Cow::Owned(super::save_zlib::inflate(src, n)?))
        }
        _ => bail!("unsupported Mesen save payload"),
    }
}

struct Fields<'a>(BTreeMap<&'a str, &'a [u8]>);
impl<'a> Fields<'a> {
    fn parse(mut src: &'a [u8]) -> Result<Self> {
        let mut map = BTreeMap::new();
        while !src.is_empty() {
            let len = src
                .iter()
                .position(|&b| b == 0)
                .context("unterminated Mesen key")?;
            let key = take(&mut src, len + 1)?;
            let key = std::str::from_utf8(&key[..len])?;
            ensure!(
                !key.is_empty() && key.bytes().all(|c| c.is_ascii_graphic()),
                "invalid Mesen key"
            );
            let n = word(&mut src)?;
            let bytes = take(&mut src, n as usize)?;
            if key.starts_with("cpu.")
                || key.starts_with("emucapSms.")
                || key.starts_with("cart.")
                || matches!(
                    key,
                    "vdp.frameCount"
                        | "memoryManager.cartridgeEnabled"
                        | "memoryManager.biosEnabled"
                        | "memoryManager.biosMapper.prgBanks"
                )
            {
                ensure!(
                    map.insert(key, bytes).is_none(),
                    "duplicate Mesen key {key}"
                );
            }
        }
        Ok(Self(map))
    }
    fn field(&self, key: &str) -> Result<&[u8]> {
        self.0
            .get(key)
            .copied()
            .with_context(|| format!("missing Mesen field {key}"))
    }
    fn bytes<const N: usize>(&self, key: &str) -> Result<[u8; N]> {
        self.field(key)?
            .try_into()
            .with_context(|| format!("invalid Mesen field width {key}"))
    }
    fn flag(&self, key: &str) -> Result<bool> {
        match self.bytes(key)? {
            [0] => Ok(false),
            [1] => Ok(true),
            _ => bail!("invalid Mesen boolean {key}"),
        }
    }
    fn registers(&self) -> Result<BTreeMap<String, serde_json::Value>> {
        const REGISTERS: &str = concat!(
            "a flags b c d e h l altA altFlags altB altC altD altE altH altL ",
            "ixh ixl iyh iyl i r im activeIrqs flagsChanged sp wz iff1 iff2 halted nmiLevel nmiPending"
        );
        let mut regs = BTreeMap::new();
        for native in REGISTERS.split_ascii_whitespace() {
            let key = format!("cpu.{native}");
            let value = match native {
                "sp" | "wz" => u16::from_le_bytes(self.bytes(&key)?).into(),
                "iff1" | "iff2" | "halted" | "nmiLevel" | "nmiPending" => self.flag(&key)?.into(),
                _ => self.bytes::<1>(&key)?[0].into(),
            };
            let mut name = String::new();
            for c in native.chars() {
                if c.is_ascii_uppercase() {
                    name.push('_');
                }
                name.push(c.to_ascii_lowercase());
            }
            regs.insert(name, value);
        }
        Ok(regs)
    }

    fn digest(&self, key: &str) -> Result<String> {
        let s = std::str::from_utf8(self.field(key)?)?;
        ensure!(
            super::publish::valid_hex_digest(s, 32) && !s.bytes().any(|b| b.is_ascii_uppercase()),
            "invalid Mesen digest {key}"
        );
        Ok(s.to_owned())
    }
}

/// Follow the mapper selection and address wrapping of the pinned SmsConsole and SmsMemoryManager.
fn mapped_prg(prg: &[u8], f: &Fields, model: &str, pc: u16) -> Result<(&'static str, usize)> {
    let pc = usize::from(pc);
    ensure!(
        prg.len() >= 256 && pc < 0xc000 && f.flag("memoryManager.cartridgeEnabled")?,
        "Z80 PC is outside the enabled cartridge"
    );
    let bios_overlay = model == "gg"
        && pc < 0x400
        && f.flag("memoryManager.biosEnabled")?
        && f.0.contains_key("memoryManager.biosMapper.prgBanks");
    ensure!(!bios_overlay, "Game Gear boot ROM supplies the saved PC");
    let codemasters = prg.len() > 0x8000 && {
        let sum = u16::from_le_bytes(prg[0x7fe6..0x7fe8].try_into()?);
        let complement = u16::from_le_bytes(prg[0x7fe8..0x7fea].try_into()?);
        u32::from(sum) + u32::from(complement) == 0x10000
    };
    let mut crc = flate2::Crc::new();
    crc.update(prg);
    let mapper = if codemasters {
        "codemasters"
    } else {
        match crc.sum() {
            0x77efe84a | 0x06965ed9 | 0xf89af3cc | 0x0a77fa5e | 0x445525e2 | 0x83f0eede
            | 0x9195c34c | 0xa05258f5 => "msx",
            0xe316c06d => "nemesis",
            0x89b79e77 | 0x97d03541 | 0x929222c4 | 0x18fb98a3 => "korean",
            _ if prg.len() <= 0xc000 => "linear",
            _ => "sega",
        }
    };
    let address = match mapper {
        "codemasters" | "sega" => {
            let banks = f.bytes::<3>("cart.prgBanks")?;
            if mapper == "sega" {
                let ram = f.bytes::<2>("cart.ramEnabled")?;
                ensure!(
                    ram[0] == 0 || pc < 0x8000,
                    "Sega cartridge RAM supplies the saved PC"
                );
            } else {
                ensure!(
                    banks[1] & 0x80 == 0 || pc < 0xa000,
                    "Codemasters RAM supplies the saved PC"
                );
            }
            if mapper == "sega" && pc < 0x400 {
                pc
            } else {
                usize::from(banks[pc / 0x4000]) * 0x4000 + pc % 0x4000
            }
        }
        "korean" if pc >= 0x8000 => {
            usize::from(f.bytes::<1>("cart.prgBank")?[0]) * 0x4000 + pc % 0x4000
        }
        "msx" | "nemesis" if pc >= 0x4000 => {
            let banks = f.bytes::<4>("cart.prgBanks")?;
            usize::from(banks[(pc - 0x4000) / 0x2000]) * 0x2000 + pc % 0x2000
        }
        "nemesis" if pc < 0x2000 => {
            prg.len()
                .checked_sub(0x2000)
                .context("short Nemesis cartridge")?
                + pc
        }
        _ => pc,
    };
    Ok((mapper, address % prg.len().next_power_of_two()))
}

impl SmsCoordinate {
    pub fn from_save(save: &[u8]) -> Result<Self> {
        let data = payload(save)?;
        Self::from_fields(save, &Fields::parse(&data)?)
    }
    fn from_fields(save: &[u8], f: &Fields) -> Result<Self> {
        ensure!(
            f.flag("emucapSms.preOpcode")?,
            "save was captured outside the Z80 pre-opcode boundary"
        );
        let model = match f.bytes("emucapSms.model")? {
            [0] => "sms",
            [1] => "gg",
            _ => bail!("unsupported SMS-family model"),
        };
        let size = u32::from_le_bytes(f.bytes("emucapSms.cartridgeBytes")?);
        let header = u32::from_le_bytes(f.bytes("emucapSms.copierHeaderBytes")?);
        let prg_offset = u32::from_le_bytes(f.bytes("emucapSms.prgOffset")?);
        let pc = u16::from_le_bytes(f.bytes("cpu.pc")?);
        let content_offset = prg_offset
            .checked_add(header)
            .context("unmapped saved Z80 address")?;
        ensure!(
            header == if size % 1024 == 512 { 512 } else { 0 }
                && content_offset < size
                && pc < 0xc000,
            "saved Z80 PC does not resolve to cartridge data"
        );
        let content_sha256 = f.digest("emucapSms.cartridgeSha256")?;
        ensure!(u64::from(size) <= MAX_CARTRIDGE, "invalid cartridge size");
        let opcode = f.bytes::<1>("emucapSms.opcode")?[0];
        let registers = f.registers()?;
        Ok(Self {
            model: model.to_owned(),
            save_sha256: hex::encode(Sha256::digest(save)),
            save_bytes: save.len(),
            cartridge_bytes: size,
            copier_header_bytes: header,
            content_sha256,
            bios_sha256: f.digest("emucapSms.biosSha256")?,
            repeatable_start: f.flag("emucapSms.repeatableStart")?,
            native_frame: u32::from_le_bytes(f.bytes("vdp.frameCount")?),
            clock_tick: u64::from_le_bytes(f.bytes("cpu.cycleCount")?),
            pc,
            opcode,
            prg_offset,
            content_offset,
            registers,
        })
    }
}

impl SavedZ80 {
    pub fn from_images(save: &[u8], image: &[u8]) -> Result<Self> {
        let data = payload(save)?;
        let fields = Fields::parse(&data)?;
        let coordinate = SmsCoordinate::from_fields(save, &fields)?;
        ensure!(
            coordinate.cartridge_bytes as usize == image.len()
                && coordinate.content_sha256 == hex::encode(Sha256::digest(image)),
            "saved Z80 cartridge digest or length differs"
        );
        let prg = &image[coordinate.copier_header_bytes as usize..];
        let (mapper, offset) = mapped_prg(prg, &fields, &coordinate.model, coordinate.pc)?;
        ensure!(
            offset == coordinate.prg_offset as usize
                && image.get(coordinate.content_offset as usize) == Some(&coordinate.opcode),
            "saved Z80 mapper offset or opcode byte differs from cartridge"
        );
        Ok(Self { mapper, coordinate })
    }
}

pub fn inspect(save: &Path, rom: &Path) -> Result<SavedZ80> {
    let save = read_bounded_regular_file_no_follow(save, 64 * 1024 * 1024)?;
    let image = read_bounded_regular_file_no_follow(rom, MAX_CARTRIDGE)?;
    SavedZ80::from_images(&save, &image)
}
