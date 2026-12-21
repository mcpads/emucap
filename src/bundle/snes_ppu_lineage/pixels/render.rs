//! Reconstruct the entire submitted framebuffer, including blank margins.
//! A query limits the report only. It never skips the unselected frames.
use super::{
    color::{Blend, Controls, Gate, Operand},
    fields::Fields,
    reverse::{bits, MAX_OFFSETS},
    source::{Samples, Source, LAYERS, ORIGINS},
    History, PixelPoint, PAIR_BYTES,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

pub(super) struct Frame {
    pub frame: u64,
    pub scale: usize,
    pub lines: usize,
    pub start: u64,
    pub end: u64,
}

struct Pair {
    main: Source,
    sub: Source,
    c: Controls,
}

impl Pair {
    fn decode(raw: &[u8], x: u8, samples: &Samples) -> Result<Self> {
        let mut main = Source::decode(&raw[..32]);
        let mut sub = Source::decode(&raw[32..64]);
        let c = Controls::decode(&raw[64..])?;
        main.verify(x, true, &c, samples).context("main source")?;
        sub.verify(x, false, &c, samples).context("sub source")?;
        Ok(Self { main, sub, c })
    }

    fn gate(&self) -> Gate {
        Gate {
            enabled: self.c.flags & 0x80 != 0,
            sub_visible: self.sub.priority > 0,
        }
    }

    fn display<'a>(&'a self, previous: Option<&'a Self>, even_sub: bool) -> Display<'a> {
        let (primary, opposite, gate) = if even_sub {
            (
                &self.sub,
                previous.map(|p| &p.main),
                previous.unwrap_or(self).gate(),
            )
        } else {
            (&self.main, Some(&self.sub), self.gate())
        };
        let blend = self.c.compose(primary, opposite, gate, even_sub);
        let secondary = match blend.operand {
            Operand::Sub | Operand::PreviousMain => opposite,
            _ => None,
        };
        Display {
            primary,
            secondary,
            blend,
            c: &self.c,
        }
    }
}

struct Display<'a> {
    primary: &'a Source,
    secondary: Option<&'a Source>,
    blend: Blend,
    c: &'a Controls,
}

impl Display<'_> {
    // Counts describe inputs to the color operation. For instance, a source
    // can still be used even if saturation makes its marginal effect zero.
    fn origins(&self) -> u8 {
        if self.c.brightness == 0 {
            return 0;
        }
        let primary = if self.blend.clipped {
            0
        } else {
            self.primary.origins
        };
        primary | self.secondary.map_or(0, |s| s.origins)
    }

    fn describe(&self, even_sub: bool) -> Value {
        let blend = self.blend;
        let mut inputs = Vec::new();
        if self.c.brightness > 0 {
            if !blend.clipped && self.primary.layer != 6 {
                inputs.push(if even_sub { "sub" } else { "main" });
            }
            if blend.operand != Operand::None {
                inputs.push(blend.operand.name());
            }
        }
        json!({"primary":if even_sub {"sub"} else {"main"},"clipped":blend.clipped,
            "eligible":blend.eligible,"prevented":blend.prevented,"operand":blend.operand.name(),
            "operand_bgr555":(blend.operand!=Operand::None).then_some(blend.other),
            "half_applied":blend.half,"before_brightness_bgr555":blend.before_brightness,
            "color_inputs":inputs,"input_origins":ORIGINS.iter().enumerate()
                .filter_map(|(i,name)|(self.origins()&(1<<i)!=0).then_some(*name)).collect::<Vec<_>>()})
    }
}

// Count each displayed sample once even when the same PRG byte occurs in
// several planes, both sides of a blend or both lanes of an arithmetic result.
#[derive(Default)]
pub(super) struct Matches {
    main_pairs: u64,
    sub_pairs: u64,
    frames: u64,
    pixels: u64,
    primary: u64,
    operand: u64,
    pub first: Option<PixelPoint>,
    pub example: Option<Value>,
    last: Option<PixelPoint>,
}

impl Matches {
    fn observe(
        &mut self,
        bit: u32,
        sample: Contribution,
        start: PixelPoint,
        width: u16,
        height: u16,
    ) {
        let n = u64::from(width) * u64::from(height);
        if self.last.is_none_or(|p| p.frame != start.frame) {
            self.frames += 1;
        }
        self.pixels += n;
        self.primary += n * u64::from(sample.primary & bit != 0);
        self.operand += n * u64::from(sample.operand_hit & bit != 0);
        self.first.get_or_insert(start);
        self.last = Some(PixelPoint {
            x: start.x + width - 1,
            y: start.y + height - 1,
            ..start
        });
    }

