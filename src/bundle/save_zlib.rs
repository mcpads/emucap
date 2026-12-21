use anyhow::{ensure, Result};
use flate2::{Decompress, FlushDecompress, Status};

/// The caller bounds the declared size before validating both compressed and expanded extents.
pub(super) fn inflate(src: &[u8], len: usize) -> Result<Vec<u8>> {
    let mut decoder = Decompress::new(true);
    let mut out = Vec::new();
    // Inflate incrementally. A false declared size must not reserve the entire limit.
    let mut chunk = [0; 32 * 1024];
    loop {
        let before = decoder.total_out();
        let input = decoder.total_in() as usize;
        let status = decoder.decompress(&src[input..], &mut chunk, FlushDecompress::None)?;
        let produced = (decoder.total_out() - before) as usize;
        ensure!(
            decoder.total_out() <= len as u64,
            "oversized save expansion"
        );
        out.extend_from_slice(&chunk[..produced]);
        if status == Status::StreamEnd {
            break;
        }
        ensure!(
            produced > 0 || decoder.total_in() > input as u64,
            "truncated save zlib stream"
        );
    }
    ensure!(
        out.len() == len && decoder.total_in() == src.len() as u64,
        "save zlib extent differs from header"
    );
    Ok(out)
}
