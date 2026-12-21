//! Read one SHA-256-pinned raw XISO and its root default.xbe.
use crate::path_safety;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

const SECTOR: u64 = 2048;
const DESCRIPTOR: u64 = 32 * SECTOR;
const MAGIC: &[u8] = b"MICROSOFT*XBOX*MEDIA";

pub(super) fn word(b: &[u8], n: usize) -> u32 {
    u32::from_le_bytes(b[n..n + 4].try_into().unwrap())
}

fn read_at(f: &mut File, start: u64, size: usize) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(start))?;
    let mut bytes = vec![0; size];
    f.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn executable(root: &[u8], limit: u64) -> Result<(u64, usize)> {
    let mut pending = vec![0usize];
    let mut visited = BTreeSet::new();
    let mut result = None;
    while let Some(i) = pending.pop() {
        ensure!(visited.insert(i), "cycle or shared XDVDFS entry");
        let h = root.get(i..i + 14).context("truncated XDVDFS entry")?;
        let name = root
            .get(i + 14..i + 14 + usize::from(h[13]))
            .context("truncated XDVDFS name")?;
        if name.eq_ignore_ascii_case(b"default.xbe") {
            let base = u64::from(word(h, 4)) * SECTOR;
            let size = word(h, 8) as usize;
            ensure!(result.is_none(), "ambiguous default.xbe");
            ensure!(
                h[12] & 0x10 == 0
                    && (0x128..=128 << 20).contains(&size)
                    && base + size as u64 <= limit,
                "invalid default.xbe extent"
            );
            result = Some((base, size));
        }
        for loc in [0usize, 2] {
            let child = u16::from_le_bytes(h[loc..loc + 2].try_into()?);
            if child != 0 {
                pending.push(usize::from(child) * 4);
            }
        }
    }
    result.context("default.xbe missing from XDVDFS root")
}

pub(super) struct Image {
    pub disc_offset: u64,
    pub xbe: Vec<u8>,
}

impl Image {
    pub fn read(path: &Path, size: u64, expected: &str) -> Result<Self> {
        let mut f = path_safety::open_regular_file_no_follow(path)?;
        ensure!(f.metadata()?.len() == size, "raw disc length mismatch");
        let descriptor = read_at(&mut f, DESCRIPTOR, SECTOR as usize)?;
        ensure!(
            &descriptor[..20] == MAGIC && &descriptor[2028..] == MAGIC,
            "expected raw XISO volume descriptor"
        );
        let root_start = u64::from(word(&descriptor, 20)) * SECTOR;
        let root_len = word(&descriptor, 24) as usize;
        ensure!(
            (14..=16 << 20).contains(&root_len) && root_start + root_len as u64 <= size,
            "invalid root directory extent"
        );
        let root = read_at(&mut f, root_start, root_len)?;
        let (disc_offset, xbe_len) = executable(&root, size)?;
        // Only the executable is retained. Compare the routing metadata with the
        // identical chunks contributing to the digest, even if the file is edited.
        let mut xbe = vec![0; xbe_len];
        let mut buf = vec![0; 1 << 20];
        let mut at = 0;
        let mut hash = Sha256::new();
        f.rewind()?;
        while at < size {
            let count = (size - at).min(buf.len() as u64) as usize;
            f.read_exact(&mut buf[..count])?;
            hash.update(&buf[..count]);
            let overlap = |start: u64, n: usize| {
                let a = at.max(start);
                let b = (at + count as u64).min(start + n as u64);
                (a < b).then(|| {
                    (
                        (a - at) as usize..(b - at) as usize,
                        (a - start) as usize..(b - start) as usize,
                    )
                })
            };
            for (start, bytes) in [
                (DESCRIPTOR, descriptor.as_slice()),
                (root_start, root.as_slice()),
            ] {
                if let Some((src, dst)) = overlap(start, bytes.len()) {
                    ensure!(
                        buf[src] == bytes[dst],
                        "disc directory changed during hashing"
                    );
                }
            }
            if let Some((src, dst)) = overlap(disc_offset, xbe.len()) {
                xbe[dst].copy_from_slice(&buf[src]);
            }
            at += count as u64;
        }
        ensure!(
            hex::encode(hash.finalize()) == expected,
            "raw disc SHA-256 differs from recording"
        );
        Ok(Self { disc_offset, xbe })
    }
}

#[cfg(test)]
#[path = "xbox_xiso_image_tests.rs"]
mod tests;
