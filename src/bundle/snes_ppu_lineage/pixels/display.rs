//! Replay the optional display stream in the native order relative to both
//! memory rows and rendered pairs. Only live OAM and register versions cross
//! a frame. A terminal snapshot confirms bytes but never supplies a writer.
use super::super::power::Image;
use super::{
    color::Controls, source::Source, unpack, Cell, History, Memory, Position, Row, Samples,
    MAX_PACKED, PAIR_BYTES,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

mod registers;
mod sprite;
mod writer;

const WIDTH: usize = 40;
const MAX_ROWS: usize = 100_000;
const MAX_LINKS: usize = 239 * 512;

pub(super) struct FrameData<'a> {
    pub frame: u64,
    pub opening: Position,
    pub closing: Position,
    pub memory: &'a Memory<'a>,
    pub history: &'a History<'a>,
    pub samples: &'a Samples,
    pub latch: Option<super::fields::Latch>,
    pub pairs: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    frame: u64,
    id: u32,
    startup: bool,
    master: u64,
    cpu: u64,
    ordinal: u32,
    pairs: u32,
}

impl Stamp {
    fn same_service(self, other: Self) -> bool {
        self == Self {
            id: self.id,
            ..other
        }
    }
    fn describe(self) -> Value {
        json!({"epoch":if self.startup {1}else{2},"frame":(!self.startup).then_some(self.frame),
            "display_row":self.id,"master":self.master,"cpu":self.cpu,"ordinal":self.ordinal,
            "pairs_drawn":self.pairs})
    }
    fn follows(self, prior: Self) -> bool {
        self.master >= prior.master
            && self.cpu >= prior.cpu
            && self.ordinal >= prior.ordinal
            && self.pairs >= prior.pairs
    }
}

#[derive(Debug, Clone, Copy)]
struct Event {
    when: Stamp,
    a: u32,
    b: u32,
    c: u32,
    kind: u8,
    actor: u8,
    value: u8,
    aux: u8,
}

impl Event {
    fn checked(
        raw: &[u8; WIDTH],
        id: u32,
        startup: bool,
        data: &FrameData<'_>,
        prior: Option<Stamp>,
    ) -> Result<Self> {
        let d = |i| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
        let q = |i| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
        let (master, cpu, cut, pairs) = (q(0), q(8), d(16), d(20));
        let kind = raw[36];
        let ordinal = data
            .opening
            .ordinal
            .checked_add(cut)
            .context("display native ordinal overflow")?;
        let when = Stamp {
            frame: data.frame,
            id,
            startup,
            master,
            cpu,
            ordinal,
            pairs,
        };
        ensure!(
            (1..=7).contains(&kind) && prior.is_none_or(|p| when.follows(p)),
            "invalid or regressing display row"
        );
        if startup {
            ensure!(
                cut == 0
                    && pairs == 0
                    && cpu <= data.opening.cpu
                    && master < 1 << 53
                    && !matches!(kind, 4 | 5),
                "invalid pre-reset display row"
            );
        } else {
            ensure!(
                (data.opening.master..=data.closing.master).contains(&master)
                    && (data.opening.cpu..=data.closing.cpu).contains(&cpu)
                    && pairs as usize <= data.pairs.len() / PAIR_BYTES,
                "display service outside frame"
            );
            data.samples.check_service(cut, master, cpu)?;
            let pair = |i: usize| {
                let start = i * PAIR_BYTES + 64;
                let row = u32::from_le_bytes(data.pairs[start..start + 4].try_into().unwrap());
                let delta =
                    u32::from_le_bytes(data.pairs[start + 4..start + 8].try_into().unwrap());
                (row, data.opening.master + u64::from(delta))
            };
            let i = pairs as usize;
            if i > 0 {
                let (row, time) = pair(i - 1);
                ensure!(
                    row <= cut && time <= master,
                    "display row predates a drawn pixel"
                );
            }
            if i < data.pairs.len() / PAIR_BYTES {
                let (row, time) = pair(i);
                ensure!(
                    row >= cut && time >= master,
                    "display row follows an undrawn pixel"
                );
            }
        }
        Ok(Self {
            when,
            a: d(24),
            b: d(28),
            c: d(32),
            kind,
            actor: raw[37],
            value: raw[38],
            aux: raw[39],
        })
    }
}

fn count(p: &Value, key: &str, max: usize) -> Result<usize> {
    p[key]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n <= max)
        .with_context(|| format!("invalid display count {key}"))
}

#[derive(Default)]
pub(in super::super) struct Display {
    bus: writer::Bus,
    oam: sprite::Oam,
    reg: registers::Registers,
    digest: Sha256,
    first_hash: String,
    frames: u64,
    startup: usize,
    startup_writes: u64,
    writes: u64,
    ports: [u64; 2],
    columns: u64,
    links: [u64; 2],
    selected_frames: u64,
    rows: u64,
    pub(super) inflated: Vec<u8>,
}

