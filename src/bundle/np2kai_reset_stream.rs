//! Bounded native PC-98 campaign stream. Each frame has independently sampled CPU fences.
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Read;

pub const BLOCK: &str = "pc98_np2kai_reset_dispatch_page";
pub const FRAME: &str = "pc98_np2kai_reset_frame";
pub const DOMAIN: &str = "np2kai.decoder_ordinal";

pub const FIRMWARE: &str = "476042f88dceef7ee63875d1f976809f0a2081c087166208288e53583ded2744";

pub const PATCHSET: &str = "231a3d15039e36227e209c7429495253bbaa0ad198b29378e3605c0245509233";

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub frames: u64,
    pub instructions: u64,
    pub empty_frames: u64,
    pub reset_edges: Vec<[u64; 14]>,
    pub closing: [u64; 4],
    pub stream_sha256: String,
}

fn words<const N: usize>(r: &mut impl Read, digest: &mut Sha256) -> Result<[u64; N]> {
    let mut result = [0u64; N];
    for value in &mut result {
        let mut raw = [0; 8];
        r.read_exact(&mut raw)?;
        digest.update(raw);
        *value = u64::from_le_bytes(raw);
    }
    Ok(result)
}

fn u32_at(bytes: &[u8], offset: usize) -> u64 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()).into()
}

fn vector(row: &[u8], base: u64) -> Result<()> {
    ensure!(
        u32_at(row, 16) == 0xfff0
            && u32_at(row, 20) == base + 0xfff0
            && u32_at(row, 76) == 0xf000
            && u32_at(row, 100) == base
            && u32_at(row, 172) == 31
            && u32_at(row, 152) == 5
            && row[176..181] == [0xea, 0, 0, 0x80, 0xfd],
        "incorrect first native reset dispatch"
    );
    Ok(())
}

/// The caller supplies the contracted frame extent; EOF or additional frames cannot change it.
pub fn verify(mut input: impl Read, frames: u64) -> Result<Receipt> {
    ensure!(
        (1..=1_000_000).contains(&frames),
        "invalid requested frame extent"
    );
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic)?;
    ensure!(&magic == b"NP2RST01", "not a PC-98 reset-edge stream");
    let mut digest = Sha256::new();
    digest.update(magic);
    verify_part(input, 0, frames, None, &mut digest)
}

pub(super) fn verify_part(
    mut input: impl Read,
    start: u64,
    frames: u64,
    mut previous: Option<[u64; 4]>,
    digest: &mut Sha256,
) -> Result<Receipt> {
    let last = start.checked_add(frames).context("frame extent overflow")?;
    let mut edges = Vec::new();
    let mut empty = 0;
    let mut row = [0; 200];
    for frame in start..last {
        let open: [u64; 4] = words(&mut input, digest)?;
        let close: [u64; 5] = words(&mut input, digest)?;
        let [has_edge] = words(&mut input, digest)?;
        ensure!(
            open[0] == frame
                && close[0] == frame + 1
                && close[4] <= 400_000
                && open[2].checked_add(close[4]) == Some(close[2]),
            "native frame count or ordinal gap"
        );
        if let Some(prior) = previous {
            ensure!(open == prior, "non-contiguous native frame opening");
        } else {
            ensure!(
                open[1] != 0 && open[2..] == [0, 0] && close[4] != 0,
                "invalid cold opening"
            );
        }
        ensure!(has_edge <= 1, "too many hardware resets");
        let edge = if has_edge == 1 {
            let e: [u64; 14] = words(&mut input, digest)?;
            ensure!(
                e[0] == frame
                    && e[2] == open[1]
                    && e[4] == close[1]
                    && e[2].checked_add(1) == Some(e[4])
                    && e[5] == 0
                    && open[2] <= e[9]
                    && e[9].checked_add(1) == Some(e[1])
                    && e[1] < close[2]
                    && open[3] <= e[11]
                    && e[11] <= e[3]
                    && e[6..9] == [0xf000, 0xffff0000, 0xfff0]
                    && e[12] == 0xf0
                    && e[13] <= 255,
                "invalid CPU_RESETREQ coordinate or cause"
            );
            // An untrusted stream cannot allocate unbounded diagnostic history.
            ensure!(edges.len() < 4096, "hardware reset history limit exceeded");
            edges.push(e);
            Some(e)
        } else {
            ensure!(
                open[1] == close[1],
                "missing hardware reset for epoch change"
            );
            None
        };
        let mut tick = open[3];
        for ordinal in open[2]..close[2] {
            input
                .read_exact(&mut row)
                .context("incomplete IA-32 dispatch")?;
            digest.update(row);
            crate::live::ia32_dispatch::validate(&row, ordinal, 3, true)?;
            let actual = u64::from_le_bytes(row[8..16].try_into().unwrap());
            if ordinal == 0 {
                vector(&row, 0xf0000)?;
                ensure!(actual == 0, "cold dispatch clock moved");
            }
            if let Some(e) = edge {
                if ordinal == e[9] {
                    // Scoped to the verified immediate OUT AL form; DX and other I/O widths
                    // need their own decoder/operand witness.
                    ensure!(
                        u32_at(&row, 20) == e[10]
                            && actual <= e[11]
                            && u32_at(&row, 44) & 255 == e[13]
                            && u32_at(&row, 152) == 2
                            && u32_at(&row, 172) == 3
                            && row[176..178] == [0xe6, 0xf0],
                        "reset-port writer instruction, clock or data mismatch"
                    );
                }
                if ordinal == e[1] {
                    ensure!(tick <= e[3], "reset precedes prior dispatch");
                    vector(&row, e[7])?;
                    ensure!(actual == e[5], "first post-reset clock moved");
                    tick = e[5];
                }
            }
            ensure!(
                actual >= tick,
                "instruction clock regressed without scheduler reset"
            );
            tick = actual;
        }
        ensure!(tick <= close[3], "closing fence precedes final instruction");
        previous = Some(close[..4].try_into().unwrap());
        empty += u64::from(close[4] == 0);
    }
    ensure!(
        input.read(&mut [0; 1])? == 0,
        "trailing native campaign data"
    );
    let closing = previous.context("missing closing native fence")?;
    Ok(Receipt {
        frames,
        instructions: closing[2],
        reset_edges: edges,
        empty_frames: empty,
        closing,
        stream_sha256: hex::encode(digest.clone().finalize()),
    })
}

#[cfg(test)]
#[path = "np2kai_reset_stream_tests.rs"]
mod tests;
