//! Hold the immutable lane versions read by the renderer. BG and sprite
//! fetches may legally outlive a VRAM overwrite. The palette is read at draw.
use super::super::{
    ledger::{Gap, Origin},
    report,
};
use super::{color::Controls, reverse::Requested, Cell, History, Kind, Reader, Row};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

pub(super) const LAYERS: [&str; 7] = [
    "bg1",
    "bg2",
    "bg3",
    "bg4",
    "obj",
    "backdrop",
    "forced_blank",
];
pub(super) const ORIGINS: [&str; 5] = ["rom", "computed", "store_zero", "power_on", "unresolved"];

fn origin(cell: Cell) -> u8 {
    1 << match cell.root {
        Origin::Direct(_) => 0,
        Origin::Computed(_) => 1,
        Origin::Unknown(Gap::StoreZero) => 2,
        Origin::PowerOn(_) => 3,
        Origin::Unknown(_) => 4,
    }
}

struct Sample {
    row: Row,
    reader: Reader,
    bytes: [Cell; 2],
    origins: u8,
    matched: [u32; 2],
    until: u32,
}

impl Sample {
    fn describe(&self, history: &History<'_>, requested: &Requested) -> Value {
        let r = self.row;
        let mut data = json!({"reader":self.reader,"offset":r.offset,"value":r.value,
            "first_use":report::first_use(r),"reads":r.owner});
        for (i, key) in ["low", "high"]
            .iter()
            .enumerate()
            .take(if self.reader.byte() { 1 } else { 2 })
        {
            let byte = self.bytes[i];
            let mut path = report::path(byte, history);
            path["origin"] = json!(ORIGINS[origin(byte).trailing_zeros() as usize]);
            requested.annotate(&mut path, self.matched[i]);
            data[*key] = path;
        }
        data
    }
}

#[derive(Default)]
struct Entry {
    master: u64,
    cpu: u64,
    sample: Option<u32>,
}

pub(super) struct Samples {
    pub requested: Requested,
    entries: Vec<Entry>,
    reads: Vec<Sample>,
    palette: [Option<u32>; 256],
}

impl Default for Samples {
    fn default() -> Self {
        Self {
            requested: Requested::default(),
            entries: Vec::new(),
            reads: Vec::new(),
            palette: [None; 256],
        }
    }
}