    pub fn describe(&self, offset: u32) -> Value {
        json!({"prg_offset":offset,"selected_main_pairs":self.main_pairs,"selected_sub_pairs":self.sub_pairs,
            "frames":self.frames,"output_pixels":self.pixels,"primary_pixels":self.primary,
            "operand_pixels":self.operand,"first":self.first,"last":self.last,"first_example":self.example})
    }
}

fn note_mask(counts: &mut [u64; 5], mask: u8, n: u64) {
    let mut bits = mask;
    while bits != 0 {
        counts[bits.trailing_zeros() as usize] += n;
        bits &= bits - 1;
    }
}

// Keep color inputs for one full-resolution buffer, never proof IDs from
// a compacted window. The flags describe causes even when two colors agree.
#[derive(Clone, Copy)]
pub(super) struct Contribution {
    layer: u8,
    operand: u8,
    mode: u8,
    origins: u8,
    wide: bool,
    dark: bool,
    clipped: bool,
    half: bool,
    subtracted: bool,
    direct: bool,
    primary: u32,
    operand_hit: u32,
}

impl From<&Display<'_>> for Contribution {
    fn from(d: &Display<'_>) -> Self {
        let b = d.blend;
        let dark = d.c.brightness == 0;
        Self {
            layer: d.primary.layer,
            operand: b.operand as u8,
            mode: d.c.mode,
            origins: d.origins(),
            wide: d.c.wide,
            dark,
            clipped: b.clipped,
            half: b.half,
            subtracted: b.operand != Operand::None && d.c.subtract(),
            direct: d.primary.is_direct(),
            primary: if dark || b.clipped {
                0
            } else {
                d.primary.matched
            },
            operand_hit: if dark {
                0
            } else {
                d.secondary.map_or(0, |s| s.matched)
            },
        }
    }
}

#[derive(Default)]
pub(super) struct Totals {
    pairs: u64,
    main: [u64; 5],
    sub: [u64; 5],
    pub matches: [Matches; MAX_OFFSETS],
    frames: u64,
    pixels: u64,
    padding: u64,
    unrendered: u64,
    wide: u64,
    layers: [u64; 7],
    operands: [u64; 5],
    origins: [u64; 5],
    sampled: u64,
    clipped: u64,
    dark: u64,
    direct: u64,
    halved: u64,
    subtracted: u64,
    modes: [u64; 8],
}

fn counts<const N: usize>(keys: [&str; N], values: [u64; N]) -> Value {
    Value::Object(
        keys.into_iter()
            .zip(values)
            .map(|(k, v)| (k.to_string(), Value::from(v)))
            .collect(),
    )
}

impl Totals {
    fn pair(&mut self, pair: &Pair) {
        self.pairs += 1;
        note_mask(&mut self.main, pair.main.origins, 1);
        note_mask(&mut self.sub, pair.sub.origins, 1);
        for i in bits(pair.main.matched) {
            self.matches[i].main_pairs += 1;
        }
        for i in bits(pair.sub.matched) {
            self.matches[i].sub_pairs += 1;
        }
    }

    fn count(&mut self, sample: Contribution, start: PixelPoint, width: u16, height: u16) {
        for i in bits(sample.primary | sample.operand_hit) {
            self.matches[i].observe(1 << i, sample, start, width, height);
        }
        let n = u64::from(width) * u64::from(height);
        self.layers[sample.layer as usize] += n;
        self.operands[sample.operand as usize] += n;
        self.modes[sample.mode as usize] += n;
        self.wide += n * u64::from(sample.wide);
        self.dark += n * u64::from(sample.dark);
        self.clipped += n * u64::from(sample.clipped);
        self.halved += n * u64::from(sample.half);
        self.subtracted += n * u64::from(sample.subtracted);
        self.direct += n * u64::from(sample.direct);
        if sample.origins != 0 {
            self.sampled += n;
            note_mask(&mut self.origins, sample.origins, n);
        }
    }

    fn progressive(&mut self, d: &Display<'_>, frame: &Frame, x: usize, y: usize) {
        let point = PixelPoint {
            frame: frame.frame,
            x: x as u16,
            y: ((frame.top() + y) * frame.scale) as u16,
        };
        let height = frame.scale as u16;
        self.count(d.into(), point, if d.c.wide { 1 } else { height }, height);
    }

