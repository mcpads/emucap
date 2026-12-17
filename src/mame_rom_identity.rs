//! Canonical identity of ROM regions reported by MAME after the loader has run.
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeRomTable {
    version: u32,
    driver: String,
    system_bios: u32,
    storage_byte_order: String,
    software: Vec<Software>,
    regions: Vec<Region>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Software {
    device: String,
    list: String,
    name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Region {
    tag: String,
    size: u64,
    byte_width: u8,
    byte_order: String,
    sha256: String,
}

pub(crate) fn sha256_text(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn parse(
    raw: &str,
    driver: &str,
    software: Option<(&str, &str)>,
) -> Result<(Value, String), &'static str> {
    let bad = || "native loaded ROM region table differs from launch or is incomplete";
    if raw.len() > 1024 * 1024 {
        return Err(bad());
    }
    let table: NativeRomTable = serde_json::from_str(raw).map_err(|_| bad())?;
    let order = |v: &str| matches!(v, "little" | "big");
    if table.version != 1
        || table.driver != driver
        || !order(&table.storage_byte_order)
        || table.regions.is_empty()
        || table.regions.len() > 4096
        || table.software.len() > 1024
        || table.regions.windows(2).any(|w| w[0].tag >= w[1].tag)
        || table.regions.iter().any(|r| {
            r.tag.is_empty()
                || !matches!(r.byte_width, 1 | 2 | 4 | 8)
                || !order(&r.byte_order)
                || r.size > u32::MAX.into()
                || !sha256_text(&r.sha256)
        })
        || table
            .software
            .windows(2)
            .any(|w| w[0].device >= w[1].device)
        || table
            .software
            .iter()
            .any(|s| s.device.is_empty() || s.list.is_empty() || s.name.is_empty())
        || software.is_some_and(|(list, name)| {
            !table
                .software
                .iter()
                .any(|s| s.list == list && s.name == name)
        })
    {
        return Err(bad());
    }
    let _bios_selection = table.system_bios; // Included verbatim in the native digest, including zero.
    let mut value: Value = serde_json::from_str(raw).map_err(|_| bad())?;
    value.sort_all_objects();
    let bytes = serde_json::to_vec(&value).map_err(|_| bad())?;
    Ok((value, hex::encode(Sha256::digest(bytes))))
}
