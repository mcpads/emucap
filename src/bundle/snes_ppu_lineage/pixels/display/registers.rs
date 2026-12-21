//! Effective controls at composition, including the independently writable
//! components of COLDATA. Ports shared by scroll and Mode 7 have separate latches.
use super::super::{color::Controls, History};
use super::writer::{retain, Owner, Write};
use crate::bundle::snes_ppu_lineage::ledger::Cell;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::rc::Rc;

const N: usize = 0x34;

pub(super) fn describe(owner: &Owner, h: &History<'_>) -> Value {
    owner
        .as_ref()
        .map_or_else(|| json!({"kind":"power_on"}), |w| w.describe(h))
}

#[derive(Default)]
struct Word {
    value: u16,
    low: Owner,
    fine: Owner,
}

pub(super) struct Registers {
    latest: [Owner; N],
    value: [u8; N],
    fixed: u16,
    rgb: [Owner; 3],
    reset_blank: bool,
    h: Owner,
    hv: Owner,
    m7: Owner,
    scroll: [Word; 8],
    affine: [Word; 8],
}

impl Default for Registers {
    fn default() -> Self {
        let mut value = [0; N];
        value[0] = 0x80;
        Self {
            value,
            latest: std::array::from_fn(|_| None),
            fixed: 0,
            rgb: Default::default(),
            reset_blank: false,
            h: None,
            hv: None,
            m7: None,
            scroll: Default::default(),
            affine: Default::default(),
        }
    }
}

fn byte(w: &Owner) -> u16 {
    w.as_ref().map_or(0, |s| u16::from(s.event.value))
}

impl Registers {
    pub fn retained(&mut self, visit: &mut impl FnMut(&mut Cell)) {
        for w in self.latest.iter_mut().chain(&mut self.rgb).chain([
            &mut self.h,
            &mut self.hv,
            &mut self.m7,
        ]) {
            retain(w, visit);
        }
        for item in self.scroll.iter_mut().chain(&mut self.affine) {
            retain(&mut item.low, visit);
            retain(&mut item.fine, visit);
        }
    }
    pub fn reset(&mut self) {
        self.value[0] |= 0x80;
        self.reset_blank = true;
    }
    pub fn blank(&self) -> bool {
        self.value[0] & 0x80 != 0
    }
    pub fn selection(&self) -> Owner {
        self.latest[1].clone()
    }
    pub fn setini(&self) -> u8 {
        self.value[0x33]
    }
    pub fn setini_owner(&self) -> Owner {
        self.latest[0x33].clone()
    }
    pub fn oam_start(&self) -> u16 {
        (u16::from(self.value[2]) | u16::from(self.value[3] & 1) << 8) << 1
    }
    pub fn write(&mut self, writer: &Rc<Write>) {
        let i = (writer.event.a & 0xff) as usize;
        let value = writer.event.value;
        self.value[i] = value;
        self.latest[i] = Some(writer.clone());
        if i == 0 {
            self.reset_blank = false;
        }
        if i == 0x32 {
            for (channel, owner) in self.rgb.iter_mut().enumerate() {
                if value & (0x20 << channel) != 0 {
                    let shift = channel * 5;
                    self.fixed = (self.fixed & !(31 << shift)) | (u16::from(value & 31) << shift);
                    *owner = Some(writer.clone());
                }
            }
        }
        if matches!(i, 0x0d..=0x14) {
            let horizontal = i % 2 == 1;
            let mut low = byte(&self.hv);
            let word = &mut self.scroll[i - 0x0d];
            word.low = self.hv.clone();
            if horizontal {
                low = (low & !7) | (byte(&self.h) & 7);
                word.fine = self.h.clone();
                self.h = Some(writer.clone());
            }
            word.value = (u16::from(value & 3) << 8) | low;
            self.hv = Some(writer.clone());
        }
        if matches!(i, 0x0d | 0x0e | 0x1b..=0x20) {
            let k = if i < 0x10 { i - 0x0d } else { i - 0x1b + 2 };
            let mask = if k < 2 { 0x1fff } else { 0xffff };
            let word = &mut self.affine[k];
            word.value = ((u16::from(value) << 8) | byte(&self.m7)) & mask;
            word.low = self.m7.replace(writer.clone());
        }
    }

