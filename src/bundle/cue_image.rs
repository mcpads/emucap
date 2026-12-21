use crate::{cue, path_safety};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};

pub(super) fn verified_descriptor(
    cue_path: &Path,
    expected_sha: &str,
    expected_bytes: u64,
) -> Result<(cue::CueGraphIdentity, Vec<u8>)> {
    let graph = cue::mednafen_graph_identity(cue_path)?;
    ensure!(
        graph.sha256 == expected_sha && graph.size == expected_bytes,
        "disc graph differs from recorded media"
    );
    let descriptor = path_safety::read_bounded_regular_file_no_follow(cue_path, 65535)?;
    ensure!(
        hex::encode(Sha256::digest(&descriptor)) == graph.files[0].sha256,
        "CUE changed since graph verification"
    );
    Ok((graph, descriptor))
}

pub(super) fn read_sector<'a>(
    reader: &mut impl Read,
    hash: &mut Sha256,
    buffer: &'a mut [u8],
) -> Result<&'a [u8]> {
    reader.read_exact(buffer)?;
    hash.update(&*buffer);
    if buffer.len() == 2352 {
        ensure!(
            buffer[0] == 0 && buffer[1..11] == [0xff; 10] && buffer[11] == 0 && buffer[15] == 1,
            "invalid MODE1/2352 data sector"
        );
        Ok(&buffer[16..2064])
    } else {
        Ok(buffer)
    }
}

pub(super) struct Mode1Track {
    pub name: String,
    pub stride: u32,
    pub index01: u32,
}
pub(super) fn mode1_track(cue_path: &Path, descriptor: &[u8]) -> Result<Mode1Track> {
    let text = crate::media_graph::descriptor_text(descriptor, "CUE")?;
    let mut file = None;
    let mut stride = None;
    let mut selected = None;
    let mut track_seen = false;
    let mut data_seen = false;
    let mut names = std::collections::HashSet::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let key = line.split_whitespace().next().unwrap().to_ascii_uppercase();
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
                    t.len() == 3
                        && t[2].eq_ignore_ascii_case("BINARY")
                        && names.insert(t[1].clone()),
                    "expected one binary file per track"
                );
                file = Some(t[1].clone());
                stride = None;
                track_seen = false;
            }
            "TRACK" => {
                ensure!(
                    t.len() == 3 && file.is_some() && !track_seen,
                    "expected one track per file"
                );
                track_seen = true;
                stride = match t[2].to_ascii_uppercase().as_str() {
                    "AUDIO" => None,
                    "MODE1/2048" => Some(2048),
                    "MODE1/2352" => Some(2352),
                    _ => anyhow::bail!("unsupported data track sector type"),
                };
                ensure!(stride.is_none() || !data_seen, "ambiguous data tracks");
                data_seen |= stride.is_some();
            }
            "INDEX" if stride.is_some() && t.get(1).is_some_and(|x| x == "01") => {
                ensure!(
                    t.len() == 3 && selected.is_none(),
                    "ambiguous data INDEX 01"
                );
                let parts: Vec<_> = t[2]
                    .split(':')
                    .map(str::parse::<u32>)
                    .collect::<Result<_, _>>()?;
                ensure!(
                    parts.len() == 3 && parts[0] < 100 && parts[1] < 60 && parts[2] < 75,
                    "invalid INDEX 01 position"
                );
                selected = Some(Mode1Track {
                    name: file.clone().unwrap(),
                    stride: stride.unwrap(),
                    index01: (parts[0] * 60 + parts[1]) * 75 + parts[2],
                });
            }
            "PREGAP" | "POSTGAP" if stride.is_some() => {
                anyhow::bail!("unsupported synthetic data-track gap")
            }
            _ => {}
        }
    }
    selected.context("no unique MODE1 data track with INDEX 01")
}