    // Interlaced pairs may be interspersed with progressive pairs. Visit
    // actual submitted coordinates in raster order, including retained rows.
    fn interlaced(&mut self, frame: &Frame, fields: &Fields) -> Result<()> {
        let first = frame.top() * 2;
        let mut missing = 0;
        for y in first..first + frame.lines * 2 {
            let start = y * 512;
            for (x, &contribution) in fields.surface[start..start + 512].iter().enumerate() {
                if let Some(sample) = contribution {
                    self.count(
                        sample,
                        PixelPoint {
                            frame: frame.frame,
                            x: x as u16,
                            y: y as u16,
                        },
                        1,
                        1,
                    );
                } else {
                    missing += 1;
                }
            }
        }
        let held = fields.last.retained_padding;
        let seed = fields.last.seeded;
        ensure!(missing == held + seed, "unaccounted SNES field pixels");
        self.padding += held;
        self.unrendered += seed;
        Ok(())
    }

    pub fn describe(&self) -> Value {
        json!({"frames":self.frames,"buffer_pixels":self.pixels,
            "padding_pixels":self.padding,"active_pixels":self.pixels-self.padding-self.unrendered,
            "wide_pixels":self.wide,"primary_layers":counts(LAYERS,self.layers),
            "modes":counts(["0","1","2","3","4","5","6","7"],self.modes),
            "operands":counts([Operand::None,Operand::Fixed,Operand::Sub,Operand::PreviousMain,Operand::LeftEdge].map(Operand::name),self.operands),
            "clipped_primary":self.clipped,"brightness_zero":self.dark,"halved":self.halved,
            "subtracted":self.subtracted,"direct_primary":self.direct,
            "before_math":{"pairs":self.pairs,"main_with_origin":counts(ORIGINS,self.main),
                "sub_with_origin":counts(ORIGINS,self.sub)},
            "with_memory_color_inputs":self.sampled,
            "with_input_origin":counts(ORIGINS,self.origins)})
    }
}

impl Frame {
    pub(super) fn width(&self) -> usize {
        256 * self.scale
    }
    pub(super) fn height(&self) -> usize {
        239 * self.scale
    }
    pub(super) fn top(&self) -> usize {
        if self.lines == 239 {
            0
        } else {
            7
        }
    }

    fn render_clock(&self, delta: u32) -> Result<u64> {
        self.start
            .checked_add(u64::from(delta))
            .context("SNES pixel render clock overflow")
    }

    pub fn replay(
        &self,
        raw: &[u8],
        samples: &Samples,
        output: &mut Vec<u8>,
        mut totals: Option<&mut Totals>,
        mut fields: Option<&mut Fields>,
    ) -> Result<()> {
        let stride = self.width() * 2;
        if let Some(f) = &mut fields {
            f.prepare(self, output)?;
        } else {
            output.clear();
            output.resize(stride * self.height(), 0);
        }
        if let Some(t) = &mut totals {
            t.frames += 1;
            t.pixels += (self.width() * self.height()) as u64;
            t.padding += (self.width() * self.scale * (239 - self.lines)) as u64;
        }
        let mut cut = 0;
        let mut clock = self.start;
        for (y, line) in raw.as_chunks::<{ 256 * PAIR_BYTES }>().0.iter().enumerate() {
            let row = (self.top() + y) * self.scale * stride;
            let mut previous: Option<Pair> = None;
            for (x, chunk) in line.as_chunks::<PAIR_BYTES>().0.iter().enumerate() {
                let pair = Pair::decode(chunk, x as u8, samples)
                    .with_context(|| format!("pixel pair x={x}, scanline={}", y + 1))?;
                let c = &pair.c;
                let master = self.render_clock(c.delta)?;
                ensure!(
                    c.cut >= cut && master >= clock && master <= self.end,
                    "render cut or clock regressed or escaped the frame"
                );
                if c.cut != cut || clock != master || (x == 0 && y == 0) {
                    samples.check_cut(c.cut, master)?;
                    cut = c.cut;
                    clock = master;
                }
                ensure!(
                    !c.interlaced || fields.is_some(),
                    "interlace bit in a progressive pixel profile"
                );
                let odd = c.interlaced && fields.as_ref().is_some_and(|f| f.latch.odd);
                let at = row + x * self.scale * 2 + usize::from(odd) * stride;
                let main = pair.display(None, false);
                let rgb = main.blend.rgb.to_le_bytes();
                if let Some(t) = &mut totals {
                    t.pair(&pair);
                }
                if c.wide {
                    ensure!(self.scale == 2, "wide pixel in a narrow framebuffer");
                    let sub = pair.display(previous.as_ref(), true);
                    ensure!(
                        sub.blend.operand != Operand::PreviousMain
                            || previous.as_ref().is_some_and(|p| p.c.wide),
                        "wide pixel without a valid previous-main latch"
                    );
                    output[at..at + 2].copy_from_slice(&sub.blend.rgb.to_le_bytes());
                    output[at + 2..at + 4].copy_from_slice(&rgb);
                    if let Some(f) = &mut fields {
                        f.surface[at / 2] = Some((&sub).into());
                        f.surface[at / 2 + 1] = Some((&main).into());
                    } else if let Some(t) = &mut totals {
                        t.progressive(&sub, self, x * 2, y);
                        t.progressive(&main, self, x * 2 + 1, y);
                    }
                } else {
                    output[at..at + 2].copy_from_slice(&rgb);
                    if self.scale == 2 {
                        output[at + 2..at + 4].copy_from_slice(&rgb);
                    }
                    if let Some(f) = &mut fields {
                        f.surface[at / 2..at / 2 + 2].fill(Some((&main).into()));
                    } else if let Some(t) = &mut totals {
                        t.progressive(&main, self, x * self.scale, y);
                    }
                }
                if let Some(f) = &mut fields {
                    if !c.interlaced {
                        output.copy_within(at..at + 4, at + stride);
                        f.surface.copy_within(at / 2..at / 2 + 2, at / 2 + 512);
                    }
                }
                previous = Some(pair);
            }
            if self.scale == 2 && fields.is_none() {
                output.copy_within(row..row + stride, row + stride);
            }
        }
        if let (Some(fields), Some(t)) = (fields, totals) {
            t.interlaced(self, fields)?;
        }
        Ok(())
    }

