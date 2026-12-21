//! An earlier window can establish an initial PPU value without identifying
//! its writer. This stays outside the copy and arithmetic ledgers.
use super::{
    ledger::{Cell, Gap, Origin, Row},
    Reader,
};
use anyhow::{ensure, Result};
use serde::Serialize;

#[derive(Default, Serialize)]
pub(super) struct InitialPpu {
    #[serde(skip)]
    vram: Vec<Option<u8>>,
    #[serde(skip)]
    cgram: Vec<Option<u8>>,
    // These counts describe the entire capture, independent of query filters.
    reads: u64,
    whole_reads: u64,
    byte_reads: u64,
}

impl InitialPpu {
    // Called after all rows in the window. Only bytes with *no* preceding
    // read or commit can obtain a baseline. A later snapshot cannot turn
    // an already-observed renderer value into an independent measurement.
    pub fn remember(
        &mut self,
        palette: bool,
        memory: &[Option<Cell>],
        offset: usize,
        data: &[u8],
    ) -> Result<()> {
        let baseline = if palette {
            &mut self.cgram
        } else {
            &mut self.vram
        };
        ensure!(
            offset <= memory.len() && data.len() <= memory.len() - offset,
            "initial snapshot outside physical memory"
        );
        baseline.resize(memory.len(), None);
        for (i, &byte) in data.iter().enumerate() {
            let at = offset + i;
            if memory[at].is_none() {
                ensure!(
                    *baseline[at].get_or_insert(byte) == byte,
                    "initial PPU snapshots differ without a write at byte {at:#x}"
                );
            }
        }
        Ok(())
    }

    pub fn check(&mut self, reader: Reader, row: Row, cells: &[Cell]) -> Result<()> {
        let baseline = if reader == Reader::Palette {
            &self.cgram
        } else {
            &self.vram
        };
        let mut lanes = 0;
        for (i, cell) in cells.iter().enumerate() {
            if matches!(
                cell.root,
                Origin::Unknown(Gap::PpuBeforeWindow) | Origin::PowerOn(_)
            ) {
                let at = row.offset as usize + i;
                if let Some(Some(value)) = baseline.get(at) {
                    ensure!(
                        cell.value == *value,
                        "renderer read differs from earlier PPU snapshot at frame {} byte {at:#x}",
                        row.frame
                    );
                    lanes += 1;
                }
            }
        }
        let count = u64::from(row.owner);
        if lanes != 0 {
            self.reads += count;
            self.byte_reads += count * lanes as u64;
            if lanes == cells.len() {
                self.whole_reads += count;
            }
        }
        Ok(())
    }
}
