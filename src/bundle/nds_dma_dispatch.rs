//! Compare one executed NDS instruction with earlier main RAM DMA beats in a verified window or continuous campaign.
use super::instruction_trace::{number, verify_window_with_history, TraceHistory};
use super::{event::EventEnvelope, instruction_campaign};
use super::{nds_dma, publish::verify_published_recording};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::path::Path;

#[derive(Clone, Copy, Serialize)]
struct Beat {
    frame: u64,
    sequence: u64,
    next_global_ordinal: u64,
    scheduler_tick: u64,
    cpu_id: u64,
    channel: u64,
    source: u64,
    destination: u64,
    width: u64,
    value: u64,
}

#[derive(Serialize)]
struct Lane {
    address: u64,
    opcode_byte: u8,
    latest_dma: Option<Beat>,
    dma_byte: Option<u8>,
    matches: Option<bool>,
}

#[derive(Serialize)]
struct Dispatch {
    frame: u64,
    global_ordinal: u64,
    cpu_id: u64,
    local_ordinal: u64,
    cpu_tick: u64,
    pc: u64,
    opcode: u32,
    bytes: Vec<Lane>,
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    dma_interval: nds_dma::Interval,
    dispatch: Dispatch,
}

struct Query {
    address: u64,
    ordinal: u64,
    latest: [Option<Beat>; 4],
    selected: Option<Dispatch>,
}

impl Query {
    fn new(address: u64, ordinal: u64) -> Result<Self> {
        ensure!(
            (0x0200_0000..0x0240_0000).contains(&address) && address.is_multiple_of(2),
            "expected an aligned instruction PC in canonical NDS main RAM"
        );
        Ok(Self {
            address,
            ordinal,
            latest: [None; 4],
            selected: None,
        })
    }

    fn observe(&mut self, event: &EventEnvelope) -> Result<()> {
        if self.selected.is_some() {
            return Ok(());
        }
        let address = self.address;
        let n = |key| number(event, key);
        match event.class.as_str() {
            nds_dma::EVENT => {
                let destination = n("destination")?;
                let width = n("width")?;
                if destination < address + 4 && address < destination + width {
                    let beat = Beat {
                        frame: event.frame,
                        sequence: n("sequence")?,
                        next_global_ordinal: n("next_global_ordinal")?,
                        scheduler_tick: n("scheduler_tick")?,
                        cpu_id: n("cpu_id")?,
                        channel: n("channel")?,
                        source: n("source")?,
                        destination,
                        width,
                        value: n("value")?,
                    };
                    for (i, slot) in self.latest.iter_mut().enumerate() {
                        if (destination..destination + width).contains(&(address + i as u64)) {
                            *slot = Some(beat);
                        }
                    }
                }
            }
            "nds_scheduler_instruction" if n("ordinal")? == self.ordinal => {
                ensure!(
                    n("pc")? == address,
                    "selected NDS ordinal is at a different PC"
                );
                let width = usize::try_from(n("width")?)?;
                ensure!(
                    matches!(width, 2 | 4) && address.is_multiple_of(width as u64),
                    "invalid NDS dispatch width or alignment"
                );
                let opcode = u32::try_from(n("opcode")?)?;
                let bytes = opcode
                    .to_le_bytes()
                    .into_iter()
                    .take(width)
                    .enumerate()
                    .map(|(i, opcode_byte)| {
                        let address = address + i as u64;
                        let dma_byte = self.latest[i]
                            .map(|beat| (beat.value >> (8 * (address - beat.destination))) as u8);
                        Lane {
                            address,
                            opcode_byte,
                            latest_dma: self.latest[i],
                            dma_byte,
                            matches: dma_byte.map(|v| v == opcode_byte),
                        }
                    })
                    .collect();
                self.selected = Some(Dispatch {
                    frame: event.frame,
                    global_ordinal: self.ordinal,
                    cpu_id: n("cpu_id")?,
                    local_ordinal: n("local_ordinal")?,
                    cpu_tick: n("cpu_tick")?,
                    pc: address,
                    opcode,
                    bytes,
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn result(self) -> Result<Dispatch> {
        self.selected
            .context("NDS dispatch outside the sealed window or campaign")
    }
}
pub fn lookup(bundle: &Path, digest: &str, address: u64, ordinal: u64) -> Result<Receipt> {
    let mut query = Query::new(address, ordinal)?;
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    ensure!(
        nds_dma::selected(&checked.manifest)?,
        "main RAM DMA beat recording required"
    );
    let window = verify_window_with_history(
        checked,
        digest,
        &registry,
        None,
        &mut TraceHistory::default(),
        |event| query.observe(event),
    )?;
    ensure!(
        window.receipt.producer_coverage.verified(),
        "incomplete dual CPU coverage"
    );
    Ok(Receipt {
        manifest_sha256: window.receipt.manifest_sha256,
        dma_interval: window.receipt.nds_dma.context("missing DMA fences")?,
        dispatch: query.result()?,
    })
}

#[derive(Serialize)]
pub struct CampaignLookup {
    chain_sha256: String,
    windows: u64,
    dma_interval: nds_dma::Interval,
    dispatch: Dispatch,
}

pub fn lookup_campaign(index: &Path, address: u64, ordinal: u64) -> Result<CampaignLookup> {
    let mut query = Query::new(address, ordinal)?;
    let campaign = instruction_campaign::verify_stream_observing(
        index,
        None,
        |event| query.observe(event),
        |_, _| Ok(()),
    )?;
    Ok(CampaignLookup {
        chain_sha256: campaign.chain_sha256,
        windows: campaign.windows,
        dma_interval: campaign
            .nds_dma
            .context("main RAM DMA beat campaign required")?,
        dispatch: query.result()?,
    })
}
