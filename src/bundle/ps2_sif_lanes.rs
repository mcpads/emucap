//! Recover the two independently clocked instruction streams from a single SIF field.
use super::event::EventEnvelope;
use super::instruction_block::{self, Schema};
use super::instruction_trace::number;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) const CLASSES: [&str; 4] = [
    "ps2_ee_instruction_block",
    "ps2_ee_instruction_fence",
    "ps2_iop_instruction_block",
    "ps2_iop_instruction_fence",
];
type Anchor = [u64; 4]; // next dispatch ordinal, PC, opcode, local tick
#[derive(Default)]
struct Processor {
    preceding: Option<[u64; 3]>,
    current: [u64; 3], // epoch, next ordinal, previous tick
    last: Anchor,
    field_rows: u64,
    total: u64,
    matched: u64,
    inherited: u64,
    anchors: BTreeMap<u64, Anchor>,
    hash: Sha256,
}
#[derive(Default)]
pub(super) struct Lanes {
    cpus: [Processor; 2],
    stage: usize,
}
impl Lanes {
    pub fn begin_field(&mut self, opening: [u64; 8]) -> Result<()> {
        ensure!(
            matches!(self.stage, 0 | 4),
            "incomplete paired processor lanes"
        );
        self.stage = 0;
        for (p, anchor) in self.cpus.iter_mut().zip(opening.as_chunks::<4>().0) {
            ensure!(
                p.preceding.is_none() || p.last == *anchor,
                "opening SIF anchor differs from preceding decoded instruction"
            );
            p.last = *anchor;
            p.field_rows = 0;
        }
        Ok(())
    }
    pub fn note(&mut self, anchors: [u64; 8]) -> Result<()> {
        ensure!(self.stage == 0, "SIF words following CPU blocks");
        for (p, a) in self.cpus.iter_mut().zip(anchors.as_chunks::<4>().0) {
            if a[0] == p.last[0] {
                ensure!(
                    a == &p.last,
                    "inherited SIF processor anchor differs from opening fence"
                );
                p.inherited += 1;
            } else {
                ensure!(
                    a[0] > p.last[0] && p.anchors.insert(a[0], *a).is_none_or(|old| old == *a),
                    "conflicting SIF CPU anchors"
                );
            }
        }
        Ok(())
    }
    pub fn event(&mut self, e: &EventEnvelope) -> Result<()> {
        ensure!(self.stage < 4, "extra joint CPU lane");
        let id = self.stage / 2;
        let p = &mut self.cpus[id];
        let epoch = number(e, "epoch")?;
        let ordinal = number(e, "ordinal")?;
        if e.class == CLASSES[2 * id + 1] {
            let closing = self.stage % 2 == 1;
            ensure!(
                epoch > 0 && e.payload["closing"] == closing,
                "wrong native processor fence"
            );
            let cursor = [epoch, ordinal, e.clock.tick];
            if closing {
                ensure!(
                    p.current[0] == epoch
                        && p.current[1] == ordinal
                        && p.current[2] <= e.clock.tick
                        && p.anchors.is_empty(),
                    "processor closing count, tick or SIF anchors differ"
                );
                p.preceding = Some(cursor);
            } else {
                ensure!(
                    p.preceding.is_none_or(|v| v == cursor)
                        && p.last[0] == ordinal
                        && p.last[3] <= e.clock.tick,
                    "processor opening count or tick differs at SIF seam"
                );
                p.current = cursor;
            }
            self.stage += 1;
            return Ok(());
        }
        ensure!(
            self.stage % 2 == 1
                && e.class == CLASSES[2 * id]
                && p.current[0] == epoch
                && p.current[1] == ordinal
                && e.clock.tick >= p.current[2],
            "unexpected CPU block, ordinal, tick or epoch"
        );
        let rows = number(e, "rows")?;
        let limit = if id == 0 { 16_000_000 } else { 4_000_000 };
        ensure!(
            (1..=instruction_block::MAX_ROWS).contains(&rows) && p.field_rows + rows <= limit,
            "CPU field exceeds native row budget"
        );
        let raw = e.payload["block_hex"]
            .as_str()
            .context("missing CPU block")?;
        ensure!(
            raw.len() <= instruction_block::MAX_BYTES * 2,
            "oversize CPU block"
        );
        let data = hex::decode(raw)?;
        let schema = if id == 0 {
            Schema::EmotionEngine
        } else {
            Schema::Iop
        };
        let h = instruction_block::header(schema, &data)?;
        ensure!(
            (h.ordinal, h.rows, h.tick) == (ordinal, rows, e.clock.tick),
            "CPU block header differs from recorded interval"
        );
        instruction_block::decode(schema, &data, |n, tick, pc, cells| {
            let next = n.checked_add(1).context("CPU ordinal overflow")?;
            let off = if id == 0 { 8 } else { 4 };
            let opcode = u32::from_le_bytes(cells[off..off + 4].try_into()?);
            p.last = [next, pc.into(), opcode.into(), tick];
            if let Some(a) = p.anchors.remove(&next) {
                ensure!(p.last == a, "SIF anchor differs from actual CPU decode");
                p.matched += 1;
            }
            p.hash.update(n.to_le_bytes());
            p.hash.update(tick.to_le_bytes());
            p.hash.update(cells);
            p.current = [epoch, next, tick];
            Ok(())
        })?;
        p.field_rows += rows;
        p.total += rows;
        Ok(())
    }
    pub fn end_field(&self, closing: [u64; 8]) -> Result<()> {
        ensure!(
            self.stage == 4
                && self
                    .cpus
                    .iter()
                    .zip(closing.as_chunks::<4>().0)
                    .all(|(p, a)| &p.last == a),
            "closing SIF anchors differ from last actual EE/IOP decode"
        );
        Ok(())
    }
    pub fn summary(self) -> Value {
        let cpus=self.cpus.map(|p|json!({"instructions":p.total,"matched_distinct_anchors":p.matched,"opening_anchor_references":p.inherited,"instructions_sha256":hex::encode(p.hash.finalize())}));
        json!({"ee":cpus[0],"iop":cpus[1]})
    }
}
