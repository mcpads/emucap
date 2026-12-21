//! Replay only the sources which won the native renderer's priority and window
//! decisions. A coalesced read is identified by row, never by color or address.
use super::{
    alu::{History, Proof},
    ledger::{Cell, Kind, Origin, Row},
    output,
    report::{Query, Reader},
    sram, Position,
};
use anyhow::{ensure, Context, Result};
use flate2::{Decompress, FlushDecompress, Status};
use serde::{Serialize, Serializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::str::FromStr;

mod color;
mod display;
mod fields;
use fields::{Fields, Owner};
mod render;
mod reverse;
mod source;
use render::{Frame, Totals};
pub use reverse::PrgOffsets;
use reverse::MAX_OFFSETS;
use source::Samples;

const PAIR_BYTES: usize = 80;
const MAX_PACKED: usize = 5 * 1024 * 1024;
const CHUNK: usize = 8192;
const MAX_POINTS: usize = 16;

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub struct PixelPoint {
    pub frame: u64,
    pub x: u16,
    pub y: u16,
}

impl FromStr for PixelPoint {
    type Err = anyhow::Error;
    fn from_str(text: &str) -> Result<Self> {
        let mut fields = text.split(',');
        let mut next = || fields.next().context("expected FRAME,X,Y");
        let point = Self {
            frame: next()?.parse()?,
            x: next()?.parse()?,
            y: next()?.parse()?,
        };
        ensure!(fields.next().is_none(), "expected FRAME,X,Y");
        Ok(point)
    }
}

#[derive(Default, Clone, Copy)]
pub struct PixelRequests {
    // Internal queries can also resolve one retained first hit per PRG byte.
    points: [PixelPoint; MAX_OFFSETS],
    len: usize,
}

impl TryFrom<&[PixelPoint]> for PixelRequests {
    type Error = anyhow::Error;
    fn try_from(points: &[PixelPoint]) -> Result<Self> {
        ensure!(points.len() <= MAX_POINTS, "at most 16 output pixels");
        Self::from_points(points)
    }
}

impl PixelRequests {
    fn from_points(points: &[PixelPoint]) -> Result<Self> {
        ensure!(points.len() <= MAX_OFFSETS, "too many retained matches");
        let mut out = Self {
            len: points.len(),
            ..Self::default()
        };
        out.points[..out.len].copy_from_slice(points);
        Ok(out)
    }
}

impl Serialize for PixelRequests {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

impl PixelRequests {
    fn as_slice(&self) -> &[PixelPoint] {
        &self.points[..self.len]
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn validate(&self, start: u64, end: u64, selected: Option<u64>) -> Result<()> {
        for (i, p) in self.as_slice().iter().enumerate() {
            ensure!(
                (start..end).contains(&p.frame) && selected.is_none_or(|f| f == p.frame),
                "pixel frame outside the selection"
            );
            ensure!(p.x < 512 && p.y < 478, "pixel outside SNES output");
            ensure!(!self.points[..i].contains(p), "duplicate output pixel");
        }
        Ok(())
    }
}

pub(super) fn require_profile(query: &Query, block: &str, prg_len: usize) -> Result<()> {
    ensure!(
        query.pixels.is_empty() || output(block).is_some(),
        "--pixel requires a SNES pixel recording"
    );
    if !query.offsets().is_empty() {
        ensure!(
            output(block).is_some(),
            "--pixel-prg-offset requires a SNES pixel recording"
        );
        ensure!(
            query
                .offsets()
                .iter()
                .all(|&offset| (offset as usize) < prg_len),
            "pixel PRG byte outside the cartridge"
        );
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Memory<'a> {
    pub rom: &'a [u8],
    pub wram: &'a [Option<Cell>],
    pub sram: &'a [Option<Cell>],
    pub map: Option<&'a sram::Map>,
}

/// Borrow the verified frame until the next replay step. No observer needs
/// to unpack the streams again or retain another frame of source records.
#[derive(Default)]
pub(super) struct FrameBuffers<'a> {
    pub submitted: &'a [u8],
    pub pixels: &'a [u8],
    pub display: &'a [u8],
}

pub(super) struct Replay {
    pub display: Option<display::Display>,
    fields: Option<Fields>,
    points: PixelRequests,
    frame: Option<u64>,
    samples: Samples,
    packed: Vec<u8>,
    decoded: Vec<u8>,
    output: Vec<u8>,
    verified: u64,
    totals: Totals,
    outputs: Sha256,
    records: Sha256,
    last: Value,
    examples: Vec<Value>,
}

fn unpack(packed: &[u8], decoded: &mut Vec<u8>, expected: usize) -> Result<()> {
    // A single zlib stream of exactly the declared shape. Leave a spare
    // byte so an oversized final row cannot masquerade as a full buffer.
    decoded.resize(expected + 1, 0);
    let mut stream = Decompress::new(true);
    let status = stream
        .decompress(packed, decoded, FlushDecompress::Finish)
        .context("invalid compressed SNES pixel stream")?;
    ensure!(
        status == Status::StreamEnd
            && stream.total_in() == packed.len() as u64
            && stream.total_out() == expected as u64,
        "truncated, extra or oversized SNES pixel stream"
    );
    decoded.truncate(expected);
    Ok(())
}

impl Replay {
    pub(super) fn buffers(&self) -> FrameBuffers<'_> {
        FrameBuffers {
            submitted: &self.output,
            pixels: &self.decoded,
            display: self.display.as_ref().map_or(&[][..], |d| &d.inflated),
        }
    }

    pub fn new(query: &Query, block: &str) -> Self {
        let writers = matches!(block, super::DISPLAY_BLOCK | super::FIELD_BLOCK);
        Self {
            fields: (block == super::FIELD_BLOCK).then(Fields::default),
            display: writers.then(display::Display::default),
            points: query.pixels,
            frame: query.frame,
            samples: Samples::new(query.offsets()),
            packed: Vec::new(),
            decoded: Vec::new(),
            output: Vec::new(),
            verified: 0,
            totals: Totals::default(),
            outputs: Sha256::new(),
            records: Sha256::new(),
            last: Value::Null,
            examples: Vec::new(),
        }
    }

    pub fn begin(&mut self, p: &Value, frame: u64) -> Result<()> {
        let empty = hex::encode(Sha256::digest([]));
        ensure!(
            p["output_frame"] == frame
                && p["output_width"] == 0
                && p["output_overscan"] == 0
                && p["pixel_bytes"] == 0
                && p["pixels_sha256"] == empty
                && p["output_sha256"] == empty,
            "invalid SNES pixel opening fence"
        );
        if self.fields.is_some() {
            Fields::begin(p)?;
        }
        if let Some(d) = &mut self.display {
            d.begin(p)?;
        }
        self.samples.clear();
        self.packed.clear();
        Ok(())
    }

    pub fn observe(&mut self, row: Row) {
        self.samples.observe(row);
        if let Some(display) = &mut self.display {
            display.observe(row);
        }
    }

    pub fn sample(&mut self, row: Row, reader: Reader, bytes: &[Cell], proofs: &[Proof]) {
        // Resolve once per immutable version, while proof IDs still refer to
        // this window. Do not compare equal byte values or adjacent addresses.
        let matched = self.samples.requested.match_bytes(bytes, proofs);
        self.samples.capture(row, reader, matched, bytes);
    }

    pub fn append(&mut self, p: &Value) -> Result<()> {
        let data = p["data"].as_str().context("missing SNES output block")?;
        let n = self.packed.len();
        ensure!(
            p["offset"] == n
                && n.is_multiple_of(CHUNK)
                && !data.is_empty()
                && data.len() <= 2 * CHUNK
                && n + data.len() / 2 <= MAX_PACKED * if self.display.is_some() { 2 } else { 1 },
            "invalid SNES output block length or offset"
        );
        self.packed.resize(n + data.len() / 2, 0);
        hex::decode_to_slice(data, &mut self.packed[n..])?;
        Ok(())
    }

    pub fn close(
        &mut self,
        p: &Value,
        frame: u64,
        opening: Position,
        closing: Position,
        memory: &Memory<'_>,
        history: &History<'_>,
    ) -> Result<()> {
        let width = p["output_width"].as_u64().context("missing output width")?;
        let overscan = p["output_overscan"]
            .as_u64()
            .context("missing overscan flag")?;
        let n = usize::try_from(
            p["pixel_bytes"]
                .as_u64()
                .context("missing pixel stream size")?,
        )?;
        ensure!(
            (1..=MAX_PACKED).contains(&n) && n <= self.packed.len(),
            "SNES pixel closing fence or compressed digest differs"
        );
        let (pixels, extra) = self.packed.split_at(n);
        let packed_hash = Sha256::digest(pixels);
        ensure!(
            p["output_frame"] == frame + 1
                && matches!(width, 256 | 512)
                && overscan <= 1
                && self.display.is_some() != extra.is_empty()
                && p["pixels_sha256"] == hex::encode(packed_hash),
            "SNES pixel closing fence or compressed digest differs"
        );
        let screen = Frame {
            frame,
            scale: width as usize / 256,
            lines: if overscan == 1 { 239 } else { 224 },
            start: opening.master,
            end: closing.master,
        };
        unpack(pixels, &mut self.decoded, screen.lines * 256 * PAIR_BYTES)?;
        let selected = self.frame.is_none_or(|f| f == frame);
        if let Some(fields) = &mut self.fields {
            fields.latch(p, &screen, &self.decoded, selected)?;
        }
        screen.replay(
            &self.decoded,
            &self.samples,
            &mut self.output,
            selected.then_some(&mut self.totals),
            self.fields.as_mut().filter(|f| f.latch.active),
        )?;
        let hash = Sha256::digest(&self.output);
        ensure!(
            p["output_sha256"] == hex::encode(hash),
            "reconstructed SNES pixels differ from the submitted framebuffer"
        );
        self.verified += 1;
        // Bind the dimensions, frame number and each fixed-size digest.
        for (stream, digest) in [(&mut self.outputs, hash), (&mut self.records, packed_hash)] {
            stream.update(frame.to_le_bytes());
            stream.update((width as u16).to_le_bytes());
            stream.update([overscan as u8]);
            stream.update(digest);
        }
        let mut points = Vec::new();
        let mut first_matches = Vec::new();
        if selected {
            self.last = json!({"frame":frame,"width":width,"height":239*screen.scale,
                "overscan":overscan==1,"output_sha256":p["output_sha256"],"pixels_sha256":p["pixels_sha256"]});
            if screen.lines == 239 {
                // The default screenshot drops 7 lines above and 8 below
                // even when the PPU rendered active pixels in those rows.
                let stride = width as usize * 2 * screen.scale;
                let crop = &self.output[7 * stride..(7 + 224) * stride];
                self.last["crop_224_sha256"] = json!(hex::encode(Sha256::digest(crop)));
            }
            if let Some(f) = &self.fields {
                self.last["field"] = f.describe(p);
            }
            for index in 0..self.samples.requested.offsets.len() {
                if let Some(first) = self.totals.matches[index]
                    .first
                    .filter(|pt| pt.frame == frame)
                {
                    // A retained hit with no requested point is resolved in
                    // the shared, pinned second pass (see with_example).
                    if let Some(example) = self.describe_point(&screen, first, p, history)? {
                        first_matches.push(index);
                        points.push(example);
                    }
                }
            }
            for &point in self.points.as_slice().iter().filter(|pt| pt.frame == frame) {
                points.push(
                    self.describe_point(&screen, point, p, history)?
                        .context("missing previous field explanation")?,
                );
            }
        }
        let returned = points.len();
        if let Some(fields) = &self.fields {
            for &pt in self
                .points
                .as_slice()
                .iter()
                .filter(|&&pt| fields.anticipate(&screen, pt))
            {
                let source = PixelPoint { frame, ..pt };
                points.push(
                    self.describe_point(&screen, source, p, history)?
                        .context("missing producing field pixel")?,
                );
            }
        }
        if let Some(display) = &mut self.display {
            display.close(
                p,
                extra,
                display::FrameData {
                    frame,
                    opening,
                    closing,
                    memory,
                    history,
                    samples: &self.samples,
                    pairs: &self.decoded,
                    latch: self.fields.as_ref().map(|f| f.latch),
                },
                &mut points,
            )?;
        }
        if let Some(fields) = &mut self.fields {
            fields.pending = points.split_off(returned);
        }
        for (index, point) in first_matches
            .iter()
            .zip(points.drain(..first_matches.len()))
        {
            let offset = self.samples.requested.offsets[*index];
            self.totals.matches[*index].example = Some(reverse::for_offset(point, offset));
        }
        self.examples.extend(points);
        Ok(())
    }

    fn describe_point(
        &self,
        screen: &Frame,
        point: PixelPoint,
        p: &Value,
        history: &History<'_>,
    ) -> Result<Option<Value>> {
        let current = || screen.explain(point, &self.decoded, &self.samples, &self.output, history);
        let mut example = if let Some(fields) = &self.fields {
            let owner = fields.owner(screen, point, &self.decoded)?;
            let mut source = fields.source(owner, point.frame);
            let mut example = match owner {
                Owner::Drawn(_) | Owner::Border => current()?,
                Owner::Carried => {
                    let Some(old) = fields
                        .pending
                        .iter()
                        .find(|v| v["x"] == point.x && v["y"] == point.y)
                    else {
                        return Ok(None);
                    };
                    let visible = screen.pixel(point, &self.output)?;
                    ensure!(
                        old["frame"] == point.frame - 1
                            && old["bgr555"] == visible["bgr555"]
                            && old["output_sha256"] == source["output_sha256"]
                            && old["field_source"]["kind"] == "current",
                        "retained pixel differs from the producing field"
                    );
                    source["interlaced_pair"] = old["field_source"]["interlaced_pair"].clone();
                    let mut old = old.clone();
                    old["frame"] = json!(point.frame);
                    old
                }
                Owner::Zero | Owner::OldBorder => {
                    let mut blank = screen.pixel(point, &self.output)?;
                    ensure!(blank["bgr555"] == 0, "nonzero untouched field pixel");
                    blank["padding"] = json!(owner == Owner::OldBorder);
                    blank
                }
            };
            example["field_source"] = source;
            example
        } else {
            current()?
        };
        example["output_sha256"] = p["output_sha256"].clone();
        Ok(Some(example))
    }

    pub fn report(&self) -> Result<Value> {
        ensure!(
            self.verified > 0 && self.examples.len() == self.points.len && !self.last.is_null(),
            "incomplete SNES pixel selection"
        );
        let mut report = json!({
            "format":"mesen-snes-progressive-bgr555-le-1",
            "verified_frames":self.verified,
            "output_stream_sha256":hex::encode(self.outputs.clone().finalize()),
            "pixel_stream_sha256":hex::encode(self.records.clone().finalize()),
            "selected":self.totals.describe(),
            "last_selected_frame":self.last,
            "examples":self.examples,
        });
        if let Some(fields) = &self.fields {
            report["format"] = json!("mesen-snes-fields-bgr555-le-1");
            report["fields"] = fields.report();
        }
        if let Some(display) = &self.display {
            report["display_writers"] = display.report();
        }
        match self.samples.requested.offsets.as_slice() {
            [] => {}
            [offset] => report["prg_lookup"] = self.totals.matches[0].describe(*offset),
            offsets => {
                report["prg_lookups"] = Value::Array(
                    offsets
                        .iter()
                        .zip(&self.totals.matches)
                        .map(|(&offset, hits)| hits.describe(offset))
                        .collect(),
                )
            }
        }
        Ok(report)
    }
}

pub(super) use reverse::with_example;

#[cfg(test)]
#[path = "pixels_tests.rs"]
mod tests;