impl Display {
    pub fn check_power(&mut self, p: &Value, image: &Image) -> Result<()> {
        let end = p["power_draw_cgram_end"]
            .as_u64()
            .context("missing CGRAM draw interval")?;
        ensure!(
            p["power_draw_oam_end"] == end + 544 / 4,
            "OAM draw interval differs"
        );
        if self.oam.bytes.is_empty() {
            self.oam.power(image.oam());
            self.first_hash = self.hash();
        }
        Ok(())
    }
    pub fn oam_bytes(&self) -> &[u8] {
        &self.oam.bytes
    }
    fn hash(&self) -> String {
        hex::encode(Sha256::digest(self.oam_bytes()))
    }
    pub fn retained(&mut self, visit: &mut impl FnMut(&mut Cell)) {
        self.bus.retained(visit);
        self.reg.retained(visit);
        self.oam.retained(visit);
    }
    pub fn before_write(&mut self, row: Row, prior: Option<Cell>) {
        self.bus.versions.before_write(row, prior);
    }
    pub fn observe(&mut self, row: Row) {
        self.bus.versions.observe(row);
    }
    fn check_end(&self, p: &Value) -> Result<()> {
        ensure!(
            p["display_writes"] == self.writes
                && p["oam_commits"] == self.oam.commits
                && p["oam_sha256"] == self.hash(),
            "OAM image or display counters differ"
        );
        Ok(())
    }
    pub fn begin(&mut self, p: &Value) -> Result<()> {
        let before = count(p, "display_startup_rows", MAX_ROWS)?;
        ensure!(
            p["display_rows"] == 0
                && p["display_links"] == 0
                && p["display_bytes"] == 0
                && p["display_sha256"] == hex::encode(Sha256::digest([])),
            "invalid display opening buffer"
        );
        if self.frames == 0 {
            self.startup = before;
            self.startup_writes = count(p, "display_writes", before)? as u64;
            ensure!(
                p["oam_commits"] == 0 && p["oam_sha256"] == self.first_hash,
                "opening OAM differs from the seeded image"
            );
        } else {
            ensure!(before == 0, "repeated startup display rows");
            self.check_end(p)?;
        }
        Ok(())
    }

