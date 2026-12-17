//! The PPU exchanges buffers on scanline zero. Only one previous submission
//! can supply a visible line: odd/even alternates, and every pair writes at
//! least the current parity. Empty seed pixels carry no PPU read or writer.
use super::{
    render::{Contribution, Frame},
    PixelPoint, PAIR_BYTES,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const FULL: usize = 512 * 478;

#[derive(Clone, Copy, Default)]
pub(super) struct Latch {
    pub odd: bool,
    pub copied: bool,
    start: bool,
    pub rows: usize,
    pub active: bool,
}

impl Latch {
    fn same_parity(&self, y: u16) -> bool {
        y & 1 == u16::from(self.odd)
    }

    pub fn check_setini(&self, setini: u8, overscan: bool) -> Result<()> {
        ensure!(
            self.start == (setini & 1 != 0) && overscan == (setini & 4 != 0),
            "screen mode or overscan at field latch differs from SETINI"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Coverage {
    written: u64,
    retained: u64,
    pub seeded: u64,
    pub retained_padding: u64,
    border: u64,
    interlaced_pairs: u64,
}

impl Coverage {
    fn add(&mut self, other: Self) {
        self.written += other.written;
        self.retained += other.retained;
        self.seeded += other.seeded;
        self.retained_padding += other.retained_padding;
        self.border += other.border;
        self.interlaced_pairs += other.interlaced_pairs;
    }
    fn describe(&self) -> Value {
        json!({"written_pixels":self.written,"retained_pixels":self.retained,
               "zero_seed_pixels":self.seeded,"carried_border_pixels":self.retained_padding,
               "border_pixels":self.border,"interlaced_pairs":self.interlaced_pairs})
    }
}

#[derive(Default)]
pub(super) struct Fields {
    pub latch: Latch,
    pub last: Coverage,
    pub surface: Vec<Option<Contribution>>,
    pub pending: Vec<Value>,
    previous_hash: Option<String>,
    previous_lines: usize,
    current_hash: Option<String>,
    current_lines: usize,
    selected: Coverage,
    interlaced_frames: u64,
    mixed_frames: u64,
    copies: u64,
    digest: Sha256,
}

fn flag(p: &Value, name: &str) -> Result<bool> {
    ensure!(
        p[name] == 0 || p[name] == 1,
        "invalid SNES field flag {name}"
    );
    Ok(p[name] == 1)
}

impl Fields {
    pub fn begin(p: &Value) -> Result<()> {
        ensure!(
            p["field_odd"] == 0
                && p["field_copy"] == 0
                && p["field_start"] == 0
                && p["field_latch_rows"] == 0
                && p["field_base_sha256"] == hex::encode(Sha256::digest([])),
            "invalid SNES field opening fence"
        );
        Ok(())
    }

    pub fn latch(&mut self, p: &Value, screen: &Frame, raw: &[u8], selected: bool) -> Result<()> {
        let odd = flag(p, "field_odd")?;
        let copied = flag(p, "field_copy")?;
        let start = flag(p, "field_start")?;
        let rows = p["field_latch_rows"]
            .as_u64()
            .filter(|n| *n <= 100_000)
            .context("missing field latch cut")? as usize;
        let pairs = raw.as_chunks::<PAIR_BYTES>().0;
        let interlaced = |bytes: &&[u8; PAIR_BYTES]| bytes[75] & 16 != 0;
        let count = pairs.iter().filter(interlaced).count();
        let active = start || count != 0;
        // Reset starts the first observed field with an even row. Frame
        // numbers are admission data, independent of the user's selection.
        ensure!(
            odd == screen.frame.is_multiple_of(2),
            "SNES field parity differs from reset sequence"
        );
        ensure!(
            !active || screen.scale == 2,
            "interlaced frame requires a 512-wide output"
        );
        self.previous_hash = self.current_hash.take();
        self.previous_lines = self.current_lines;
        let have_previous = self.previous_hash.is_some();
        ensure!(
            !have_previous || self.latch.active == copied,
            "field copy differs from previous submission"
        );
        let retained = copied && have_previous;
        let base = p["field_base_sha256"]
            .as_str()
            .context("missing field base")?;
        let expected = if retained {
            self.previous_hash.clone().unwrap()
        } else if active || copied {
            hex::encode(Sha256::digest(vec![0; FULL * 2]))
        } else {
            hex::encode(Sha256::digest([]))
        };
        ensure!(
            base == expected,
            "field base differs from prior output or verified zero seed"
        );
        self.current_hash = Some(
            p["output_sha256"]
                .as_str()
                .context("missing field output digest")?
                .to_owned(),
        );
        self.current_lines = screen.lines;
        self.latch = Latch {
            odd,
            copied,
            start,
            rows,
            active,
        };
        self.interlaced_frames += u64::from(active);
        self.mixed_frames += u64::from(count > 0 && count < pairs.len());
        self.copies += u64::from(copied);
        let carry = (count * 2) as u64;
        // The PPU clears the top fourteen and bottom sixteen rows of the
        // submitted 224-line frame. Switching to overscan can expose them.
        let old_border = if retained && screen.lines == 239 && self.previous_lines == 224 {
            (2 * pairs[..7 * 256]
                .iter()
                .chain(&pairs[231 * 256..])
                .filter(interlaced)
                .count()) as u64
        } else {
            0
        };
        self.last = Coverage {
            written: (screen.lines * screen.scale * screen.width()) as u64 - carry,
            retained: if retained { carry - old_border } else { 0 },
            seeded: if retained { 0 } else { carry },
            retained_padding: old_border,
            border: ((239 - screen.lines) * screen.scale * screen.width()) as u64,
            interlaced_pairs: count as u64,
        };
        if selected {
            self.selected.add(self.last);
        }
        self.digest.update(screen.frame.to_le_bytes());
        self.digest
            .update([u8::from(odd), u8::from(copied), u8::from(start)]);
        self.digest.update((rows as u32).to_le_bytes());
        self.digest.update(hex::decode(base)?);
        Ok(())
    }

    pub fn prepare(&mut self, screen: &Frame, output: &mut Vec<u8>) -> Result<()> {
        ensure!(
            self.latch.active && screen.scale == 2,
            "invalid field dimensions"
        );
        if self.has_previous() {
            ensure!(
                output.len() == FULL * 2 && self.surface.len() == FULL,
                "missing previous SNES field"
            );
        } else {
            output.clear();
            output.resize(FULL * 2, 0);
            self.surface.clear();
            self.surface.resize(FULL, None);
        }
        if screen.lines == 224 {
            for span in [0..14 * 512, 462 * 512..FULL] {
                output[span.start * 2..span.end * 2].fill(0);
                self.surface[span].fill(None);
            }
        }
        Ok(())
    }

    fn has_previous(&self) -> bool {
        self.latch.copied && self.previous_hash.is_some()
    }

    pub fn describe(&self, p: &Value) -> Value {
        json!({"odd":self.latch.odd,"copied":self.latch.copied,"interlaced_at_latch":self.latch.start,
            "interlaced":self.latch.active,"latch_rows":self.latch.rows,
            "base_sha256":p["field_base_sha256"],"coverage":self.last.describe()})
    }

    pub fn report(&self) -> Value {
        json!({"interlaced_frames":self.interlaced_frames,"mixed_frames":self.mixed_frames,
            "copied_buffers":self.copies,"latch_stream_sha256":hex::encode(self.digest.clone().finalize()),
            "selected":self.selected.describe()})
    }

    // A request for the next submission can use this frame only at its
    // freshly written parity. Resolve those few points before compacting
    // memory, OAM, arithmetic and register histories at the window seam.
    pub fn anticipate(&self, screen: &Frame, p: PixelPoint) -> bool {
        self.latch.active
            && p.frame == screen.frame + 1
            && self.latch.same_parity(p.y)
            && (screen.top()..screen.top() + screen.lines).contains(&(usize::from(p.y) / 2))
    }

    pub fn owner(&self, screen: &Frame, p: PixelPoint, raw: &[u8]) -> Result<Owner> {
        let (x, y) = (usize::from(p.x), usize::from(p.y));
        ensure!(
            x < screen.width() && y < screen.height(),
            "pixel outside {}x{} output",
            screen.width(),
            screen.height()
        );
        let line = y / screen.scale;
        if !(screen.top()..screen.top() + screen.lines).contains(&line) {
            return Ok(Owner::Border);
        }
        let i = (line - screen.top()) * 256 + x / screen.scale;
        let interlace = raw[i * PAIR_BYTES + 75] & 16 != 0;
        Ok(if !interlace || self.latch.same_parity(p.y) {
            Owner::Drawn(interlace)
        } else if !self.has_previous() {
            Owner::Zero
        } else if self.previous_lines == 224 && !(7..231).contains(&line) {
            Owner::OldBorder
        } else {
            Owner::Carried
        })
    }

    pub fn source(&self, owner: Owner, frame: u64) -> Value {
        let odd = self.latch.odd;
        match owner {
            Owner::Drawn(interlaced) => {
                json!({"kind":"current","frame":frame,"odd":odd,"interlaced_pair":interlaced})
            }
            Owner::Border => json!({"kind":"border","frame":frame}),
            Owner::Zero => json!({"kind":"zero_seed","frame":null}),
            Owner::OldBorder | Owner::Carried => {
                json!({"kind":if owner==Owner::Carried {"previous_field"}else{"previous_border"},
                "frame":frame-1,"odd":!odd,"output_sha256":self.previous_hash})
            }
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Owner {
    Drawn(bool),
    Border,
    Zero,
    OldBorder,
    Carried,
}

#[cfg(test)]
#[path = "fields_tests.rs"]
mod tests;
