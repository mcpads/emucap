//! Primary LoadExec coordinates are optional and expire on native module or restore changes.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ModuleMap {
    entry_pc: u32,
    content_sha256: String,
    content_bytes: u32,
    elf_offset: u32,
    elf_bytes: u32,
    load_bias: u32,
    segments_le: String,
}

impl ModuleMap {
    pub(super) fn from_launch(native: &Value, sha256: &str, bytes: u64) -> Option<Self> {
        let map: Self = serde_json::from_value(native.get("primary_module_map")?.clone()).ok()?;
        if map.content_sha256 != sha256
            || u64::from(map.content_bytes) != bytes
            || native["pc"].as_u64() != Some(u64::from(map.entry_pc))
            || map.elf_bytes == 0
            || map.elf_offset.checked_add(map.elf_bytes)? > map.content_bytes
            || !(40..=2560).contains(&map.segments_le.len())
            || !map.segments_le.len().is_multiple_of(40)
            || !map
                .segments_le
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return None;
        }
        let mut previous = None;
        for row in hex::decode(&map.segments_le).ok()?.as_chunks::<20>().0 {
            let word = |i: usize| u32::from_le_bytes(row[i..i + 4].try_into().unwrap());
            let (i, address, offset, file, memory) =
                (word(0), word(4), word(8), word(12), word(16));
            if i >= 64
                || previous.is_some_and(|p| i <= p)
                || file > memory
                || offset.checked_add(file)? > map.elf_bytes
                || address.checked_add(memory).is_none()
            {
                return None;
            }
            previous = Some(i);
        }
        Some(map)
    }
}
