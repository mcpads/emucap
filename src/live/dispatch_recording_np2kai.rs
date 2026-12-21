use super::*;
use crate::bundle::np2kai_reset_stream::{BLOCK, DOMAIN, FRAME};

pub(super) fn emit<const STRIDE: usize, S: Source<STRIDE>>(
    source: &mut S,
    stream: &mut Stream,
    open: Fence,
    parked: Fence,
) -> Result<()> {
    let (close, rows) = source.finish()?;
    if STRIDE != 200
        || close != parked
        || open.frame.checked_add(1) != Some(close.frame)
        || source.frame()? != close.frame
        || open.ordinal.checked_add(rows) != Some(close.ordinal)
        || rows > 400_000
    {
        return Err(protocol("native packed frame or dispatch count differs"));
    }
    let edge = source.reset_edge()?;
    if edge.is_some() != (open.epoch != close.epoch) {
        return Err(protocol("missing or unexpected native reset"));
    }
    let mut header = Vec::with_capacity(192);
    for n in [
        open.frame,
        open.epoch,
        open.ordinal,
        open.tick,
        close.frame,
        close.epoch,
        close.ordinal,
        close.tick,
        rows,
        u64::from(edge.is_some()),
    ]
    .into_iter()
    .chain(edge.into_iter().flatten())
    {
        header.extend(n.to_le_bytes());
    }
    stream.sealed_events = stream
        .events
        .checked_add(2 + rows.div_ceil(32))
        .ok_or_else(|| protocol("native page count overflow"))?;
    stream.event(
        FRAME,
        DOMAIN,
        open.ordinal,
        open.frame,
        json!({"header_le":hex::encode(header)}),
    )?;
    for offset in (0..rows).step_by(32) {
        let n = (rows - offset).min(32);
        let data = source.page(offset, n)?;
        if data.len() != n as usize * STRIDE {
            return Err(protocol("truncated native page"));
        }
        stream.event(
            BLOCK,
            DOMAIN,
            open.ordinal + offset,
            open.frame,
            json!({"rows":n,"rows_le":hex::encode(data)}),
        )?;
        stream.progress("recording");
    }
    stream.frame = close.frame;
    stream.event(
        "frame_completed",
        "frame",
        close.frame,
        open.frame,
        json!({}),
    )?;
    source.clear()?;
    Ok(())
}
