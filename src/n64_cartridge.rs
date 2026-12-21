//! File coordinates for the raw image supplied to Mupen64Plus ROM_OPEN.
use anyhow::{bail, Result};
use serde::Serialize;

const CART_BASE: u64 = 0x1000_0000;
pub(crate) const MAX_CART_BYTES: u64 = 0x0400_0000;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ByteOrder {
    Z64,
    V64,
    N64,
}

impl ByteOrder {
    pub(crate) fn from_image(image: &[u8]) -> Result<Self> {
        match image.get(..4) {
            Some([0x80, 0x37, 0x12, 0x40]) => Ok(Self::Z64),
            Some([0x37, 0x80, 0x40, 0x12]) if image.len().is_multiple_of(2) => Ok(Self::V64),
            Some([0x40, 0x12, 0x37, 0x80]) if image.len().is_multiple_of(4) => Ok(Self::N64),
            _ => bail!("unrecognized raw N64 cartridge signature or length"),
        }
    }

    pub(crate) fn file_offset(self, logical: usize) -> usize {
        logical
            ^ match self {
                Self::Z64 => 0,
                Self::V64 => 1,
                Self::N64 => 3,
            }
    }

    pub(crate) fn fetch(self, image: &[u8], physical: u64) -> Option<([usize; 4], u32)> {
        let offset = usize::try_from(physical.checked_sub(CART_BASE)?).ok()?;
        if !offset.is_multiple_of(4) {
            return None;
        }
        let lanes = [0, 1, 2, 3].map(|i| self.file_offset(offset + i));
        let [a, b, c, d] = lanes;
        Some((
            lanes,
            u32::from_be_bytes([
                *image.get(a)?,
                *image.get(b)?,
                *image.get(c)?,
                *image.get(d)?,
            ]),
        ))
    }
}