impl Samples {
    pub fn new(offsets: &[u32]) -> Self {
        Self {
            requested: Requested::new(offsets),
            ..Self::default()
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.reads.clear();
        self.palette.fill(None);
    }

    pub fn observe(&mut self, row: Row) {
        self.entries.push(Entry {
            master: row.master,
            cpu: row.cpu,
            sample: None,
        });
        if row.kind == Kind::CgramWrite {
            if let Some(id) = self
                .palette
                .get_mut((row.offset / 2) as usize)
                .and_then(Option::take)
            {
                self.reads[id as usize].until = self.entries.len() as u32;
            }
        }
    }

    pub fn capture(&mut self, row: Row, reader: Reader, matched: [u32; 2], bytes: &[Cell]) {
        let id = self.reads.len() as u32;
        if reader == Reader::Palette {
            self.palette[row.offset as usize / 2] = Some(id);
        }
        self.entries
            .last_mut()
            .expect("sample without a lineage row")
            .sample = Some(id);
        let low = bytes[0];
        let high = *bytes.last().unwrap();
        self.reads.push(Sample {
            row,
            reader,
            bytes: [low, high],
            origins: origin(low) | origin(high),
            matched,
            until: u32::MAX,
        });
    }

    pub fn check_cut(&self, cut: u32, master: u64) -> Result<()> {
        let n = cut as usize;
        ensure!(
            n <= self.entries.len()
                && (n == 0 || self.entries[n - 1].master <= master)
                && self.entries.get(n).is_none_or(|r| r.master >= master),
            "pixel row cut does not bracket the render clock"
        );
        Ok(())
    }

    pub fn check_service(&self, cut: u32, master: u64, cpu: u64) -> Result<()> {
        self.check_cut(cut, master)?;
        let n = cut as usize;
        ensure!(
            (n == 0 || self.entries[n - 1].cpu <= cpu)
                && self.entries.get(n).is_none_or(|r| r.cpu >= cpu),
            "display service outside the native CPU cut"
        );
        Ok(())
    }

    pub fn sprite_address(&self, source: &Source) -> Result<u32> {
        Ok(self.get(source.refs[1])?.row.offset)
    }

    fn get(&self, reference: u32) -> Result<&Sample> {
        let id = reference
            .checked_sub(1)
            .and_then(|i| self.entries.get(i as usize))
            .and_then(|r| r.sample)
            .context("pixel reference does not identify a renderer read")?;
        Ok(&self.reads[id as usize])
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Source {
    refs: [u32; 6],
    pub rgb: u16,
    pub layer: u8,
    pub priority: u8,
    shift: u8,
    pub x: u8,
    pub detail: u8,
    pub object: u8,
    index: u8,
    pub origins: u8,
    pub matched: u32,
}

impl Source {
    pub fn decode(raw: &[u8]) -> Self {
        Self {
            refs: std::array::from_fn(|i| {
                u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap())
            }),
            rgb: u16::from_le_bytes([raw[24], raw[25]]),
            layer: raw[26],
            priority: raw[27],
            shift: raw[28],
            x: raw[29],
            detail: raw[30],
            object: raw[31],
            ..Self::default()
        }
    }

    fn read(
        &mut self,
        slot: usize,
        reader: Reader,
        c: &Controls,
        samples: &Samples,
    ) -> Result<Row> {
        let reference = self.refs[slot];
        ensure!(
            reference != 0,
            "selected {reader:?} has no fetch in this frame"
        );
        let sample = samples.get(reference)?;
        ensure!(
            reference <= c.cut && c.cut < sample.until && sample.reader == reader,
            "pixel source kind, time or palette version differs at reference {reference}"
        );
        self.origins |= sample.origins;
        self.matched |= sample.matched[0] | sample.matched[1];
        Ok(sample.row)
    }

    fn palette(&mut self, index: u16, c: &Controls, samples: &Samples) -> Result<()> {
        let palette = self.read(5, Reader::Palette, c, samples)?;
        ensure!(
            palette.offset == u32::from(index) * 2 && palette.value == self.rgb,
            "pixel palette index or RGB differs"
        );
        Ok(())
    }

    fn color(
        &mut self,
        index: u16,
        palette: u16,
        bpp: u8,
        base: u16,
        c: &Controls,
        samples: &Samples,
    ) -> Result<()> {
        ensure!(index != 0, "transparent tile selected as a color source");
        self.index = index as u8;
        if bpp == 8 && c.direct && self.layer == 0 {
            let direct = ((index & 7) << 2)
                | ((palette & 1) << 1)
                | ((index & 0x38) << 4)
                | ((palette & 2) << 5)
                | ((index & 0xc0) << 7)
                | ((palette & 4) << 10);
            ensure!(
                self.refs[5] == 0 && self.rgb == direct,
                "direct color or palette reference differs"
            );
            return Ok(());
        }
        let bank = if bpp == 8 { 0 } else { palette << bpp };
        self.palette(base + bank + index, c, samples)
    }

    fn planar(&mut self, bpp: u8, reader: Reader, c: &Controls, samples: &Samples) -> Result<u16> {
        let pairs = usize::from(bpp / 2);
        ensure!(
            self.shift < 8 && self.refs[1 + pairs..5].iter().all(|&v| v == 0),
            "invalid bitplane shift or unused plane"
        );
        let mut index = 0;
        let mut next = 0;
        for i in 0..pairs {
            let r = self.read(i + 1, reader, c, samples)?;
            ensure!(
                i == 0 || r.offset == next,
                "nonconsecutive SNES bitplane addresses"
            );
            next = (r.offset + 16) & 0xffff;
            let bits = r.value >> self.shift;
            index |= ((bits & 1) | ((bits >> 7) & 2)) << (i * 2);
        }
        Ok(index)
    }

    fn sprite(&mut self, c: &Controls, samples: &Samples) -> Result<()> {
        let priorities = match c.mode {
            0 => [3, 6, 9, 12],
            1 => [2, 4, 7, 10],
            6 => [2, 3, 4, 6],
            7 => [2, 4, 6, 7],
            _ => [2, 4, 6, 8],
        };
        ensure!(
            self.refs[0] == 0
                && self.object < 128
                && self.x < 8
                && self.shift
                    == if self.detail & 0x40 != 0 {
                        self.x
                    } else {
                        7 - self.x
                    }
                && self.priority == priorities[usize::from(self.detail >> 4 & 3)],
            "invalid sprite source or priority"
        );
        let index = self.planar(4, Reader::ObjChr, c, samples)?;
        self.color(index, u16::from(self.detail >> 1 & 7), 4, 128, c, samples)
    }

    fn mode7(&mut self, c: &Controls, samples: &Samples) -> Result<()> {
        ensure!(
            (self.layer == 0 || self.layer == 1 && c.ext_bg)
                && self.shift == 0
                && self.detail <= 1
                && self.refs[2..5] == [0; 3],
            "invalid Mode 7 pixel source"
        );
        let tile = if self.detail == 1 {
            ensure!(self.refs[0] == 0, "Mode 7 fill cannot use a map byte");
            0
        } else {
            let map = self.read(0, Reader::Mode7Map, c, samples)?;
            ensure!(map.offset < 0x8000, "Mode 7 map byte outside the tilemap");
            map.value
        };
        let chr = self.read(1, Reader::Mode7Chr, c, samples)?;
        let (priority, index) = if self.layer == 0 {
            (3, chr.value)
        } else {
            (if chr.value & 128 != 0 { 5 } else { 1 }, chr.value & 127)
        };
        ensure!(
            chr.offset >> 7 == u32::from(tile) && self.priority == priority,
            "Mode 7 tile or priority differs"
        );
        self.color(index, 0, 8, 0, c, samples)
    }

    fn background(&mut self, x: u8, main: bool, c: &Controls, samples: &Samples) -> Result<()> {
        let hires = matches!(c.mode, 5 | 6);
        let mosaic = c.mosaic & (1 << self.layer) != 0 && (hires || c.size > 1);
        ensure!(
            self.object == 0
                && if mosaic {
                    if c.mode == 7 {
                        self.x <= x
                    } else {
                        self.x == x - x % c.size
                    }
                } else {
                    self.x == x
                },
            "invalid BG sample or mosaic origin"
        );
        if c.mode == 7 {
            return self.mode7(c, samples);
        }
        let (bpp, low, high) = match (c.mode, self.layer) {
            (0, 0) => (2, 8, 11),
            (0, 1) => (2, 7, 10),
            (0, 2) => (2, 2, 5),
            (0, 3) => (2, 1, 4),
            (1, 0) => (4, 6, 9),
            (1, 1) => (4, 5, 8),
            (1, 2) => (2, 1, if c.bg3_priority { 11 } else { 3 }),
            (2 | 5, 0) => (4, 3, 7),
            (3 | 4, 0) => (8, 3, 7),
            (2 | 3, 1) => (4, 1, 5),
            (4 | 5, 1) => (2, 1, 5),
            (6, 0) => (4, 1, 5),
            _ => bail!("BG layer unavailable in this SNES mode"),
        };
        let map = self.read(0, Reader::BgMap, c, samples)?.value;
        let column = (self.x.wrapping_add(self.detail)) & 7;
        let column = if hires {
            (2 * column + u8::from(main && !mosaic)) & 7
        } else {
            column
        };
        let shift = if map & 0x4000 == 0 {
            7 - column
        } else {
            column
        };
        let priority = if map & 0x2000 == 0 { low } else { high };
        ensure!(
            self.detail < 8 && shift == self.shift && self.priority == priority,
            "BG tile bit, scroll or priority differs"
        );
        let index = self.planar(bpp, Reader::BgChr, c, samples)?;
        let base = if c.mode == 0 {
            u16::from(self.layer) * 32
        } else {
            0
        };
        self.color(index, (map >> 10) & 7, bpp, base, c, samples)
    }

    pub fn verify(&mut self, x: u8, main: bool, c: &Controls, samples: &Samples) -> Result<()> {
        ensure!(
            self.rgb <= 0x7fff && c.blank == (self.layer == 6),
            "invalid SNES color or forced blank"
        );
        match self.layer {
            0..=3 => self.background(x, main, c, samples)?,
            4 => self.sprite(c, samples)?,
            5 | 6 => {
                ensure!(
                    self.refs[..5] == [0; 5]
                        && self.priority | self.shift | self.x | self.detail | self.object == 0,
                    "unexpected tile on the backdrop or forced blank"
                );
                if self.layer == 5 {
                    self.palette(0, c, samples)?;
                } else {
                    ensure!(
                        self.refs[5] == 0 && self.rgb == 0,
                        "forced blank has a color source"
                    );
                }
            }
            _ => bail!("unknown SNES source layer"),
        }
        if main {
            let allow =
                c.mask & (1 << self.layer) != 0 && (self.layer != 4 || self.detail & 8 != 0);
            ensure!(
                c.flags == self.priority | ((allow as u8) << 7),
                "main priority or color math eligibility differs"
            );
        }
        Ok(())
    }

    pub fn is_direct(&self) -> bool {
        self.layer < 5 && self.refs[5] == 0
    }
    pub fn describe(&self, samples: &Samples, history: &History<'_>) -> Result<Value> {
        let mut out =
            json!({"layer":LAYERS[self.layer as usize],"priority":self.priority,"bgr555":self.rgb});
        if self.layer < 5 {
            out["color_index"] = json!(self.index);
            out["direct_color"] = json!(self.refs[5] == 0);
            if self.layer == 4 {
                out["oam_index"] = json!(self.object);
                out["oam_attributes"] = json!(self.detail);
                out["column"] = json!(self.x);
            } else {
                out["source_x"] = json!(self.x);
            }
            if self.layer == 4
                || self.refs[0] != 0 && samples.get(self.refs[0])?.reader == Reader::BgMap
            {
                out["shift"] = json!(self.shift);
                if self.layer < 4 {
                    out["fine_scroll"] = json!(self.detail);
                }
            } else {
                out["fill_tile_zero"] = json!(self.detail == 1);
            }
        }
        let mut planes = Vec::new();
        for (i, &reference) in self.refs.iter().enumerate().filter(|(_, r)| **r != 0) {
            let mut data = samples
                .get(reference)?
                .describe(history, &samples.requested);
            data["frame_row"] = json!(reference);
            match i {
                0 => out["map"] = data,
                5 => out["palette"] = data,
                _ => planes.push(data),
            }
        }
        if !planes.is_empty() {
            out["chr"] = Value::Array(planes);
        }
        Ok(out)
    }
}

#[cfg(test)]
impl super::Replay {
    pub(in super::super) fn last_match_masks(&self) -> [u32; 2] {
        self.samples.reads.last().unwrap().matched
    }
}