    fn service(&mut self, e: Event, fetches: &mut sprite::Fetches, m: &Memory<'_>) -> Result<()> {
        if let Some(w) = self.bus.event(e, m)? {
            self.writes += 1;
            if e.a & 0xffff == 0x2104 {
                self.ports[0] += 1;
            } else if e.a & 0xffff < 0x4200 {
                self.ports[1] += 1;
            }
            self.oam.write(&w, &mut self.reg)?;
        } else {
            match e.kind {
                3 => self.oam.cursor(e, &self.reg)?,
                4 => fetches.position(e, &self.oam, &self.reg)?,
                5 => {
                    fetches.column(e, &self.oam, &self.reg)?;
                    self.columns += 1;
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn close(
        &mut self,
        p: &Value,
        packed: &[u8],
        data: FrameData<'_>,
        points: &mut [Value],
    ) -> Result<()> {
        let n = count(p, "display_rows", MAX_ROWS)?;
        let links = count(p, "display_links", MAX_LINKS)?;
        let before = if self.frames == 0 { self.startup } else { 0 };
        let hash = Sha256::digest(packed);
        ensure!(
            p["display_startup_rows"] == before
                && n >= before
                && p["display_bytes"] == packed.len()
                && (1..=MAX_PACKED).contains(&packed.len())
                && p["display_sha256"] == hex::encode(hash),
            "display buffer size, prefix or compressed digest differs"
        );
        let mut bytes = std::mem::take(&mut self.inflated);
        unpack(packed, &mut bytes, n * WIDTH + links * 4).context("invalid display stream")?;
        let (raw, ids) = bytes.split_at(n * WIDTH);
        let rows = raw.as_chunks::<WIDTH>().0;
        let mut fetches = sprite::Fetches::new(data.latch.map(|f| f.odd));
        let mut last = None;
        for (i, row) in rows[..before].iter().enumerate() {
            let e = Event::checked(row, i as u32 + 1, true, &data, last)?;
            self.service(e, &mut fetches, data.memory)?;
            last = Some(e.when);
        }
        if self.frames == 0 {
            self.bus.complete()?;
            self.bus.reset()?;
            ensure!(
                self.writes == self.startup_writes && self.oam.commits == 0,
                "pre-reset display writes differ from the opening fence"
            );
            self.reg.reset();
        }
        // Scanline zero can fetch OBJ before swapping the output buffers.
        // Bind the latch to the register image at its precise display cut.
        if let Some(latch) = data.latch {
            ensure!(
                (before..=n).contains(&latch.rows),
                "field latch outside display rows"
            );
        }
        let mut next = before;
        let mut refs = ids
            .as_chunks::<4>()
            .0
            .iter()
            .map(|id| u32::from_le_bytes(*id));
        last = None;
        // Only requested points need a description. The entire raster still
        // checks the active registers and consumes the selected OBJ links.
        let mut targets = Vec::new();
        for (index, point) in points.iter().enumerate() {
            // Retained explanations already own the previous field's
            // writers. Never overwrite them with the current register image.
            if point["padding"] == true
                || point
                    .get("field_source")
                    .is_some_and(|s| s["kind"] != "current")
            {
                continue;
            }
            let x = point["pair_x"].as_u64().context("missing display pair")? as usize;
            let y = point["scanline"]
                .as_u64()
                .context("missing display scanline")? as usize;
            let at = (y - 1) * 256 + x;
            targets.push((at, index, false));
            if point.get("previous_gate").is_some() {
                targets.push((at - 1, index, true));
            }
        }
        targets.sort_unstable_by(|a, b| b.cmp(a));
        let pairs = data.pairs.as_chunks::<PAIR_BYTES>().0;
        for i in 0..=pairs.len() {
            loop {
                if let Some(latch) = data.latch.filter(|l| l.rows == next && i == 0) {
                    self.bus.complete()?;
                    latch.check_setini(self.reg.setini(), p["output_overscan"] == 1)?;
                }
                let Some(raw) = rows.get(next) else { break };
                let cut = u32::from_le_bytes(raw[20..24].try_into().unwrap());
                ensure!(cut as usize >= i, "display pair cut regressed");
                if cut as usize != i {
                    break;
                }
                let e = Event::checked(raw, next as u32 + 1, false, &data, last)
                    .with_context(|| format!("display row {}", next + 1))?;
                self.service(e, &mut fetches, data.memory)
                    .with_context(|| {
                        format!("display row {} at master {}", next + 1, e.when.master)
                    })?;
                last = Some(e.when);
                next += 1;
            }
            if i == 0 {
                ensure!(
                    data.latch.is_none_or(|l| l.rows <= next),
                    "field latch after first pixel pair"
                );
            }
            let Some(pair) = pairs.get(i) else {
                break;
            };
            let x = i as u8;
            let line = (i / 256) as u32;
            let layers = [pair[26], pair[58]];
            let c = Controls::decode(&pair[64..])?;
            self.reg
                .check(&c, x, layers)
                .with_context(|| format!("controls at x={x}, scanline={}", line + 1))?;
            let mut selected = [None, None];
            for (side, layer) in layers.into_iter().enumerate() {
                if layer != 4 {
                    continue;
                }
                let id = refs.next().context("missing display OBJ link")?;
                let col = fetches.selected(id)?;
                col.verify(&Source::decode(&pair[side * 32..]), x, line, data.samples)
                    .with_context(|| format!("OBJ column {id} at x={x}, scanline={}", line + 1))?;
                self.links[side] += 1;
                selected[side] = Some(col);
            }
            while let Some(&(at, index, previous)) = targets.last() {
                if at != i {
                    break;
                }
                targets.pop();
                let mut description = self.reg.describe(layers, data.history);
                for (key, column) in ["main_obj", "sub_obj"].into_iter().zip(selected) {
                    if let Some(col) = column {
                        description[key] = col.describe(data.history);
                    }
                }
                points[index][if previous {
                    "previous_display_writers"
                } else {
                    "display_writers"
                }] = description;
            }
        }
        ensure!(
            next == n && refs.len() == 0 && targets.is_empty(),
            "extra display rows or links"
        );
        self.bus.complete()?;
        self.check_end(p)?;
        self.bus.versions.clear();
        self.inflated = bytes;
        self.frames += 1;
        self.selected_frames += u64::from(links != 0);
        self.rows += n as u64;
        self.digest.update(data.frame.to_le_bytes());
        self.digest.update((n as u32).to_le_bytes());
        self.digest.update((links as u32).to_le_bytes());
        self.digest.update(hash);
        Ok(())
    }

    pub fn report(&self) -> Value {
        json!({"verified_frames":self.frames,"display_stream_sha256":hex::encode(self.digest.clone().finalize()),
        "display_rows":self.rows,"startup_rows":self.startup,"startup_writes":self.startup_writes,
        "display_writes":self.writes,"cpu_writes":self.bus.counts[0],"dma_writes":self.bus.counts[1],
        "hdma_writes":self.bus.counts[2],"oam_port_writes":self.ports[0],"register_writes":self.ports[1],
        "oam_commits":self.oam.commits,"power_oam_sha256":self.first_hash,"last_oam_sha256":self.hash(),
        "sprite_columns":self.columns,"frames_with_selected_obj":self.selected_frames,
        "main_obj_pixels":self.links[0],"sub_obj_pixels":self.links[1]})
    }
}

#[cfg(test)]
#[path = "display_tests.rs"]
mod tests;
