//! Integer SNES color math in the native composition order.
use super::source::Source;
use anyhow::{ensure, Result};
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub(super) struct Controls {
    pub cut: u32,
    pub delta: u32,
    pub mode: u8,
    pub blank: bool,
    pub bg3_priority: bool,
    pub direct: bool,
    pub ext_bg: bool,
    pub wide: bool,
    pub interlaced: bool,
    pub brightness: u8,
    pub mask: u8,
    pub flags: u8,
    pub mosaic: u8,
    pub size: u8,
    pub fixed: u16,
    pub math: u8,
}

fn covers(mode: u8, inside: bool) -> bool {
    match mode & 3 {
        0 => false,
        1 => !inside,
        2 => inside,
        _ => true,
    }
}

impl Controls {
    pub fn decode(raw: &[u8]) -> Result<Self> {
        let mode = raw[10];
        let c = Self {
            cut: u32::from_le_bytes(raw[0..4].try_into().unwrap()),
            delta: u32::from_le_bytes(raw[4..8].try_into().unwrap()),
            fixed: u16::from_le_bytes([raw[8], raw[9]]),
            mode: mode & 7,
            blank: mode & 8 != 0,
            bg3_priority: mode & 16 != 0,
            direct: mode & 32 != 0,
            ext_bg: mode & 64 != 0,
            wide: mode & 128 != 0,
            interlaced: raw[11] & 16 != 0,
            brightness: raw[11] & !16,
            mask: raw[12],
            math: raw[13],
            flags: raw[14],
            mosaic: raw[15] >> 4,
            size: (raw[15] & 15) + 1,
        };
        ensure!(
            c.brightness <= 15
                && c.fixed <= 0x7fff
                && c.mask <= 63
                && (c.wide || !matches!(c.mode, 5 | 6)),
            "invalid SNES display controls"
        );
        Ok(c)
    }

    pub fn subtract(&self) -> bool {
        self.math & 16 != 0
    }
    pub fn describe(&self) -> Value {
        json!({"mode":self.mode,"forced_blank":self.blank,"wide":self.wide,"brightness":self.brightness,
            "mode1_bg3_priority":self.bg3_priority,"direct_color_enabled":self.direct,"ext_bg":self.ext_bg,
            "mosaic_mask":self.mosaic,"mosaic_size":self.size,"fixed_bgr555":self.fixed,
            "math_mask":self.mask,"clip_mode":self.math&3,"prevent_mode":(self.math>>2)&3,
            "inside_color_window":self.math&128!=0,"add_subscreen":self.math&64!=0,
            "subtract":self.math&16!=0,"halve":self.math&32!=0,"main_flags":self.flags})
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Operand {
    None,
    Fixed,
    Sub,
    PreviousMain,
    LeftEdge,
}

impl Operand {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Fixed => "fixed",
            Self::Sub => "sub",
            Self::PreviousMain => "previous_main",
            Self::LeftEdge => "left_edge_zero",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Blend {
    pub rgb: u16,
    pub before_brightness: u16,
    pub clipped: bool,
    pub prevented: bool,
    pub eligible: bool,
    pub half: bool,
    pub operand: Operand,
    pub other: u16,
}

impl Controls {
    // Wide even columns take their eligibility and sub priority from x-1,
    // but use this column's color window and registers. At x=0 the opposite
    // color is black and eligibility is taken from this pair.
    pub fn compose(
        &self,
        primary: &Source,
        other: Option<&Source>,
        gate: Gate,
        sub: bool,
    ) -> Blend {
        let inside = self.math & 128 != 0;
        let clipped = covers(self.math, inside);
        let prevented = covers(self.math >> 2, inside);
        let a = if clipped { 0 } else { primary.rgb };
        let use_sub = self.math & 64 != 0;
        let operand = if !gate.enabled || prevented {
            Operand::None
        } else if !use_sub || !gate.sub_visible {
            Operand::Fixed
        } else if !sub {
            Operand::Sub
        } else if other.is_some() {
            Operand::PreviousMain
        } else {
            Operand::LeftEdge
        };
        let b = match operand {
            Operand::Fixed => self.fixed,
            Operand::None | Operand::LeftEdge => 0,
            _ => other.unwrap().rgb,
        };
        let half = operand != Operand::None
            && self.math & 32 != 0
            && (!clipped || self.math & 3 == 3)
            && (!use_sub || gate.sub_visible);
        let mut color = a;
        if operand != Operand::None {
            let channel = |shift: u32| {
                let left = (a >> shift) & 31;
                let right = (b >> shift) & 31;
                let sum = if self.math & 16 != 0 {
                    left.saturating_sub(right)
                } else {
                    left + right
                };
                (sum >> u8::from(half)).min(31) << shift
            };
            color = channel(0) | channel(5) | channel(10);
        }
        let rgb = match self.brightness {
            15 => color,
            0 => 0,
            n => {
                let channel = |shift: u32| ((((color >> shift) & 31) * u16::from(n)) / 15) << shift;
                channel(0) | channel(5) | channel(10)
            }
        };
        Blend {
            rgb,
            before_brightness: color,
            clipped,
            prevented,
            eligible: gate.enabled,
            half,
            operand,
            other: b,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Gate {
    pub enabled: bool,
    pub sub_visible: bool,
}
