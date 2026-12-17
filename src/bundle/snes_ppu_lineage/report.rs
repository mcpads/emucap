use super::alu::{History, Proof};
use super::ledger::{Cell, Gap, Kind, Origin, Row, Step, TAIL};
use anyhow::{bail, ensure, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reader {
    BgChr,
    ObjChr,
    BgMap,
    Palette,
    Mode7Map,
    Mode7Chr,
    BgHOffset,
    BgVOffset,
}

impl Reader {
    pub(super) fn byte(self) -> bool {
        matches!(self, Self::Mode7Map | Self::Mode7Chr)
    }

    pub(super) fn valid_offset(self, at: u32) -> bool {
        let end = match self {
            Self::Palette => 512,
            Self::Mode7Map | Self::Mode7Chr => 0x8000,
            _ => 0x10000,
        };
        at < end && (at & 1) == u32::from(self == Self::Mode7Chr)
    }
}

impl FromStr for Reader {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "bg_chr" => Ok(Self::BgChr),
            "obj_chr" => Ok(Self::ObjChr),
            "bg_map" => Ok(Self::BgMap),
            "palette" => Ok(Self::Palette),
            "mode7_map" => Ok(Self::Mode7Map),
            "mode7_chr" => Ok(Self::Mode7Chr),
            "bg_h_offset" => Ok(Self::BgHOffset),
            "bg_v_offset" => Ok(Self::BgVOffset),
            _ => bail!("unknown SNES renderer reader"),
        }
    }
}

