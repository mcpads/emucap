use anyhow::Result;
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) fn update_exact(reader: &mut impl Read, hash: &mut Sha256, n: u64) -> Result<()> {
    let mut remaining = n;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let take = remaining.min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..take])?;
        hash.update(&buf[..take]);
        remaining -= take as u64;
    }
    Ok(())
}
