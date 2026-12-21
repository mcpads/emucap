//! OAM is a byte-addressed memory with a paired low table and a mirrored
//! high table. Preserve byte versions at each of the two sprite fetch stages.
use super::super::{source::Source, Cell, History, Samples};
use super::{
    registers::{describe, Registers},
    writer::{retain, Owner, Write},
    Event,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::rc::Rc;

#[derive(Clone, Default)]
struct Version {
    value: u8,
    writer: Owner,
    commit: Owner,
}

impl Version {
    fn describe(&self, offset: usize, h: &History<'_>) -> Value {
        let mut obj = json!({"offset":offset,"value":self.value});
        if let Some(commit) = &self.commit {
            obj["writer"] = self
                .writer
                .as_ref()
                .map_or_else(|| json!({"kind":"initial_oam_latch"}), |w| w.describe(h));
            // The low data byte comes from a previous latch. Report the
            // transaction that committed it even if both byte values match.
            if self
                .writer
                .as_ref()
                .is_none_or(|w| w.event.when != commit.event.when)
            {
                obj["committed_by"] = commit.describe(h);
            }
        } else {
            let image = h.power.expect("sprite version without power image");
            obj["writer"] = json!({"kind":"power_on","memory_type":"snesSpriteRam",
                "draw_index":image.oam_draw(offset),"byte_in_draw":offset%4});
        }
        obj
    }
}

#[derive(Default)]
pub(super) struct Oam {
    pub bytes: Vec<u8>,
    versions: Vec<Version>,
    cursor: u16,
    latch: Owner,
    pub commits: u64,
}

impl Oam {
    pub fn power(&mut self, bytes: [u8; 544]) {
        self.bytes = bytes.to_vec();
        self.versions = bytes
            .into_iter()
            .map(|value| Version {
                value,
                ..Default::default()
            })
            .collect();
    }
    pub fn retained(&mut self, visit: &mut impl FnMut(&mut Cell)) {
        retain(&mut self.latch, visit);
        for v in &mut self.versions {
            retain(&mut v.writer, visit);
            retain(&mut v.commit, visit);
        }
    }
    fn commit(&mut self, index: usize, writer: Owner, service: &Rc<Write>) {
        let value = writer.as_ref().map_or(0, |w| w.event.value);
        self.bytes[index] = value;
        self.versions[index] = Version {
            value,
            writer,
            commit: Some(service.clone()),
        };
        self.commits += 1;
    }

    pub fn cursor(&mut self, r: Event, reg: &Registers) -> Result<()> {
        ensure!(
            r.actor == 0 && r.value == 0 && r.aux == 0 && r.a <= 1 && r.c < 314,
            "invalid OAM cursor row"
        );
        if r.a == 0 {
            ensure!(
                !reg.blank() && matches!(r.c, 225 | 240),
                "invalid vertical blank OAM reload"
            );
            self.cursor = reg.oam_start();
        } else {
            self.cursor = (self.cursor + 1) & 1023;
        }
        ensure!(
            r.b == u32::from(self.cursor),
            "OAM cursor differs after reload or read"
        );
        Ok(())
    }

    pub fn write(&mut self, w: &Rc<Write>, reg: &mut Registers) -> Result<()> {
        let r = w.event;
        let port = r.a & 0xffff;
        if port == 0x2104 {
            ensure!(r.c < 4096, "unknown OAM write effect");
            let mut addr = r.c as usize & 1023;
            let redirected = r.c & 1024 != 0;
            let high = r.c & 2048 != 0;
            ensure!(
                !reg.blank() || !(redirected || high),
                "OAM redirect during forced blank"
            );
            if redirected {
                ensure!(
                    addr < 512 && addr.is_multiple_of(4),
                    "invalid OAM rendering address"
                );
            } else {
                ensure!(
                    addr == usize::from(self.cursor),
                    "OAM write differs from programmed address"
                );
            }
            if addr < 512 {
                if addr.is_multiple_of(2) {
                    self.latch = Some(w.clone());
                } else {
                    self.commit(addr - 1, self.latch.clone(), w);
                    self.commit(addr, Some(w.clone()), w);
                }
            }
            if high {
                addr = 512 | ((addr & 0x1f0) >> 4);
            }
            if addr >= 512 {
                if addr.is_multiple_of(2) {
                    self.latch = Some(w.clone());
                }
                self.commit(512 | (addr & 31), Some(w.clone()), w);
            }
            self.cursor = (self.cursor + 1) & 1023;
        } else {
            ensure!(
                r.c == 0 || (port == 0x2100 && r.c == 1 && reg.blank()),
                "unexpected display register effect"
            );
            if port < 0x4200 {
                reg.write(w);
                if matches!(port, 0x2102 | 0x2103) || r.c == 1 {
                    self.cursor = reg.oam_start();
                }
            }
        }
        Ok(())
    }
}

struct Position {
    row: Event,
    obsel: Owner,
    bytes: [Version; 3],
}

pub(super) struct Column {
    row: Event,
    pos: Position,
    bytes: [Version; 2],
    obsel: Owner,
    setini: Owner,
    odd: Option<bool>,
}

fn value(w: &Owner) -> u8 {
    w.as_ref().map_or(0, |s| s.event.value)
}

impl Position {
    fn read(row: Event, o: &Oam, r: &Registers) -> Result<Self> {
        ensure!(
            row.a <= 239 && row.b < 128 && row.actor == 0 && row.aux == 0,
            "invalid OAM position"
        );
        let i = row.b as usize;
        let bytes = [4 * i, 4 * i + 1, 512 + i / 4].map(|a| o.versions[a].clone());
        let obsel = r.selection();
        ensure!(
            row.value == value(&obsel) >> 5
                && row.c == u32::from_le_bytes([bytes[0].value, bytes[1].value, bytes[2].value, 0]),
            "sprite position or size differs from live OAM and OBSEL"
        );
        Ok(Self { row, obsel, bytes })
    }

    fn geometry(&self) -> (i32, i32, i32, i32) {
        const SIZE: [(i32, i32); 16] = [
            (8, 8),
            (8, 8),
            (8, 8),
            (16, 16),
            (16, 16),
            (32, 32),
            (16, 32),
            (16, 32),
            (16, 16),
            (32, 32),
            (64, 64),
            (32, 32),
            (64, 64),
            (64, 64),
            (32, 64),
            (32, 32),
        ];
        let high = self.bytes[2].value >> ((self.row.b % 4) * 2);
        let x = i32::from(self.bytes[0].value) - 256 * i32::from(high & 1);
        let y = i32::from(self.bytes[1].value);
        let (width, height) = SIZE[usize::from(self.row.value | (high & 2) << 2)];
        (x, y, width, height)
    }
}

impl Column {
    fn draw_x(&self) -> i32 {
        i32::from((self.row.c >> 16) as i16)
    }
    fn address(&self) -> Result<u32> {
        let (x, y, width, _) = self.pos.geometry();
        let dx = self.draw_x() - x;
        ensure!(
            dx >= 0 && dx < width && dx % 8 == 0,
            "sprite column falls outside its width"
        );
        let tile = i32::from(self.row.value);
        let attr = self.row.aux;
        let mut gap = self.row.a as i32 - y;
        if value(&self.setini) & 2 != 0 {
            // Mesen doubles the signed gap before mirroring and row selection.
            let odd = self.odd.context("interlaced OBJ fetch is not qualified")?;
            gap = gap * 2 + i32::from(odd);
        }
        // In rectangular modes the two squares flip independently.
        let line = if attr & 0x80 == 0 {
            gap
        } else if gap < width {
            width - 1 - gap
        } else {
            3 * width - 1 - gap
        };
        let col = if attr & 0x40 != 0 {
            (width - dx) / 8 - 1
        } else {
            dx / 8
        };
        let tile_id = (((tile >> 4) + (line >> 3)) & 15) << 4 | ((tile + col) & 15);
        let obsel = i32::from(value(&self.obsel));
        let extra = if attr & 1 == 0 || self.obsel.is_none() {
            0
        } else {
            (((obsel >> 3) & 3) + 1) << 12
        };
        Ok((((obsel & 7) << 13) + extra + (tile_id << 4) + (line & 7)) as u32 & 0x7fff)
    }

    pub fn verify(&self, source: &Source, x: u8, line: u32, samples: &Samples) -> Result<()> {
        let address = self.address()?;
        ensure!(
            self.row.actor == source.object
                && self.row.a == line
                && self.row.aux == source.detail
                && self.draw_x() + i32::from(source.x) == i32::from(x)
                && self.row.c & 0xffff == address
                && samples.sprite_address(source)? == address * 2,
            "selected sprite does not match its OAM fetch, column or CHR word"
        );
        Ok(())
    }

    pub fn describe(&self, h: &History<'_>) -> Value {
        let i = usize::from(self.row.actor);
        let (x, y, width, height) = self.pos.geometry();
        let mut info = json!({"index":i,"x":x,"y":y,"width":width,"height":height,"column_x":self.draw_x(),
            "chr_byte_offset":(self.row.c&0xffff)*2,"fetch_scanline":self.row.a,
            "position_fetch":self.pos.row.when.describe(),"attribute_fetch":self.row.when.describe(),
            "obsel_at_position":describe(&self.pos.obsel,h),"obsel_at_attributes":describe(&self.obsel,h),
            "oam":{"x":self.pos.bytes[0].describe(i*4,h),"y":self.pos.bytes[1].describe(i*4+1,h),
                "tile":self.bytes[0].describe(i*4+2,h),"attributes":self.bytes[1].describe(i*4+3,h),
                "high":self.pos.bytes[2].describe(512+i/4,h)}});
        if value(&self.setini) & 2 != 0 {
            info["setini_at_attributes"] = describe(&self.setini, h);
            info["obj_interlace"] = json!({"odd":self.odd,
                "vertical_gap":2*(self.row.a as i32-y)+i32::from(self.odd==Some(true))});
        }
        info
    }
}

#[derive(Default)]
pub(super) struct Fetches {
    position: Option<Position>,
    columns: Vec<Column>,
    odd: Option<bool>,
}

impl Fetches {
    pub fn new(odd: Option<bool>) -> Self {
        Self {
            odd,
            ..Self::default()
        }
    }

    pub fn position(&mut self, e: Event, o: &Oam, r: &Registers) -> Result<()> {
        self.position = Some(Position::read(e, o, r)?);
        Ok(())
    }
    pub fn column(&mut self, row: Event, o: &Oam, r: &Registers) -> Result<()> {
        let pos = self
            .position
            .take()
            .context("attribute fetch without a position")?;
        ensure!(
            row.b == pos.row.when.id
                && row.a == pos.row.a
                && u32::from(row.actor) == pos.row.b
                && row.c & 0x8000 == 0,
            "mismatched sprite fetch stages"
        );
        let start = 4 * usize::from(row.actor) + 2;
        let bytes = [o.versions[start].clone(), o.versions[start + 1].clone()];
        ensure!(
            bytes[0].value == row.value && bytes[1].value == row.aux,
            "tile or attributes differ from OAM at fetch"
        );
        self.columns.push(Column {
            row,
            pos,
            bytes,
            obsel: r.selection(),
            setini: r.setini_owner(),
            odd: self.odd,
        });
        Ok(())
    }
    pub fn selected(&self, id: u32) -> Result<&Column> {
        let i = self
            .columns
            .binary_search_by_key(&id, |c| c.row.when.id)
            .map_err(|_| {
                anyhow::anyhow!("sprite link does not identify an earlier attribute fetch")
            })?;
        Ok(&self.columns[i])
    }
}