#[derive(Clone, Copy, Serialize)]
pub struct Query {
    pub reader: Option<Reader>,
    pub address: Option<u32>,
    pub frame: Option<u64>,
    #[serde(skip_serializing_if = "super::PixelRequests::is_empty")]
    pub pixels: super::PixelRequests,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pixel_prg_offset: Option<u32>,
    #[serde(skip_serializing_if = "super::PrgOffsets::is_empty")]
    pub pixel_prg_offsets: super::PrgOffsets,
    pub examples: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_gap: Option<Gap>,
    #[serde(skip_serializing_if = "is_false")]
    pub gap_sites: bool,
    pub require_wram: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub require_sram: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub require_computed: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub require_power_on: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Query {
    pub(super) fn offsets(&self) -> &[u32] {
        match &self.pixel_prg_offset {
            Some(offset) => std::slice::from_ref(offset),
            None => self.pixel_prg_offsets.as_slice(),
        }
    }

    pub(super) fn validate(self, start: u64, end: u64) -> Result<()> {
        ensure!(
            self.pixel_prg_offset.is_none() || self.pixel_prg_offsets.is_empty(),
            "use either a single PRG byte or a batch"
        );
        ensure!(
            !self.require_computed
                || (!self.require_sram && !self.require_wram && self.example_gap.is_none()),
            "a computed read cannot require a copy path or gap example"
        );
        ensure!(
            !self.require_power_on
                || (!self.require_computed
                    && !self.require_wram
                    && !self.require_sram
                    && self.example_gap.is_none()),
            "a power-on read cannot require a copy path, calculation or gap example"
        );
        ensure!(self.examples <= 16, "at most 16 example reads per reader");
        ensure!(
            self.example_gap.is_none()
                || (self.examples != 0 && !self.require_wram && !self.require_sram),
            "a gap query requires examples and cannot require a complete WRAM or SRAM path"
        );
        ensure!(
            self.frame.is_none_or(|f| (start..end).contains(&f)),
            "selected frame outside the recording"
        );
        self.pixels.validate(start, end, self.frame)?;
        if let Some(addr) = self.address {
            let Some(reader) = self.reader else {
                bail!("an address needs a renderer reader")
            };
            ensure!(
                reader.valid_offset(addr),
                "byte offset outside the reader's range or lane (odd for mode7_chr, even otherwise)"
            );
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Report {
    query: Query,
    pub rom_reads: u64,
    pub prg_operand_reads: u64,
    observe_immediate: bool,
    observe_sram: bool,
    observe_alu: bool,
    pub alu_begins: u64,
    pub alu_ends: u64,
    pub alu_reads: u64,
    pub sram_reads: u64,
    pub sram_commits: u64,
    pub wram_reads: u64,
    pub wram_commits: u64,
    pub vram_commits: u64,
    pub cgram_commits: u64,
    pub accumulator_dispatches: u64,
    stats: BTreeMap<Reader, Stats>,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            reader: None,
            address: None,
            frame: None,
            pixels: Default::default(),
            pixel_prg_offset: None,
            pixel_prg_offsets: Default::default(),
            examples: 1,
            example_gap: None,
            gap_sites: false,
            require_wram: false,
            require_sram: false,
            require_computed: false,
            require_power_on: false,
        }
    }
}

#[derive(Default)]
struct Stats {
    versions: u64,
    reads: u64,
    via_wram: u64,
    via_sram_only: u64,
    via_sram: u64,
    via_both: u64,
    with_sram: u64,
    max_sram_copies: u32,
    direct: u64,
    power_on: u64,
    power_on_byte_reads: u64,
    mixed_power_on: u64,
    computed: u64,
    computed_byte_reads: u64,
    computed_with_stz: u64,
    computed_without_prg: u64,
    mixed: u64,
    partial: u64,
    unresolved: u64,
    from_stz: u64,
    from_prg_operands: u64,
    prg_operand_bytes: u64,
    missing_bytes: BTreeMap<Gap, u64>,
    gap_sites: BTreeMap<Gap, GapSites>,
    addresses: BTreeSet<u32>,
    via_addresses: BTreeSet<u32>,
    sources: BTreeSet<u32>,
    max_copies: u32,
    examples: Vec<Example>,
}

struct Example {
    use_row: Row,
    bytes: Vec<Cell>,
    rank: u8,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(tag = "actor", rename_all = "snake_case")]
enum Site {
    Cpu { pc: u32, opcode: u8 },
    Dma { channel: u8, hdma: bool },
    NonInstruction,
    Unobserved,
}

#[derive(Serialize)]
struct SiteCount {
    site: Site,
    byte_reads: u64,
    first_use: Value,
    first_step: Option<Value>,
}

#[derive(Default, Serialize)]
struct GapSites {
    sites: Vec<SiteCount>,
    other_byte_reads: u64,
}

impl GapSites {
    fn count(&mut self, root: Option<Row>, usage: Row, lane: &str) {
        let site = match root {
            None => Site::Unobserved,
            Some(r) if r.dma() => Site::Dma {
                channel: r.actor & 7,
                hdma: r.actor & 0x40 != 0,
            },
            Some(r) if r.actor == 0x7f => Site::NonInstruction,
            Some(r) => Site::Cpu {
                pc: r.owner,
                opcode: r.opcode,
            },
        };
        let n = u64::from(usage.owner);
        // Keep the first sites in execution order. A saturated table still
        // counts later uses of a retained site, even across window seams.
        if let Some(found) = self.sites.iter_mut().find(|x| x.site == site) {
            found.byte_reads += n;
        } else if self.sites.len() < 16 {
            self.sites.push(SiteCount {
                site,
                byte_reads: n,
                first_use: json!({"frame":usage.frame,"master":usage.master,
                    "byte_offset":usage.offset,"lane":lane}),
                first_step: root.map(describe),
            });
        } else {
            self.other_byte_reads += n;
        }
    }
}

impl Report {
    pub fn new(
        query: Query,
        observe_immediate: bool,
        observe_sram: bool,
        observe_alu: bool,
    ) -> Self {
        let mut report = Self {
            query,
            observe_immediate,
            observe_sram,
            observe_alu,
            ..Self::default()
        };
        for r in [
            Reader::BgChr,
            Reader::ObjChr,
            Reader::BgMap,
            Reader::Palette,
            Reader::Mode7Map,
            Reader::Mode7Chr,
            Reader::BgHOffset,
            Reader::BgVOffset,
        ] {
            if query.reader.is_none_or(|reader| reader == r) {
                report.stats.insert(r, Stats::default());
            }
        }
        report
    }

    pub fn consume(
        &mut self,
        row: Row,
        reader: Reader,
        bytes: &[Cell],
        steps: &[Step],
        proofs: &[Proof],
    ) {
        if self.query.frame.is_some_and(|f| f != row.frame)
            || self.query.address.is_some_and(|a| a != row.offset)
        {
            return;
        }
        let Some(stats) = self.stats.get_mut(&reader) else {
            return;
        };
        let n = u64::from(row.owner);
        stats.versions += 1;
        stats.reads += n;
        stats.addresses.insert(row.offset);
        let mut known = 0;
        let mut calculated = 0;
        let mut boot_lanes = 0;
        let mut stz_input = false;
        let mut prg_input = false;
        let mut staged = 0;
        let mut operands = 0;
        let mut saved = 0;
        for (index, byte) in bytes.iter().enumerate() {
            match byte.root {
                Origin::PowerOn(_) => {
                    boot_lanes += 1;
                    stats.power_on_byte_reads += n;
                }
                Origin::Computed(id) => {
                    let proof = &proofs[id as usize];
                    stz_input |= proof.store_zero.is_some();
                    prg_input |= proof.has_prg_input();
                    calculated += 1;
                    stats.computed_byte_reads += n;
                }
                Origin::Direct(source) => {
                    known += 1;
                    // Only the original PRG read can identify a cartridge literal.
                    // A later immediate fetch from staged WRAM has its own history.
                    if self.observe_immediate
                        && byte.first.is_some_and(|id| {
                            let root = steps[id as usize].row;
                            root.kind == Kind::Rom && root.opcode == 0xa9
                        })
                    {
                        operands += 1;
                        stats.prg_operand_bytes += n;
                    }
                    staged += usize::from(byte.copies > 0);
                    saved += usize::from(byte.sram_copies > 0);
                    stats.max_sram_copies = stats.max_sram_copies.max(byte.sram_copies);
                    stats.sources.insert(source);
                    stats.max_copies = stats.max_copies.max(byte.copies);
                }
                Origin::Unknown(gap) => {
                    *stats.missing_bytes.entry(gap).or_default() += n;
                    if self.query.gap_sites {
                        // The first observed read or latch commit cannot
                        // identify a writer that predates the opening fence.
                        let root = match gap {
                            Gap::PpuBeforeWindow
                            | Gap::WramBeforeWindow
                            | Gap::SramBeforeWindow
                            | Gap::LatchBeforeWindow => None,
                            _ => byte.first.map(|id| steps[id as usize].row),
                        };
                        let lane = if reader.byte() {
                            "byte"
                        } else {
                            ["low", "high"][index]
                        };
                        stats
                            .gap_sites
                            .entry(gap)
                            .or_default()
                            .count(root, row, lane);
                    }
                }
            }
        }
        if operands == bytes.len() {
            stats.from_prg_operands += n;
        }
        // SRAM and WRAM can both carry the same bytes. Count their intersection
        // explicitly and keep the path partition below mutually exclusive.
        if self.observe_sram
            && bytes
                .iter()
                .any(|b| b.sram_copies > 0 || b.root == Origin::Unknown(Gap::SramBeforeWindow))
        {
            stats.with_sram += n;
        }
        if saved == bytes.len() {
            stats.via_sram += n;
            if staged == bytes.len() {
                stats.via_both += n;
            }
        }
        let power_on = boot_lanes == bytes.len();
        let computed = calculated > 0 && known + calculated == bytes.len();
        let rank = match (known == bytes.len(), staged) {
            (false, _) if power_on => {
                stats.power_on += n;
                2
            }
            (false, _) if boot_lanes > 0 && boot_lanes + known + calculated == bytes.len() => {
                stats.mixed_power_on += n;
                2
            }
            (false, _) if computed => {
                stats.computed += n;
                if stz_input {
                    stats.computed_with_stz += n;
                }
                if !prg_input && known == 0 {
                    stats.computed_without_prg += n;
                }
                2
            }
            (true, n_staged) if n_staged == bytes.len() => {
                stats.via_wram += n;
                stats.via_addresses.insert(row.offset);
                3
            }
            (true, 0) if saved == bytes.len() => {
                stats.via_sram_only += n;
                3
            }
            (true, 0) if saved == 0 => {
                stats.direct += n;
                2
            }
            (true, _) => {
                stats.mixed += n;
                2
            }
            (false, _) if known + calculated + boot_lanes > 0 => {
                stats.partial += n;
                1
            }
            _ => {
                stats.unresolved += n;
                // A verified constant remains outside the ROM totals. A
                // single STZ lane never accounts for the other half of a word.
                if bytes
                    .iter()
                    .all(|b| b.root == Origin::Unknown(Gap::StoreZero))
                {
                    stats.from_stz += n;
                }
                0
            }
        };
        if (self.query.require_computed && !computed) || (self.query.require_power_on && !power_on)
        {
            return;
        }
        // A gap selector affects examples only. Keep whole-read counts intact
        // even for words with one missing byte, and show the first such uses.
        if let Some(gap) = self.query.example_gap {
            if !bytes.iter().any(|byte| byte.root == Origin::Unknown(gap)) {
                return;
            }
        }
        if self.query.require_sram
            && (saved != bytes.len() || (self.query.require_wram && staged != bytes.len()))
        {
            return;
        }
        let examples = &mut stats.examples;
        let limit = usize::from(self.query.examples);
        let at = if self.query.example_gap.is_some()
            || (self.query.address.is_some() && !self.query.require_wram)
        {
            examples.len()
        } else {
            examples.partition_point(|e| e.rank >= rank)
        };
        if at < limit {
            examples.insert(
                at,
                Example {
                    use_row: row,
                    bytes: bytes.to_vec(),
                    rank,
                },
            );
            examples.truncate(limit);
        }
    }

    pub fn visit_examples(&mut self, mut visit: impl FnMut(&mut Cell)) {
        for stats in self.stats.values_mut() {
            for example in &mut stats.examples {
                for cell in &mut example.bytes {
                    visit(cell);
                }
            }
        }
    }

    pub fn finish(&self, history: &History<'_>) -> Result<Value> {
        let powered = self.stats.values().map(|s| s.power_on).sum::<u64>();
        ensure!(
            !self.query.require_power_on || history.power.is_some(),
            "power-on reads require a power-on recording from reset_release"
        );
        ensure!(
            !self.query.require_power_on || powered > 0,
            "no selected read comes entirely from power-on"
        );
        let computed = self.stats.values().map(|s| s.computed).sum::<u64>();
        ensure!(
            !self.query.require_computed || self.observe_alu,
            "computed reads require the arithmetic profile"
        );
        ensure!(
            !self.query.require_computed || computed > 0,
            "no selected read has complete computed provenance"
        );
        let staged = self.stats.values().map(|s| s.via_wram).sum::<u64>();
        ensure!(
            !self.query.require_wram || staged > 0,
            "no selected word or Mode 7 byte has a complete ROM through WRAM path"
        );
        let saved = self.stats.values().map(|s| s.via_sram).sum::<u64>();
        let both = self.stats.values().map(|s| s.via_both).sum::<u64>();
        ensure!(
            !self.query.require_sram || self.observe_sram,
            "a complete SRAM path requires the SRAM observation profile"
        );
        ensure!(
            !self.query.require_sram || saved > 0,
            "no selected word or Mode 7 byte has a complete ROM through SRAM path"
        );
        ensure!(
            !self.query.require_wram || !self.query.require_sram || both > 0,
            "no single selected read has a complete ROM path through both SRAM and WRAM"
        );
        let mut readers = BTreeMap::new();
        for (reader, s) in &self.stats {
            let examples = s
                .examples
                .iter()
                .map(|e| e.render(history))
                .collect::<Vec<_>>();
            let mut stats = json!({
                "reads":s.reads,"first_uses":s.versions,"distinct_prg_offsets":s.sources.len(),
                "max_resolved_wram_writes":s.max_copies,"unresolved_byte_reads":s.missing_bytes,
                "reads_from_stz":s.from_stz,
                "examples":examples,
            });
            if history.power.is_some() {
                stats["power_on"] = json!(s.power_on);
                stats["power_on_byte_reads"] = json!(s.power_on_byte_reads);
                stats["mixed_power_on"] = json!(s.mixed_power_on);
            }
            if self.observe_alu {
                stats["computed"] = json!(s.computed);
                stats["computed_byte_reads"] = json!(s.computed_byte_reads);
                stats["computed_with_stz"] = json!(s.computed_with_stz);
                stats["computed_without_prg"] = json!(s.computed_without_prg);
            }
            if self.observe_immediate {
                stats["reads_from_prg_operands"] = json!(s.from_prg_operands);
                stats["prg_operand_byte_reads"] = json!(s.prg_operand_bytes);
            }
            if self.observe_sram {
                stats["reads_with_sram"] = json!(s.with_sram);
                stats["rom_reads_via_sram"] = json!(s.via_sram);
                stats["rom_reads_via_sram_and_wram"] = json!(s.via_both);
                stats["via_sram_only"] = json!(s.via_sram_only);
                stats["max_resolved_sram_writes"] = json!(s.max_sram_copies);
            }
            if self.query.gap_sites {
                stats["gap_sites"] = json!(s.gap_sites);
            }
            if reader.byte() {
                stats["read_width_bytes"] = json!(1);
                stats["distinct_byte_addresses"] = json!(s.addresses.len());
                stats["distinct_bytes_via_wram"] = json!(s.via_addresses.len());
                stats["via_wram"] = json!(s.via_wram);
                stats["direct"] = json!(s.direct);
                stats["unresolved"] = json!(s.unresolved);
            } else {
                stats["read_width_bytes"] = json!(2);
                stats["distinct_word_addresses"] = json!(s.addresses.len());
                stats["distinct_words_via_wram"] = json!(s.via_addresses.len());
                stats["both_via_wram"] = json!(s.via_wram);
                stats["both_direct"] = json!(s.direct);
                stats["mixed_paths"] = json!(s.mixed);
                stats["one_byte_resolved"] = json!(s.partial);
                stats["neither_resolved"] = json!(s.unresolved);
            }
            readers.insert(reader, stats);
        }
        let mut report = json!({
            "interval":{"verified_rom_reads":self.rom_reads,"wram_reads":self.wram_reads,
                "wram_byte_writes":self.wram_commits,"vram_byte_writes":self.vram_commits,
                "cgram_word_writes":self.cgram_commits,"accumulator_dispatches":self.accumulator_dispatches},
            "selected_reads_via_wram":staged,
            "readers":readers,
        });
        if self.observe_immediate {
            report["interval"]["verified_prg_operand_reads"] = json!(self.prg_operand_reads);
        }
        if self.observe_sram {
            report["interval"]["sram_source_reads"] = json!(self.sram_reads);
            report["interval"]["sram_byte_writes"] = json!(self.sram_commits);
            report["selected_reads_via_sram"] = json!(saved);
            report["selected_reads_via_sram_and_wram"] = json!(both);
        }
        if self.observe_alu {
            report["interval"]["alu_begins"] = json!(self.alu_begins);
            report["interval"]["alu_ends"] = json!(self.alu_ends);
            report["interval"]["alu_reads"] = json!(self.alu_reads);
            report["selected_computed_reads"] = json!(computed);
        }
        if let Some(power) = history.power {
            report["interval"]["power_on"] = power.describe();
            report["selected_power_on_reads"] = json!(powered);
        }
        Ok(report)
    }
}

/// A pixel reference and a renderer example name the same first use of
/// the physical version, even when the selected pixel is at a later x.
pub(super) fn first_use(r: Row) -> Value {
    let mut first = json!({"ordinal":r.ordinal,"frame":r.frame,"master":r.master,
        "scanline":r.bus&0xffff,"layer":(r.bus>>16)&15});
    if let Kind::Use(reader) = r.kind {
        if reader.byte() || reader == Reader::Palette {
            first["pixel_x"] = json!(r.opcode);
        }
        if reader == Reader::Palette {
            first["target"] = json!(["shared", "main", "sub"][(r.bus >> 20) as usize]);
        }
    }
    first
}

impl Example {
    fn render(&self, history: &History<'_>) -> Value {
        let r = self.use_row;
        let first = first_use(r);
        if let [byte] = self.bytes.as_slice() {
            return json!({"byte_offset":r.offset, "byte_value":r.value,"reads":r.owner,
                "first_use":first,"byte":path(*byte,history)});
        }
        json!({"byte_offset":r.offset,"word_value":r.value,"reads":r.owner,
            "first_use":first,"low":path(self.bytes[0],history),"high":path(self.bytes[1],history)})
    }
}

pub(super) fn path(byte: Cell, history: &History<'_>) -> Value {
    let steps = history.steps;
    let prefix = history.prefix;
    let (offset, gap) = match byte.root {
        Origin::Direct(n) => (Some(n), None),
        Origin::Unknown(gap) => (None, Some(gap)),
        Origin::Computed(_) | Origin::PowerOn(_) => (None, None),
    };
    // Keep both ends of long back-reference chains, with an explicit gap.
    let mut next = byte.step;
    let mut rows = Vec::new();
    for _ in 0..TAIL {
        let Some(id) = next else { break };
        let step = &steps[id as usize];
        rows.push(describe(step.row));
        next = step.prior;
    }
    if byte.length > TAIL as u64 {
        if let Some(first) = byte.first {
            rows.push(describe(steps[first as usize].row));
        }
    }
    rows.reverse();
    let mut path = json!({
        "value":byte.value,
        "prg_offset":offset,
        "file_offset":offset.map(|n| n as usize + prefix),
        "unresolved":gap,
        "wram_writes":byte.copies,
        "omitted_after_first_step":byte.length - rows.len() as u64,
        "steps":rows,
    });
    if let Origin::PowerOn(index) = byte.root {
        path["power_on"] = history
            .power
            .expect("power-on origin without a boot image")
            .source(index);
    }
    if let Origin::Computed(id) = byte.root {
        path["calculation"] = history.proofs[id as usize].describe(history);
    }
    if byte.sram_copies > 0 || byte.root == Origin::Unknown(Gap::SramBeforeWindow) {
        path["sram_writes"] = json!(byte.sram_copies);
    }
    path
}

pub(super) fn describe(r: Row) -> Value {
    let mut step = json!({"ordinal":r.ordinal,"frame":r.frame,"master":r.master,
        "kind":r.kind,"bus_address":r.bus,"value":r.value});
    if matches!(r.kind, Kind::AluBegin | Kind::AluEnd) {
        step["ps"] = json!(r.offset & 255);
        step["emulation"] = json!(r.offset & 256 != 0);
    } else if r.offset != u32::MAX {
        step["offset"] = json!(r.offset);
    }
    if r.dma() {
        step["channel"] = json!(r.actor & 7);
        step["hdma"] = json!(r.actor & 0x40 != 0);
        if r.is_source() {
            step["target_port"] = json!(r.owner);
        } else if r.owner > 0 {
            step["source_ordinal"] = json!(r.owner);
        }
    } else if r.actor != 0x7f {
        step["pc"] = json!(r.owner);
        step["opcode"] = json!(r.opcode);
        step["dispatch_ordinal"] = json!(r.cpu - 1);
        if r.opcode == 0xa9 || (r.operand() && matches!(r.opcode, 0x09 | 0x29 | 0x69)) {
            step["addressing"] = json!("immediate");
        }
        if r.kind == Kind::AluEnd {
            step["accumulator_after"] = json!(r.value);
        } else if matches!(r.kind, Kind::PreserveA | Kind::AluBegin) {
            step["accumulator_before"] = json!(r.value);
        } else {
            step["lane"] = json!(["other", "byte", "low", "high"][r.actor as usize]);
            if r.actor != 0 && matches!(r.opcode, 0x48 | 0x68) {
                step["stack_access"] = json!(if r.opcode == 0x48 { "push_a" } else { "pull_a" });
            }
        }
    }
    step
}
