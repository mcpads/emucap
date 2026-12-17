//! Lossless EIB1 encoding of the already sealed MAME 96-byte dispatch page.
#[path = "burst.rs"]
pub(super) mod burst;
use crate::live::dispatch_recording::{self as archive, Result};
const CELLS: usize = 21;

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 128 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub(super) fn encode(raw: &[u8], first: u64, count: usize) -> Result<Vec<u8>> {
    // Even if all 21 cells change, 128 rows fit in the EIB1 byte bound.
    if !(1..=128).contains(&count) || raw.len() != 96 * count {
        return Err(archive::protocol("incomplete MAME packed page"));
    }
    let mut out = Vec::with_capacity(24 + count * 16);
    out.extend_from_slice(b"EIB1");
    out.extend_from_slice(&(CELLS as u16).to_le_bytes());
    out.extend_from_slice(&(count as u16).to_le_bytes());
    out.extend_from_slice(&first.to_le_bytes());
    let mut previous = [0u32; CELLS];
    let mut last_tick = 0;
    for (index, row) in raw.as_chunks::<96>().0.iter().enumerate() {
        let ordinal = u64::from_le_bytes(row[..8].try_into().unwrap());
        let tick = u64::from_le_bytes(row[8..16].try_into().unwrap());
        if first.checked_add(index as u64) != Some(ordinal) || tick < last_tick {
            return Err(archive::protocol("MAME packed dispatch coordinate differs"));
        }
        let mut cells = [0u32; CELLS];
        cells[0] = u32::from_le_bytes(row[16..20].try_into().unwrap());
        cells[1] = u16::from_le_bytes(row[20..22].try_into().unwrap()).into();
        cells[2] = u16::from_le_bytes(row[22..24].try_into().unwrap()).into();
        for (dst, word) in cells[3..].iter_mut().zip(row[24..].as_chunks::<4>().0) {
            *dst = u32::from_le_bytes(*word);
        }
        if index == 0 {
            out.extend_from_slice(&tick.to_le_bytes());
            for cell in cells {
                out.extend_from_slice(&cell.to_le_bytes());
            }
        } else {
            varint(tick - last_tick, &mut out);
            varint(
                cells
                    .iter()
                    .zip(previous)
                    .filter(|(a, b)| **a != *b)
                    .count() as u64,
                &mut out,
            );
            let mut next = 0;
            for (cell, (new, old)) in cells.iter().zip(previous).enumerate() {
                if *new != old {
                    varint((cell - next) as u64, &mut out);
                    varint(u64::from(new ^ old), &mut out);
                    next = cell + 1;
                }
            }
        }
        previous = cells;
        last_tick = tick;
    }
    Ok(out)
}

/// Reserve a new, bounded exchange in the generation-private MAME directory.
/// The reader keeps the same descriptor across the host RPC and releases the member on every exit.
pub(super) struct FrameTransfer {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl FrameTransfer {
    pub(super) fn reserve() -> Result<Self> {
        let path = std::env::var_os("EMUCAP_NEO_FRAME_TRANSFER")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| archive::protocol("no managed MAME transfer"))?;
        Self::at(path)
    }

    pub(super) fn ready_marker(&self) -> Result<Self> {
        let mut path = self.path.clone().into_os_string();
        path.push(".ready");
        Self::at(path.into())
    }

    fn at(path: std::path::PathBuf) -> Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(archive::protocol)?;
        Ok(Self { path, file })
    }

    pub(super) fn reader(&self) -> Result<std::fs::File> {
        self.file.try_clone().map_err(archive::protocol)
    }

    pub(super) fn read(self, count: u64) -> Result<Vec<u8>> {
        use std::io::Read;
        let size = usize::try_from(count)
            .ok()
            .filter(|n| *n <= 131072)
            .ok_or_else(|| archive::protocol("oversized MAME transfer"))?
            * 192;
        if self.file.metadata().map_err(archive::protocol)?.len() != size as u64 {
            return Err(archive::protocol(
                "MAME bulk member length differs from sealed count",
            ));
        }
        let mut encoded = Vec::with_capacity(size);
        (&self.file)
            .take(size as u64 + 1)
            .read_to_end(&mut encoded)
            .map_err(archive::protocol)?;
        if encoded.len() != size {
            return Err(archive::protocol("MAME bulk member changed size"));
        }
        hex::decode(encoded).map_err(archive::protocol)
    }
}
impl Drop for FrameTransfer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
#[path = "blocks_tests.rs"]
mod tests;
