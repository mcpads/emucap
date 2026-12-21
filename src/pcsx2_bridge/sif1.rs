//! Bounded SIF1 FIFO observations sampled at a CPU-thread park.
use super::{BridgeResult, Pcsx2BridgeError};
use serde_json::{json, Value};

const ROW_WORDS: usize = 13;
const CAPACITY: usize = 128;

fn invalid() -> Pcsx2BridgeError {
    Pcsx2BridgeError::Protocol("invalid native SIF1 FIFO snapshot".into())
}

fn cpu(words: &[u64]) -> BridgeResult<Value> {
    match words {
        [0, 0, 0, 0] => Ok(Value::Null),
        [next, pc, opcode, tick]
            if *next != 0 && *pc <= u64::from(u32::MAX) && *opcode <= u64::from(u32::MAX) =>
        {
            Ok(json!({"ordinal":next-1,"pc":pc,"opcode":opcode,"tick":tick}))
        }
        _ => Err(invalid()),
    }
}

fn words(payload: &[u8], min: usize, max: usize) -> BridgeResult<Vec<u64>> {
    let (size_bytes, data) = payload.split_at_checked(4).ok_or_else(invalid)?;
    let size = u32::from_le_bytes(size_bytes.try_into().map_err(|_| invalid())?) as usize;
    if size == 0 && data.is_empty() {
        return Err(Pcsx2BridgeError::BadState(
            "SIF1 observation requires an interpreter park".into(),
        ));
    }
    if !(min..=max).contains(&size) || data.len() != size * 8 {
        return Err(invalid());
    }
    let (chunks, _) = data.as_chunks::<8>();
    Ok(chunks.iter().map(|b| u64::from_le_bytes(*b)).collect())
}

pub(super) fn decode(payload: &[u8]) -> BridgeResult<Value> {
    let w = words(payload, 7, 7 + CAPACITY * ROW_WORDS)?;
    if w[1]
        .checked_add(w[2])
        .ok_or_else(invalid)?
        .saturating_sub(128)
        != w[6]
    {
        return Err(invalid());
    }
    channel(1, &w)
}