    pub fn pixel(&self, point: PixelPoint, output: &[u8]) -> Result<Value> {
        let x = usize::from(point.x);
        let y = usize::from(point.y);
        ensure!(
            x < self.width() && y < self.height(),
            "pixel outside {}x{} output",
            self.width(),
            self.height()
        );
        let at = 2 * (y * self.width() + x);
        let rgb = u16::from_le_bytes([output[at], output[at + 1]]);
        Ok(
            json!({"frame":self.frame,"x":x,"y":y,"width":self.width(),"height":self.height(),
            "bgr555":rgb,"rgb5":[rgb&31,(rgb>>5)&31,(rgb>>10)&31]}),
        )
    }

    pub fn explain(
        &self,
        point: PixelPoint,
        raw: &[u8],
        samples: &Samples,
        output: &[u8],
        history: &History<'_>,
    ) -> Result<Value> {
        let x = usize::from(point.x);
        let y = usize::from(point.y);
        let mut out = self.pixel(point, output)?;
        let line = y / self.scale;
        if !(self.top()..self.top() + self.lines).contains(&line) {
            out["padding"] = json!(true);
            return Ok(out);
        }
        let sy = line - self.top();
        let sx = x / self.scale;
        let pair_at = |column: usize| {
            let start = (sy * 256 + column) * PAIR_BYTES;
            Pair::decode(&raw[start..start + PAIR_BYTES], column as u8, samples)
        };
        let pair = pair_at(sx)?;
        let even_sub = pair.c.wide && x % 2 == 0;
        let previous = if even_sub && sx > 0 {
            Some(pair_at(sx - 1)?)
        } else {
            None
        };
        let display = pair.display(previous.as_ref(), even_sub);
        ensure!(
            out["bgr555"] == display.blend.rgb,
            "pixel explanation differs from replay"
        );
        out["padding"] = json!(false);
        out["pair_x"] = json!(sx);
        out["scanline"] = json!(sy + 1);
        out["row_cut"] = json!(pair.c.cut);
        out["master"] = json!(self.render_clock(pair.c.delta)?);
        out["registers"] = pair.c.describe();
        out["main"] = pair.main.describe(samples, history)?;
        out["sub"] = pair.sub.describe(samples, history)?;
        out["composition"] = display.describe(even_sub);
        if let Some(prev) = previous.as_ref() {
            out["previous_gate"] =
                json!({"pair_x":sx-1,"main_flags":prev.c.flags,"sub_priority":prev.sub.priority});
            if display.blend.operand == Operand::PreviousMain {
                out["previous_main"] = prev.main.describe(samples, history)?;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
