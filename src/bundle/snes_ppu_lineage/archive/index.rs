//! A portable index lists only the authenticated manifest pins and the
//! original frame interval. Source paths are local hints for replay, and
//! restore never interprets an archive-provided path as a filesystem name.
use super::super::campaign::extend_chain;
use crate::bundle::instruction_campaign::{read_row, Scope, WindowRef};
use anyhow::{ensure, Context, Result};
use std::{io::BufRead, path::Path};

pub(super) const INDEX: &str = "campaign.jsonl";
pub(super) const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_WINDOWS: usize = 65_536;

pub(super) fn directory(i: usize) -> String {
    format!("window-{i:05}")
}

pub(super) struct Index {
    pub bytes: Vec<u8>,
    pub pins: Vec<String>,
    pub scope: Scope,
}

pub(super) fn read(
    input: &mut impl BufRead,
    chain_sha256: &str,
    mut source: impl FnMut(&Path) -> Result<()>,
) -> Result<Index> {
    let scope: Scope = serde_json::from_slice(&read_row(input)?.context("empty campaign index")?)?;
    ensure!(scope.f_start < scope.f_end, "empty campaign scope");
    let mut bytes = serde_json::to_vec(&scope)?;
    bytes.push(b'\n');
    let mut chain = [0u8; 32];
    let mut pins = Vec::new();
    while let Some(row) = read_row(input)? {
        let mut reference: WindowRef = serde_json::from_slice(&row)?;
        ensure!(
            pins.len() < MAX_WINDOWS && (pins.len() as u64) < scope.f_end - scope.f_start,
            "too many windows for SNES campaign archive"
        );
        chain = extend_chain(chain, &reference.manifest_sha256)?;
        source(&reference.bundle_path)?;
        reference.bundle_path = directory(pins.len()).into();
        serde_json::to_writer(&mut bytes, &reference)?;
        bytes.push(b'\n');
        ensure!(
            bytes.len() as u64 <= MAX_INDEX_BYTES,
            "campaign archive index too large"
        );
        pins.push(reference.manifest_sha256);
    }
    ensure!(
        !pins.is_empty() && hex::encode(chain) == chain_sha256,
        "lineage campaign manifest chain differs"
    );
    Ok(Index { bytes, pins, scope })
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