fn channel(id: usize, w: &[u64]) -> BridgeResult<Value> {
    let [epoch, writes, reads, resident, rp, wp, first] = w[..7] else {
        return Err(invalid());
    };
    let end = writes.checked_add(reads).ok_or_else(invalid)?;
    if epoch == 0
        || resident > 128
        || rp >= 128
        || wp >= 128
        || (rp + resident) % 128 != wp
        || first < end.saturating_sub(128)
        || first > end
        || (end - first) as usize * ROW_WORDS != w.len() - 7
    {
        return Err(invalid());
    }
    let (rows, _) = w[7..].as_chunks::<ROW_WORDS>();
    // Rewind the actual post-transfer FIFO pointers across every retained word.
    let (mut read_slot, mut write_slot, mut occupied) = (rp, wp, resident);
    let (mut pending_writes, mut pending_reads) = (writes, reads);
    for row in rows.iter().rev() {
        match row[0] {
            1 | 2 | 5 if occupied > 0 && pending_writes > 0 => {
                write_slot = (write_slot + 127) % 128;
                if row[2] != write_slot {
                    return Err(invalid());
                }
                occupied -= 1;
                pending_writes -= 1;
            }
            3 | 4 if occupied < 128 && pending_reads > 0 => {
                read_slot = (read_slot + 127) % 128;
                if row[2] != read_slot {
                    return Err(invalid());
                }
                occupied += 1;
                pending_reads -= 1;
            }
            _ => return Err(invalid()),
        }
    }
    let mut latest_writes = [None; CAPACITY];
    let mut events = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        let sequence = first + i as u64;
        let [role, address, slot, word, source_ticket, ..] = *row;
        let write = matches!(role, 1 | 2 | 5);
        if slot >= 128
            || address > u64::from(u32::MAX)
            || word > u64::from(u32::MAX)
            || (matches!(role, 4 | 5) && address != u64::from(u32::MAX))
            || (write && source_ticket != sequence + 1)
            || (!write && source_ticket > sequence)
        {
            return Err(invalid());
        }
        if write {
            latest_writes[slot as usize] = Some(source_ticket);
        } else if latest_writes[slot as usize]
            .take()
            .is_some_and(|known| known != source_ticket)
        {
            return Err(invalid());
        }
        let kind = match (id, role) {
            (0, 1) => "iop_payload_write",
            (0, 2) => "iop_tag_write",
            (0, 3) => "ee_payload_read",
            (0, 4) => "ee_tag_read",
            (0, 5) => "iop_padding_write",
            (1, 1) => "ee_payload_write",
            (1, 2) => "ee_tag_write",
            (1, 3) => "iop_payload_read",
            (1, 4) => "iop_tag_read",
            _ => return Err(invalid()),
        };
        let source = source_ticket.checked_sub(1);
        if let Some(source) = source.filter(|v| !write && *v >= first) {
            let origin = &rows[(source - first) as usize];
            if !matches!(origin[0], 1 | 2 | 5) || origin[2] != slot || origin[3] != word {
                return Err(invalid());
            }
        }
        events.push(json!({"sequence":sequence,"kind":kind,"address":(!matches!(role,4|5)).then_some(address),
            "slot":slot,"word":word,"source_sequence":source,"ee":cpu(&row[5..9])?,"iop":cpu(&row[9..13])?}));
    }
    Ok(
        json!({"format":if id==1 {"pcsx2-sif1-recent-1"} else {"pcsx2-sif0-recent-1"}, "epoch":epoch, "first":first,"next":end,
        "words_written":writes,"words_read":reads,"fifo_words":resident,"read_slot":rp,"write_slot":wp,
        "ee_clock":"pcsx2.ee_interpreter_cycle_q3","iop_clock":"pcsx2.iop_interpreter_cycle",
        "cpu_boundary":"last_observed_decode","events":events}),
    )
}

pub(super) fn duplex(payload: &[u8]) -> BridgeResult<Value> {
    let w = words(payload, 12, 12 + CAPACITY * 15)?;
    let epoch = w[0];
    let next = w[1];
    let first = next.saturating_sub(128);
    if (next - first) as usize * 15 != w.len() - 12 {
        return Err(invalid());
    }
    let mut fifo = [vec![epoch], vec![epoch]];
    let mut local_next = [0u64; 2];
    for (id, rows) in fifo.iter_mut().enumerate() {
        rows.extend_from_slice(&w[2 + 5 * id..7 + 5 * id]);
        rows.push(0);
        local_next[id] = rows[1].checked_add(rows[2]).ok_or_else(invalid)?;
    }
    if local_next[0].checked_add(local_next[1]) != Some(next) {
        return Err(invalid());
    }
    let (edges, _) = w[12..].as_chunks::<15>();
    for edge in edges.iter().rev() {
        let id = usize::try_from(edge[0]).map_err(|_| invalid())?;
        let cursor = local_next.get_mut(id).ok_or_else(invalid)?;
        *cursor = cursor.checked_sub(1).ok_or_else(invalid)?;
        if *cursor != edge[1] {
            return Err(invalid());
        }
    }
    fifo[0][6] = local_next[0];
    fifo[1][6] = local_next[1];
    let mut order = Vec::with_capacity(edges.len());
    for (i, edge) in edges.iter().enumerate() {
        fifo[edge[0] as usize].extend_from_slice(&edge[2..]);
        order.push(json!({"order":first+i as u64,"channel":edge[0],"sequence":edge[1]}));
    }
    Ok(
        json!({"format":"pcsx2-sif-duplex-recent-1","epoch":epoch,"first":first,"next":next,
        "order":order,"sif0":channel(0,&fifo[0])?,"sif1":channel(1,&fifo[1])?}),
    )
}

#[cfg(test)]
#[path = "sif1_tests.rs"]
mod tests;
