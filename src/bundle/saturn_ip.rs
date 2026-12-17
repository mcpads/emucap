//! Resolve the declared Saturn system-area IP image in the first data track.
use super::cue_image::{read_sector, verified_descriptor};
use super::media_hash::update_exact;
use crate::{cue, path_safety};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    io::{BufReader, Read},
    path::Path,
};

pub(super) const LOAD: u32 = 0x06002000;
pub(super) struct Boot {
    pub data: Vec<u8>,
    pub stride: u32,
    pub track: String,
    pub track_sha: String,
}

impl Boot {
    pub fn word(&self, pc: u32) -> Option<(u64, u16)> {
        // Cached and cache-through regions alias the same Work RAM High.
        let n = match pc {
            LOAD..=0x06009fff => pc - LOAD,
            0x26002000..=0x26009fff => pc - (LOAD | 0x20000000),
            _ => return None,
        };
        let bytes = self.data.get(n as usize..)?.get(..2)?;
        let offset = u64::from(n / 2048) * u64::from(self.stride)
            + (if self.stride == 2352 { 16 } else { 0 })
            + u64::from(n % 2048);
        Some((offset, u16::from_be_bytes(bytes.try_into().ok()?)))
    }
}

fn first_track(cue_path: &Path, descriptor: &[u8]) -> Result<(String, u32)> {
    let text = crate::media_graph::descriptor_text(descriptor, "CUE")?;
    let mut file = None;
    let mut in_first_file = true;
    let mut first_stride = None;
    let mut track_num = 0u8;
    let mut got_index = false;
    let mut shared_audio_needs_index = false;
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        let Some(directive) = line.split_whitespace().next() else {
            continue;
        };
        let key = directive.to_ascii_uppercase();
        if !matches!(
            key.as_str(),
            "FILE" | "TRACK" | "INDEX" | "PREGAP" | "POSTGAP"
        ) {
            continue;
        }
        let t = cue::tokenize_directive(line, cue_path, i + 1)?;
        match key.as_str() {
            "FILE" => {
                ensure!(
                    !shared_audio_needs_index,
                    "shared audio track lacks INDEX 01"
                );
                ensure!(
                    t.len() == 3 && t[2].eq_ignore_ascii_case("BINARY"),
                    "expected binary disc members"
                );
                if file.is_none() {
                    file = Some(t[1].clone())
                } else {
                    ensure!(
                        got_index && file.as_ref() != Some(&t[1]),
                        "ambiguous first data track"
                    );
                    in_first_file = false;
                }
            }
            "TRACK" => {
                ensure!(
                    !shared_audio_needs_index,
                    "shared audio track lacks INDEX 01"
                );
                ensure!(file.is_some() && t.len() == 3, "invalid Saturn CUE track");
                let next = t[1].parse::<u8>()?;
                ensure!(
                    next == track_num.checked_add(1).context("invalid track sequence")?,
                    "expected ordered CUE tracks"
                );
                if next == 1 {
                    first_stride = Some(match t[2].to_ascii_uppercase().as_str() {
                        "MODE1/2048" => 2048,
                        "MODE1/2352" => 2352,
                        _ => anyhow::bail!("expected first track in MODE1"),
                    });
                } else {
                    ensure!(
                        got_index
                            && t[2].eq_ignore_ascii_case("AUDIO")
                            && (!in_first_file || first_stride == Some(2352)),
                        "unsupported later track layout"
                    );
                }
                shared_audio_needs_index = next > 1 && in_first_file;
                track_num = next;
            }
            "INDEX" if in_first_file => {
                ensure!(t.len() == 3 && track_num != 0, "invalid first file index");
                if track_num == 1 {
                    ensure!(
                        !got_index && t[1] == "01" && t[2] == "00:00:00",
                        "expected first INDEX 01 at file start"
                    );
                    got_index = true;
                } else {
                    ensure!(
                        shared_audio_needs_index || t[1] != "01",
                        "duplicate shared INDEX 01"
                    );
                    if t[1] == "01" {
                        shared_audio_needs_index = false
                    }
                    let parts: Vec<_> = t[2]
                        .split(':')
                        .map(str::parse::<u32>)
                        .collect::<Result<_, _>>()?;
                    ensure!(
                        parts.len() == 3
                            && parts[0] < 100
                            && parts[1] < 60
                            && parts[2] < 75
                            && (parts[0] * 60 + parts[1]) * 75 + parts[2] >= 16,
                        "later shared track overlaps system area"
                    );
                }
            }
            "PREGAP" | "POSTGAP" if track_num <= 1 => {
                anyhow::bail!("unsupported synthetic data-track gap")
            }
            _ => {}
        }
    }
    ensure!(
        !shared_audio_needs_index,
        "shared audio track lacks INDEX 01"
    );
    ensure!(got_index, "missing first data INDEX 01");
    Ok((
        file.context("no disc file")?,
        first_stride.context("no data track")?,
    ))
}

pub(super) fn load(cue_path: &Path, sha: &str, size: u64) -> Result<Boot> {
    let (graph, descriptor) = verified_descriptor(cue_path, sha, size)?;
    let (name, stride) = first_track(cue_path, &descriptor)?;
    let member = graph.files[1..]
        .iter()
        .find(|m| m.declared_name == name)
        .context("missing data track from graph")?;
    let mut file = BufReader::new(path_safety::open_regular_member_no_follow(
        cue_path.parent().unwrap_or(Path::new(".")),
        &name,
    )?);
    let mut hash = Sha256::new();
    let mut buf = vec![0; stride as usize];
    let first = read_sector(&mut file, &mut hash, &mut buf)?;
    ensure!(
        first.starts_with(b"SEGA SEGASATURN "),
        "missing Saturn disc identifier"
    );
    let length = u32::from_be_bytes(first[0xe0..0xe4].try_into()?);
    ensure!(
        (0x100..=0x8000).contains(&length) && length.is_multiple_of(2),
        "invalid Saturn IP size"
    );
    let n = length.div_ceil(2048);
    let consumed = u64::from(n) * u64::from(stride);
    ensure!(consumed <= member.size, "Saturn IP exceeds first track");
    let mut data = first.to_vec();
    for _ in 1..n {
        data.extend_from_slice(read_sector(&mut file, &mut hash, &mut buf)?);
    }
    data.truncate(length as usize);
    update_exact(&mut file, &mut hash, member.size - consumed)?;
    ensure!(
        file.read(&mut [0; 1])? == 0 && hex::encode(hash.finalize()) == member.sha256,
        "data track changed since graph verification"
    );
    Ok(Boot {
        data,
        stride,
        track: name,
        track_sha: member.sha256.clone(),
    })
}

#[cfg(test)]
#[path = "saturn_ip_tests.rs"]
mod tests;
