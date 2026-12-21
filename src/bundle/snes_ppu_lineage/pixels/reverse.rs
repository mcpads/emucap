//! One bit per query byte, assigned in request order. A field carries only
//! masks, never indices into a prior window's arithmetic proof table.
use super::{Cell, Origin, PixelPoint, PixelRequests, Proof, Query};
use anyhow::{ensure, Result};
use serde::{Serialize, Serializer};
use serde_json::{json, Value};

pub(super) const MAX_OFFSETS: usize = u32::BITS as usize;

#[derive(Default, Clone, Copy)]
pub struct PrgOffsets {
    values: [u32; MAX_OFFSETS],
    len: usize,
}

impl TryFrom<&[u32]> for PrgOffsets {
    type Error = anyhow::Error;
    fn try_from(offsets: &[u32]) -> Result<Self> {
        ensure!(
            offsets.len() <= MAX_OFFSETS,
            "at most {MAX_OFFSETS} PRG offsets"
        );
        ensure!(offsets.len() != 1, "use pixel_prg_offset for a single byte");
        let mut out = Self::default();
        for &offset in offsets {
            ensure!(
                !out.as_slice().contains(&offset),
                "duplicate pixel PRG offset {offset:#x}"
            );
            out.values[out.len] = offset;
            out.len += 1;
        }
        Ok(out)
    }
}

impl PrgOffsets {
    pub(in super::super) fn as_slice(&self) -> &[u32] {
        &self.values[..self.len]
    }

    pub(in super::super) fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Serialize for PrgOffsets {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

pub(super) fn bits(mut mask: u32) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let index = mask.trailing_zeros();
        mask &= mask - 1;
        Some(index as usize)
    })
}

#[derive(Default)]
pub(super) struct Requested {
    pub offsets: Vec<u32>,
    sorted: Vec<(u32, u32)>,
}

impl Requested {
    pub fn new(offsets: &[u32]) -> Self {
        let mut sorted: Vec<_> = offsets
            .iter()
            .enumerate()
            .map(|(i, &offset)| (offset, 1 << i))
            .collect();
        sorted.sort_unstable();
        Self {
            offsets: offsets.to_vec(),
            sorted,
        }
    }

    fn bit(&self, address: u32) -> u32 {
        if let [only] = self.offsets.as_slice() {
            return u32::from(*only == address);
        }
        self.sorted
            .binary_search_by_key(&address, |&(key, _)| key)
            .map_or(0, |i| self.sorted[i].1)
    }

    pub fn match_bytes(&self, bytes: &[Cell], proofs: &[Proof]) -> [u32; 2] {
        let mut matched = [0; 2];
        if !self.offsets.is_empty() {
            for (i, byte) in bytes.iter().enumerate() {
                matched[i] = match byte.root {
                    Origin::Direct(n) => self.bit(n),
                    Origin::Computed(id) => proofs[id as usize]
                        .offsets()
                        .fold(0, |m, n| m | self.bit(n)),
                    _ => 0,
                };
            }
        }
        matched
    }

    pub fn annotate(&self, path: &mut Value, mask: u32) {
        if mask == 0 {
            return;
        }
        if self.offsets.len() == 1 {
            path["matched_prg_input"] = json!(true);
        } else {
            path["matched_prg_inputs"] =
                json!(bits(mask).map(|i| self.offsets[i]).collect::<Vec<_>>());
        }
    }
}

// Explicit point requests identify every requested input. Each per-byte
// example remains identical to the result of a standalone single-byte query.
pub(super) fn for_offset(mut example: Value, offset: u32) -> Value {
    fn visit(value: &mut Value, offset: u32) {
        match value {
            Value::Object(map) => {
                if let Some(Value::Array(inputs)) = map.remove("matched_prg_inputs") {
                    if inputs.iter().any(|n| *n == offset) {
                        map.insert("matched_prg_input".into(), Value::Bool(true));
                    }
                }
                for child in map.values_mut() {
                    visit(child, offset);
                }
            }
            Value::Array(list) => {
                for child in list {
                    visit(child, offset);
                }
            }
            _ => {}
        }
    }
    visit(&mut example, offset);
    example
}

fn lookup(receipt: &mut Value, index: usize, single: bool) -> &mut Value {
    let pixels = &mut receipt["result"]["pixels"];
    if single {
        &mut pixels["prg_lookup"]
    } else {
        &mut pixels["prg_lookups"][index]
    }
}

// Only a filtered frame can have a first hit produced before the selection.
// One additional pinned pass resolves all distinct retained coordinates.
pub(in super::super) fn with_example(
    query: Query,
    mut read: impl FnMut(Query) -> Result<Value>,
) -> Result<Value> {
    let mut receipt = read(query)?;
    if receipt["event_block"] != super::super::FIELD_BLOCK {
        return Ok(receipt);
    }
    let single = query.offsets().len() == 1;
    let mut points = Vec::new();
    let mut pending = Vec::new();
    for (i, &offset) in query.offsets().iter().enumerate() {
        let row = lookup(&mut receipt, i, single);
        if row["first"].is_null() || !row["first_example"].is_null() {
            continue;
        }
        let point: PixelPoint = serde_json::from_value(row["first"].clone())?;
        ensure!(
            query.frame == Some(point.frame),
            "unexpected retained reverse match"
        );
        let slot = points.iter().position(|&p| p == point).unwrap_or_else(|| {
            points.push(point);
            points.len() - 1
        });
        pending.push((i, offset, slot));
    }
    if pending.is_empty() {
        return Ok(receipt);
    }
    let mut next = read(Query {
        pixels: PixelRequests::from_points(&points)?,
        ..query
    })?;
    let pin = if receipt.get("manifest_chain_sha256").is_some() {
        "manifest_chain_sha256"
    } else {
        "manifest_sha256"
    };
    ensure!(
        receipt[pin].is_string()
            && receipt[pin] == next[pin]
            && receipt["media_sha256"] == next["media_sha256"]
            && receipt["input_movie_sha256"] == next["input_movie_sha256"]
            && receipt["event_block"] == next["event_block"]
            && receipt["result"]["pixels"]["output_stream_sha256"]
                == next["result"]["pixels"]["output_stream_sha256"],
        "field evidence changed while resolving the reverse example"
    );
    for (i, offset, slot) in pending {
        let point = points[slot];
        let example = for_offset(next["result"]["pixels"]["examples"][slot].clone(), offset);
        ensure!(
            example["frame"] == point.frame
                && example["x"] == point.x
                && example["y"] == point.y
                && example["field_source"]["kind"] == "previous_field",
            "missing carried reverse example"
        );
        let row = lookup(&mut receipt, i, single);
        row["first_example"] = example;
        ensure!(
            *row == *lookup(&mut next, i, single),
            "retained reverse result differs from the producing pixel"
        );
    }
    Ok(receipt)
}
