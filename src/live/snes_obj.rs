//! Internal Mesen event-sink codec. A run is only a wire representation:
//! storage, limits, sequence numbers and all public event contracts remain per read.
use crate::bundle::recording_manifest::{RecordingRequest, RuntimeIdentity};
use hex::FromHex;
use serde::{Deserialize, Serialize};
use std::io::Write;

pub(super) const CLASS: &str = "snes_ppu_obj_consumption_read";
pub(super) const FORMAT: &str = "snes-obj-v1";
const CONTRACT: &str = "8969bf826c9b56b41a52266e8ba8453868e48b5ac3486f8b0cf499eb90cf0e2d";
const MAX_READS: usize = 256;
const MAX_LUA_INTEGER: u64 = (1 << 53) - 1;
const MAX_WIRE_BYTES: usize = 2048;

pub(super) fn enabled(runtime: &RuntimeIdentity, request: &RecordingRequest) -> bool {
    runtime.system == "snes"
        && runtime.adapter_id == "mesen2-live"
        && request.limits.max_line_bytes >= MAX_WIRE_BYTES as u64
        && request
            .event_classes
            .iter()
            .any(|e| e.id == CLASS && e.contract_sha256 == CONTRACT)
}

/// Measured at the event sink. Excludes the handshake and ordinary NDJSON lines.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ObjTransport {
    pub runs: u64,
    pub reads: u64,
    pub wire_bytes: u64,
    pub expanded_bytes: u64,
}

// The tuple is a single terminated JSON array. The independent length and
// first sequence keep malformed runs from shifting the rest of the stream.
#[derive(Deserialize)]
struct Run<'a>(&'a str, u64, u64, u64, u16, u16, u16, u16, u64, &'a str);

pub(super) struct Expanded {
    pub frame: u64,
    pub reads: u64,
    pub bytes: Vec<u8>,
}

pub(super) fn expand(line: &[u8], next: u64) -> Result<Expanded, String> {
    if line.len() > MAX_WIRE_BYTES || !line.ends_with(b"\n") {
        return Err("invalid OBJ run length or terminator".into());
    }
    let Run(format, first, frame, tick, scanline, dot, hclock, count, size, data) =
        serde_json::from_slice(line).map_err(|e| format!("invalid OBJ run: {e}"))?;
    let reads = u64::from(count);
    if format != FORMAT
        || first != next
        || frame > MAX_LUA_INTEGER
        || tick > MAX_LUA_INTEGER
        || !(1..=MAX_READS).contains(&usize::from(count))
        || first > MAX_LUA_INTEGER - reads
        || data.len() != usize::from(count) * 7
        || !data.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("invalid OBJ run identity, scope or row count".into());
    }

    // Never allocate from the producer's byte declaration. Decode one
    // bounded run completely before offering any of its rows to the writer.
    let mut bytes = Vec::with_capacity(usize::from(count) * 320);
    for (i, row) in data.as_bytes().as_chunks::<7>().0.iter().enumerate() {
        let kind = row[0] - b'0';
        if kind > 1 {
            return Err("invalid OBJ memory kind".into());
        }
        let [hi, lo, value] = <[u8; 3]>::from_hex(&row[1..]).map_err(|e| e.to_string())?;
        let address = u16::from_be_bytes([hi, lo]);
        let sequence = first + i as u64;
        // Match the adapter's envelope order and sorted numeric payload, including LF.
        writeln!(bytes, concat!(
            r#"{{"sequence":{},"class":"{}","contract_sha256":"{}","#,
            r#""clock":{{"domain":"snes_master","tick":{}}},"frame":{},"#,
            r#""payload":{{"address":{},"dot":{},"hclock":{},"memory_kind":{},"scanline":{},"value":{}}}}}"#
        ), sequence, CLASS, CONTRACT, tick, frame, address, dot, hclock, kind, scanline, value)
        .expect("writing to a Vec");
    }
    if size != bytes.len() as u64 || line.len() >= bytes.len() {
        return Err("OBJ run expanded byte count mismatch".into());
    }
    Ok(Expanded {
        frame,
        reads,
        bytes,
    })
}
