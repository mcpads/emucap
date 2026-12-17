//! Verify Mednafen cartridge fetch coordinates against native reads and original media.
use super::{
    event::EventEnvelope,
    instruction_trace::{number, verify_checked_window_observing, InstructionProfile},
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

pub(super) const PCE_CLASS: &str = "pce_hucard_instruction";
pub(super) const PCE_FENCE: &str = "pce_hucard_instruction_fence";
pub(super) const WS_CLASS: &str = "wswan_cartridge_instruction";
pub(super) const WS_FENCE: &str = "wswan_cartridge_instruction_fence";

pub(super) fn instruction_profile(
    system: &str,
    adapter: &str,
    selected: impl Fn(&str) -> bool,
) -> Result<InstructionProfile> {
    let (cpu, base, base_fence, cart, cart_fence) = match system {
        "wswan" => (
            "v30mz",
            "wswan_cpu_instruction",
            "wswan_instruction_fence",
            WS_CLASS,
            WS_FENCE,
        ),
        _ => (
            "huc6280",
            "pce_cpu_instruction",
            "pce_instruction_fence",
            PCE_CLASS,
            PCE_FENCE,
        ),
    };
    let program = super::pce_decode::CLASS;
    let program_fence = super::pce_decode::FENCE;
    let (class, fence) = if selected(program) || selected(program_fence) {
        ensure!(
            system == "pce"
                && adapter == "mednafen"
                && selected(program)
                && selected(program_fence)
                && ![base, base_fence, cart, cart_fence]
                    .into_iter()
                    .any(&selected),
            "HuCard program reads require their paired fence"
        );
        (program, program_fence)
    } else if selected(cart) || selected(cart_fence) {
        ensure!(
            adapter == "mednafen"
                && selected(cart)
                && selected(cart_fence)
                && !selected(base)
                && !selected(base_fence),
            "cartridge fetch recording requires its paired native fence"
        );
        (cart, cart_fence)
    } else {
        (base, base_fence)
    };
    Ok(InstructionProfile {
        cpu,
        class,
        fence: Some(fence),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cartridge {
    HuCard,
    WonderSwan,
}

impl Cartridge {
    fn name(self) -> &'static str {
        match self {
            Self::HuCard => "HuCard",
            Self::WonderSwan => "WonderSwan cartridge",
        }
    }
    fn valid_size(self, bytes: u64) -> bool {
        match self {
            Self::HuCard => (1..=128 << 20).contains(&bytes),
            Self::WonderSwan => (65536..=64 << 20).contains(&bytes),
        }
    }
}

// The loader rounds to 64 KiB first and places the result at the upper
// end of a power-of-two allocation. Both ends can contain synthetic bytes.
pub(super) fn wswan_file_offset(pc: u32, selector: u8, bytes: u64) -> Option<u64> {
    let rounded = bytes.next_multiple_of(65536);
    let allocation = rounded.next_power_of_two();
    let index = ((u64::from(selector) << 16) | u64::from(pc & 0xffff)) & (allocation - 1);
    index
        .checked_sub(allocation - rounded)
        .filter(|&offset| offset < bytes)
}

struct Fetch {
    ordinal: u64,
    pc: u16,
    physical: u32,
    opcode: u8,
    kind: u8,
    offset: u32,
    raw: u8,
}
impl Fetch {
    fn parse(e: &EventEnvelope, cart: Cartridge, bytes: u64) -> Result<Self> {
        let (pc_field, physical_field) = match cart {
            Cartridge::HuCard => ("pc", "physical"),
            Cartridge::WonderSwan => ("ip", "pc"),
        };
        let row = Self {
            ordinal: number(e, "ordinal")?,
            pc: number(e, pc_field)?.try_into()?,
            physical: number(e, physical_field)?.try_into()?,
            opcode: number(e, "opcode")?.try_into()?,
            kind: number(e, "source_kind")?.try_into()?,
            offset: number(e, "file_offset")?.try_into()?,
            raw: number(e, "raw_byte")?.try_into()?,
        };
        match cart {
            Cartridge::HuCard => {
                let mpr = u8::try_from(number(e, &format!("mpr{}", row.pc >> 13))?)?;
                ensure!(
                    row.physical == (u32::from(mpr) << 13 | u32::from(row.pc & 0x1fff)),
                    "HuCard physical opcode address differs from the active MPR"
                );
            }
            Cartridge::WonderSwan => {
                let cs = u16::try_from(number(e, "cs")?)?;
                ensure!(
                    row.physical == (((u32::from(cs) << 4) + u32::from(row.pc)) & 0xfffff),
                    "WonderSwan bus PC differs from CS:IP"
                );
                if row.kind == 1 {
                    let page = row.physical >> 16;
                    let selector = match page {
                        2 | 3 => {
                            u8::try_from(number(e, if page == 2 { "bank2" } else { "bank3" })?)?
                        }
                        4..=15 => (u8::try_from(number(e, "bank0")?)? << 4) | page as u8,
                        _ => anyhow::bail!(
                            "WonderSwan internal or save RAM has no primary file offset"
                        ),
                    };
                    ensure!(
                        wswan_file_offset(row.physical, selector, bytes)
                            == Some(u64::from(row.offset)),
                        "WonderSwan fetch differs from the selected cartridge bank or raw file extent"
                    );
                }
            }
        }
        ensure!(
            match row.kind {
                0 => row.offset == 0 && row.raw == 0,
                1 => row.opcode == row.raw,
                2 => cart == Cartridge::HuCard && row.opcode == row.raw.reverse_bits(),
                _ => false,
            },
            "invalid {} fetch source or transform",
            cart.name()
        );
        Ok(row)
    }
}

#[derive(Default)]
pub(super) struct Observed {
    hash: Sha256,
    rows: u64,
    stream_reads: u64,
    last_read_tick: u64,
    pub(super) image: Option<(u64, String)>,
}

impl Observed {
    fn fence(&mut self, e: &EventEnvelope, name: &str, bytes: u64, valid: bool) -> Result<()> {
        let digest = e.payload["image_sha256"]
            .as_str()
            .context("missing cartridge image hash")?;
        ensure!(
            valid
                && self
                    .image
                    .as_ref()
                    .is_none_or(|(n, h)| *n == bytes && h == digest),
            "{} stream identity changed",
            name
        );
        ensure!(
            number(e, "fetch_rows")? == self.rows
                && e.payload["native_fetch_sha256"].as_str()
                    == Some(&hex::encode(self.hash.clone().finalize())),
            "native {} fetch count or digest differs",
            name
        );
        self.image = Some((bytes, digest.to_owned()));
        Ok(())
    }

    pub(super) fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        use super::md_cartridge_fetch::{CLASS, FENCE, STREAM, STREAM_FENCE};
        if matches!(e.class.as_str(), CLASS | STREAM) {
            let (bytes, _) = self
                .image
                .as_ref()
                .context("missing MD cartridge opening fence")?;
            super::md_cartridge_fetch::Fetch::parse(e, *bytes)?.hash(e.clock.tick, &mut self.hash);
            if e.class == STREAM {
                ensure!(
                    e.clock.tick >= self.last_read_tick,
                    "MD stream word extends past next dispatch"
                );
                super::md_cartridge_fetch::stream(e, *bytes, |word, raw| {
                    self.stream_reads += 1;
                    self.last_read_tick = word.tick;
                    self.hash.update(number(e, "ordinal")?.to_le_bytes());
                    self.hash.update(raw);
                    Ok(())
                })?;
            }
            self.rows = self
                .rows
                .checked_add(1)
                .context("MD fetch counter overflow")?;
            return Ok(());
        }
        if matches!(e.class.as_str(), FENCE | STREAM_FENCE) {
            if e.class == STREAM_FENCE {
                ensure!(
                    self.stream_reads == number(e, "stream_reads")?
                        && self.last_read_tick <= e.clock.tick,
                    "MD stream fence count or tick differs"
                );
            }
            let bytes = number(e, "image_bytes")?;
            ensure!(bytes.is_multiple_of(2), "incomplete final word in MD image");
            return self.fence(e, "MD cartridge", bytes, (512..=128 << 20).contains(&bytes));
        }
        let cart = match e.class.as_str() {
            PCE_CLASS | PCE_FENCE | super::pce_decode::CLASS | super::pce_decode::FENCE => {
                Cartridge::HuCard
            }
            WS_CLASS
            | WS_FENCE
            | super::wswan_stream::CLASS
            | super::wswan_stream::FENCE
            | super::wswan_save_boundary::FENCE => Cartridge::WonderSwan,
            _ => return Ok(()),
        };
        if matches!(
            e.class.as_str(),
            PCE_FENCE
                | super::pce_decode::FENCE
                | WS_FENCE
                | super::wswan_stream::FENCE
                | super::wswan_save_boundary::FENCE
        ) {
            let bytes = number(e, "image_bytes")?;
            if e.class == super::wswan_stream::FENCE {
                ensure!(
                    self.stream_reads == number(e, "stream_reads")?
                        && self.last_read_tick <= e.clock.tick,
                    "WonderSwan stream fence count or tick differs"
                );
            }
            if e.class == super::pce_decode::FENCE {
                ensure!(
                    number(e, "stream_reads")? == self.stream_reads
                        && self.last_read_tick <= e.clock.tick,
                    "HuCard program read fence count or tick differs"
                );
            }
            self.fence(e, cart.name(), bytes, cart.valid_size(bytes))?;
        } else {
            let (bytes, _) = self
                .image
                .as_ref()
                .context("missing native cartridge opening fence")?;
            let row = Fetch::parse(e, cart, *bytes)?;
            ensure!(
                row.kind == 0 || u64::from(row.offset) < *bytes,
                "{} source outside observed file",
                cart.name()
            );
            self.hash.update(row.ordinal.to_le_bytes());
            self.hash.update(e.clock.tick.to_le_bytes());
            self.hash.update(row.physical.to_le_bytes());
            self.hash.update(row.pc.to_le_bytes());
            self.hash.update([row.opcode, row.kind]);
            self.hash.update(row.offset.to_le_bytes());
            self.hash.update([row.raw]);
            if e.class == super::wswan_stream::CLASS {
                ensure!(
                    e.clock.tick >= self.last_read_tick,
                    "WonderSwan stream read exceeds next dispatch tick"
                );
                super::wswan_stream::reads(e, *bytes, |byte, raw| {
                    self.stream_reads += 1;
                    self.last_read_tick = byte.tick;
                    self.hash.update(row.ordinal.to_le_bytes());
                    self.hash.update(raw);
                    Ok(())
                })?;
            }
            if e.class == super::pce_decode::CLASS {
                ensure!(
                    e.clock.tick >= self.last_read_tick,
                    "HuCard program read extends past next dispatch"
                );
                let (wire, reads) = super::pce_decode::operands(e, *bytes)?;
                self.hash.update(wire);
                self.stream_reads = self
                    .stream_reads
                    .checked_add(reads.len() as u64)
                    .context("HuCard read count overflow")?;
                self.last_read_tick = reads.last().map_or(e.clock.tick, |r| r.tick);
            }
            self.rows = self
                .rows
                .checked_add(1)
                .context("cartridge fetch counter overflow")?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct Location {
    physical: u32,
    file_offset: u32,
    raw_byte: u8,
    opcode: u8,
    source_kind: u8,
    occurrences: u64,
    first_ordinal: u64,
    last_ordinal: u64,
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    media_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    logical_pc: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bus_pc: Option<u32>,
    instruction_records: u64,
    verified_cartridge_fetches: u64,
    pc_fetches_without_primary_source: u64,
    locations: Vec<Location>,
}

pub fn lookup_hucard(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    lookup(
        bundle,
        digest,
        media,
        u32::from(u16::try_from(address)?),
        Cartridge::HuCard,
    )
}

pub fn lookup_wswan(bundle: &Path, digest: &str, media: &Path, address: u64) -> Result<Receipt> {
    ensure!(address <= 0xfffff, "expected a 20-bit WonderSwan bus PC");
    lookup(bundle, digest, media, address as u32, Cartridge::WonderSwan)
}

fn lookup(
    bundle: &Path,
    digest: &str,
    media: &Path,
    address: u32,
    cart: Cartridge,
) -> Result<Receipt> {
    let (system, class, fence) = match cart {
        Cartridge::HuCard => ("pce", PCE_CLASS, PCE_FENCE),
        Cartridge::WonderSwan => ("wswan", WS_CLASS, WS_FENCE),
    };
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    ensure!(
        m.runtime.system == system
            && m.runtime.adapter_id == "mednafen"
            && m.request.event_classes.iter().any(|c| c.id == class)
            && m.request.event_classes.iter().any(|c| c.id == fence
                || (cart == Cartridge::WonderSwan && c.id == super::wswan_save_boundary::FENCE)),
        "expected a native {} fetch interval",
        cart.name()
    );
    let image = path_safety::read_bounded_regular_file_no_follow(media, 128 << 20)?;
    let sha = hex::encode(Sha256::digest(&image));
    let bytes = image.len() as u64;
    ensure!(
        cart.valid_size(bytes)
            && m.runtime.content.sha256.as_deref() == Some(&sha)
            && m.runtime.content.bytes == bytes,
        "raw {} differs from managed primary input",
        cart.name()
    );
    let mut locations = BTreeMap::new();
    let mut verified = 0;
    let mut without = 0;
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let r = Fetch::parse(e, cart, bytes)?;
        let selected = match cart {
            Cartridge::HuCard => u32::from(r.pc) == address,
            Cartridge::WonderSwan => r.physical == address,
        };
        if r.kind == 0 {
            without += u64::from(selected);
            return Ok(());
        }
        ensure!(
            image.get(r.offset as usize) == Some(&r.raw),
            "{} media byte differs at file offset {:#x}",
            cart.name(),
            r.offset
        );
        verified += 1;
        if selected {
            let loc = locations
                .entry((r.physical, r.offset, r.kind))
                .or_insert(Location {
                    physical: r.physical,
                    file_offset: r.offset,
                    raw_byte: r.raw,
                    opcode: r.opcode,
                    source_kind: r.kind,
                    occurrences: 0,
                    first_ordinal: r.ordinal,
                    last_ordinal: r.ordinal,
                });
            loc.occurrences += 1;
            loc.last_ordinal = r.ordinal;
        }
        Ok(())
    })?
    .receipt;
    Ok(Receipt {
        manifest_sha256: trace.manifest_sha256,
        media_sha256: sha,
        media_bytes: bytes,
        logical_pc: (cart == Cartridge::HuCard).then_some(address as u16),
        bus_pc: (cart == Cartridge::WonderSwan).then_some(address),
        instruction_records: trace.instruction_records,
        verified_cartridge_fetches: verified,
        pc_fetches_without_primary_source: without,
        locations: locations.into_values().collect(),
    })
}

#[cfg(test)]
#[path = "mednafen_fetch_tests.rs"]
mod tests;
