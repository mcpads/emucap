//! Pinned CUE graph and the original two-sector PC-FX boot header.
use super::cue_image::{mode1_track as track, read_sector};
use super::media_hash::update_exact;
use crate::path_safety;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::io::{BufReader, Read};
use std::path::Path;

const SECTOR: u64 = 2048;
const RAM: u32 = 2 << 20;
pub(super) struct Boot {
    pub data: Vec<u8>,
    pub start: u32,
    pub entry: u32,
    pub first_sector: u32,
    pub index01: u32,
    pub stride: u32,
    pub track: String,
    pub track_sha: String,
}
impl Boot {
    pub fn word(&self, pc: u32) -> Option<(u64, u16)> {
        let n = pc.checked_sub(self.start)?;
        let word = self.data.get(n as usize..)?.get(..2)?;
        let sector = u64::from(self.index01) + u64::from(self.first_sector) + u64::from(n) / SECTOR;
        let offset = sector * u64::from(self.stride)
            + if self.stride == 2352 { 16 } else { 0 }
            + u64::from(n) % SECTOR;
        Some((offset, u16::from_le_bytes(word.try_into().ok()?)))
    }
}

pub(super) fn load(cue_path: &Path, expected_sha: &str, expected_bytes: u64) -> Result<Boot> {
    let (graph, descriptor) =
        super::cue_image::verified_descriptor(cue_path, expected_sha, expected_bytes)?;
    let t = track(cue_path, &descriptor)?;
    let member = graph.files[1..]
        .iter()
        .find(|m| m.declared_name == t.name)
        .context("data track absent from verified graph")?;
    let mut f = BufReader::new(path_safety::open_regular_member_no_follow(
        cue_path.parent().unwrap_or(Path::new(".")),
        &t.name,
    )?);
    let mut hash = Sha256::new();
    let mut buf = vec![0; t.stride as usize];
    update_exact(
        &mut f,
        &mut hash,
        u64::from(t.index01) * u64::from(t.stride),
    )?;
    ensure!(
        read_sector(&mut f, &mut hash, &mut buf)?.starts_with(b"PC-FX:Hu_CD-ROM"),
        "missing PC-FX boot signature"
    );
    let h = read_sector(&mut f, &mut hash, &mut buf)?;
    let word = |n: usize| u32::from_le_bytes(h[n..n + 4].try_into().unwrap());
    let (first_sector, count, start, entry) = (word(32), word(36), word(40), word(44));
    ensure!(
        first_sector >= 2 && (1..=1024).contains(&count) && start % 2 == 0 && entry % 2 == 0,
        "invalid PC-FX IPL layout"
    );
    let end = start.checked_add(count * 2048).context("IPL exceeds RAM")?;
    ensure!(
        end <= RAM && (start..end).contains(&entry),
        "IPL load or entry outside main RAM"
    );
    ensure!(
        (u64::from(t.index01) + u64::from(first_sector) + u64::from(count)) * u64::from(t.stride)
            <= member.size,
        "IPL extends beyond track"
    );
    update_exact(
        &mut f,
        &mut hash,
        u64::from(first_sector - 2) * u64::from(t.stride),
    )?;
    let mut data = Vec::with_capacity(count as usize * 2048);
    for _ in 0..count {
        data.extend_from_slice(read_sector(&mut f, &mut hash, &mut buf)?);
    }
    let consumed =
        (u64::from(t.index01) + u64::from(first_sector) + u64::from(count)) * u64::from(t.stride);
    update_exact(&mut f, &mut hash, member.size - consumed)?;
    ensure!(
        f.read(&mut [0; 1])? == 0,
        "data track grew since graph verification"
    );
    ensure!(
        hex::encode(hash.finalize()) == member.sha256,
        "data track changed since graph verification"
    );
    Ok(Boot {
        data,
        start,
        entry,
        first_sector,
        index01: t.index01,
        stride: t.stride,
        track: t.name,
        track_sha: member.sha256.clone(),
    })
}

#[cfg(test)]
#[path = "pcfx_ipl_tests.rs"]
mod tests;