    fn window(&self, layer: usize, x: u8) -> bool {
        let r = &self.value;
        let mask = (r[0x23 + layer / 2] >> (4 * (layer % 2))) & 15;
        let test = |i: usize| {
            (r[0x26 + 2 * i] <= x && x <= r[0x27 + 2 * i]) ^ (mask & (1 << (2 * i)) != 0)
        };
        match mask & 10 {
            0 => false,
            2 => test(0),
            8 => test(1),
            _ => match (r[0x2a + layer / 4] >> (2 * (layer % 4))) & 3 {
                0 => test(0) || test(1),
                1 => test(0) && test(1),
                2 => test(0) ^ test(1),
                _ => test(0) == test(1),
            },
        }
    }

    pub fn check(&self, c: &Controls, x: u8, layers: [u8; 2]) -> Result<()> {
        let r = &self.value;
        let mode = r[5] & 7;
        ensure!(
            c.blank == self.blank()
                && c.brightness == r[0] & 15
                && c.mode == mode
                && c.bg3_priority == (r[5] & 8 != 0)
                && c.mosaic == r[6] & 15
                && c.size == 1 + (r[6] >> 4)
                && c.interlaced == (self.setini() & 1 != 0)
                && c.ext_bg == (r[0x33] & 64 != 0)
                && c.wide == (r[0x33] & 8 != 0 || matches!(mode, 5 | 6)),
            "display mode, blanking, brightness or mosaic differs from register writes"
        );
        let math = r[0x30] >> 6
            | (r[0x30] >> 2) & 12
            | (r[0x31] & 0x80) >> 3
            | (r[0x31] & 0x40) >> 1
            | (r[0x30] & 2) << 5
            | (u8::from(self.window(5, x)) << 7);
        ensure!(
            c.fixed == self.fixed
                && c.mask == r[0x31] & 63
                && c.direct == (r[0x30] & 1 != 0)
                && c.math == math,
            "display color math, fixed color or window differs from register writes"
        );
        for (side, layer) in layers.into_iter().enumerate() {
            if layer < 5 {
                let bit = 1 << layer;
                ensure!(
                    r[0x2c + side] & bit != 0
                        && (r[0x2e + side] & bit == 0 || !self.window(layer as usize, x)),
                    "selected display layer disabled or window-masked"
                );
            }
        }
        Ok(())
    }

    pub fn describe(&self, layers: [u8; 2], h: &History<'_>) -> Value {
        let mut regs = json!({});
        let mut add = |i: usize| {
            let key = format!("21{i:02X}");
            regs[&key] = json!({"value":self.value[i],"writer":describe(&self.latest[i],h)});
        };
        for i in [0, 1, 5, 6].into_iter().chain(0x23..=0x33) {
            add(i);
        }
        let mut scroll = json!({});
        let mut affine = json!({});
        for layer in layers.into_iter().filter(|&l| l < 4).map(usize::from) {
            if self.value[5] & 7 == 7 {
                add(0x1a);
                for (i, item) in self.affine.iter().enumerate() {
                    let port = if i < 2 { i + 0x0d } else { i + 0x19 };
                    affine[format!("21{port:02X}")] = json!({"value":item.value,
                        "upper":describe(&self.latest[port],h),"latch":describe(&item.low,h)});
                }
            } else {
                add(7 + layer);
                add(0x0b + layer / 2);
                for i in layer * 2..layer * 2 + 2 {
                    let item = &self.scroll[i];
                    let key = format!("{:04X}", 0x210d + i);
                    scroll[&key] = json!({"value":item.value,"upper":describe(&self.latest[0x0d+i],h),
                        "hv_latch":describe(&item.low,h)});
                    if i % 2 == 0 {
                        scroll[&key]["fine_latch"] = describe(&item.fine, h);
                    }
                }
            }
        }
        if self.reset_blank {
            regs["2100"]["forced_blank_source"] = json!("reset");
        }
        json!({"registers":regs,"scroll_at_draw":scroll,"mode7_at_draw":affine,
            "fixed_color":{"bgr555":self.fixed,"red":describe(&self.rgb[0],h),
                "green":describe(&self.rgb[1],h),"blue":describe(&self.rgb[2],h)}})
    }
}
