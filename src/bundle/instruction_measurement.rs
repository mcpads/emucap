//! Compare two observed dispatch coordinates in one fenced processor stream.
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};

use super::event::EventEnvelope;
use super::instruction_block::{self, Schema};
use super::instruction_trace::{
    number, only_class, selected_profile, verify_window_with_history, InstructionProfile,
    ProducerCoverage,
};
use super::publish::verify_published_recording;
use crate::event_contracts::EventContractRegistry;

#[derive(Serialize)]
pub struct Endpoint {
    index: u64,
    frame: u64,
    event_sequence: u64,
    pc: u64,
    clock_tick: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_ordinal: Option<u64>,
    state: Value,
}

#[derive(Serialize)]
pub struct Measurement {
    #[serde(flatten)]
    source: Source,
    launch_id: String,
    system: String,
    cpu: &'static str,
    event_class: &'static str,
    contract_sha256: String,
    clock_domain: String,
    clock_epoch: u64,
    clock_kind: &'static str,
    start: Endpoint,
    end: Endpoint,
    dispatch_delta: u64,
    tick_delta: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu_cycle_delta: Option<u64>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Source {
    Window {
        manifest_sha256: String,
    },
    Campaign {
        campaign_chain_sha256: String,
        windows: u64,
        start_manifest_sha256: String,
        end_manifest_sha256: String,
    },
}

struct Processor {
    name: &'static str,
    domain: String,
    joint_id: Option<u64>,
}

impl Processor {
    fn select(
        profile: &InstructionProfile,
        domain: String,
        requested: Option<&str>,
    ) -> Result<Self> {
        let lanes = match profile.class {
            super::snes_joint_bus::BLOCK => {
                [("65816", "snes_master"), ("spc700", "snes.spc700_cycle")]
            }
            "nds_scheduler_instruction" => {
                [("arm9", "desmume.scheduler"), ("arm7", "desmume.scheduler")]
            }
            super::saturn_shared_interval::OP => [
                ("sh2_master", "saturn.master_sh2_cycle"),
                ("sh2_slave", "saturn.slave_active_cycle"),
            ],
            "md_scheduler_instruction" => [("m68000", "md.m68k_clock"), ("z80", "md.z80_tstates")],
            "neogeo_scheduler_instruction" => [
                ("m68000", "mame.device_execute"),
                ("z80", "mame.device_execute"),
            ],
            _ => {
                ensure!(
                    requested.is_none_or(|name| name == profile.cpu),
                    "recording selects CPU {}",
                    profile.cpu
                );
                return Ok(Self {
                    name: profile.cpu,
                    domain,
                    joint_id: None,
                });
            }
        };
        for (id, (name, domain)) in lanes.into_iter().enumerate() {
            if requested == Some(name) {
                return Ok(Self {
                    name,
                    domain: domain.into(),
                    joint_id: Some(id as u64),
                });
            }
        }
        bail!(
            "joint recording requires --cpu {} or {}",
            lanes[0].0,
            lanes[1].0
        )
    }
}

struct Samples {
    indices: [u64; 2],
    endpoints: [Option<Endpoint>; 2],
    rows: u64,
}

impl Samples {
    fn observe(&mut self, event: &EventEnvelope, processor: &Processor) -> Result<()> {
        if let Some(id) = processor.joint_id {
            let lane_field = if event.class == super::saturn_shared_interval::OP {
                "cpu"
            } else {
                "cpu_id"
            };
            if number(event, lane_field)? != id {
                return Ok(());
            }
        }
        let schema = Schema::for_class(&event.class);
        let count = if schema.is_some() {
            number(event, "rows")?
        } else {
            1
        };
        let first = self.rows;
        self.rows = first
            .checked_add(count)
            .context("instruction count overflow")?;
        if !self
            .indices
            .iter()
            .any(|index| (first..self.rows).contains(index))
        {
            return Ok(());
        }
        if let Some(schema) = schema {
            let raw = hex::decode(
                event.payload["block_hex"]
                    .as_str()
                    .context("missing instruction block")?,
            )?;
            let header = instruction_block::header(schema, &raw)?;
            ensure!(
                header.ordinal == number(event, "ordinal")? && header.rows == count,
                "instruction block coordinates differ from the envelope"
            );
            let base = header.ordinal;
            instruction_block::decode(schema, &raw, |ordinal, tick, pc, state| {
                self.store(
                    first + (ordinal - base),
                    event,
                    tick,
                    u64::from(pc),
                    Some(ordinal),
                    || json!({"state_le": hex::encode(state)}),
                );
                Ok(())
            })?;
        } else {
            let (tick, ordinal) = if processor.joint_id.is_some() {
                (
                    number(event, "cpu_tick")?,
                    Some(number(event, "local_ordinal")?),
                )
            } else {
                (event.clock.tick, None)
            };
            self.store(first, event, tick, number(event, "pc")?, ordinal, || {
                event.payload.clone()
            });
        }
        Ok(())
    }

    fn store(
        &mut self,
        index: u64,
        event: &EventEnvelope,
        tick: u64,
        pc: u64,
        ordinal: Option<u64>,
        state: impl Fn() -> Value,
    ) {
        for (target, endpoint) in self.indices.iter().zip(&mut self.endpoints) {
            if *target == index {
                *endpoint = Some(Endpoint {
                    index,
                    frame: event.frame,
                    event_sequence: event.sequence,
                    pc,
                    clock_tick: tick,
                    native_ordinal: ordinal,
                    state: state(),
                });
            }
        }
    }
}

#[path = "instruction_campaign_measurement.rs"]
mod campaign;
pub use campaign::measure_campaign;

pub fn measure(
    bundle: &Path,
    digest: &str,
    start: u64,
    end: u64,
    cpu: Option<&str>,
) -> Result<Measurement> {
    ensure!(start <= end, "ending instruction precedes start");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let mut profile = selected_profile(&checked.manifest)?;
    let joint = profile.cpu == "rsp"
        && checked
            .manifest
            .request
            .event_classes
            .iter()
            .any(|c| c.id == super::n64_joint::BLOCK);
    let companion = joint && cpu == Some("r4300");
    if companion {
        profile.class = super::n64_joint::BLOCK;
        profile.cpu = "r4300";
    } else if joint && cpu != Some("rsp") {
        bail!("joint recording requires --cpu r4300 or rsp");
    }
    let contract = registry.get(profile.class)?;
    let processor = Processor::select(&profile, contract.clock_domain.clone(), cpu)?;
    let mut samples = Samples {
        indices: [start, end],
        endpoints: [None, None],
        rows: 0,
    };
    let window = verify_window_with_history(
        checked,
        digest,
        &registry,
        None,
        &mut Default::default(),
        only_class(profile.class, |e| samples.observe(e, &processor)),
    )?;
    let ProducerCoverage::NativeOrdinals {
        mut clock_epoch, ..
    } = window.receipt.producer_coverage
    else {
        bail!("measurement requires complete native dispatch fences")
    };
    let [Some(mut first), Some(mut last)] = samples.endpoints else {
        bail!(
            "requested index exceeds the {} dispatches observed for {}",
            samples.rows,
            processor.name
        )
    };
    if let Some(interval) = &window.receipt.neo_scheduler {
        clock_epoch = if processor.joint_id == Some(0) {
            interval.start.m68k_epoch
        } else {
            interval.start.z80_epoch
        };
    }
    if companion {
        clock_epoch = window
            .receipt
            .rsp_r4300
            .context("missing joint R4300 opening")?
            .start
            .epoch;
    } else if processor.joint_id.is_none() {
        if let Some((opening, _)) = window.positions {
            for point in [&mut first, &mut last] {
                point.native_ordinal = Some(
                    opening
                        .ordinal
                        .checked_add(point.index)
                        .context("native ordinal overflow")?,
                );
            }
        }
    }
    let (tick_delta, cpu_cycle_delta) = deltas(&first, &last, profile.class, processor.name)?;
    Ok(Measurement {
        source: Source::Window {
            manifest_sha256: window.receipt.manifest_sha256,
        },
        launch_id: window.receipt.launch_id,
        system: window.runtime.system,
        cpu: processor.name,
        event_class: profile.class,
        contract_sha256: contract.contract_sha256.clone(),
        clock_kind: match processor.domain.as_str() {
            "qemu.tcg_icount" | "mupen64plus.cxd4_dispatch_order" => "instruction_count",
            _ => "producer_ticks",
        },
        clock_domain: processor.domain,
        clock_epoch,
        start: first,
        end: last,
        dispatch_delta: end - start,
        tick_delta,
        cpu_cycle_delta,
    })
}

fn deltas(first: &Endpoint, last: &Endpoint, class: &str, cpu: &str) -> Result<(u64, Option<u64>)> {
    let cpu_cycle_delta = if class == "snes_cpu_dispatch"
        || (class == super::snes_joint_bus::BLOCK && cpu == "65816")
    {
        let cycle = |p: &Endpoint| {
            p.state["cpu_cycle"]
                .as_u64()
                .context("missing SNES CPU cycle")
        };
        Some(
            cycle(last)?
                .checked_sub(cycle(first)?)
                .context("SNES CPU cycle regressed")?,
        )
    } else {
        None
    };
    let tick_delta = last
        .clock_tick
        .checked_sub(first.clock_tick)
        .context("processor clock regressed")?;
    Ok((tick_delta, cpu_cycle_delta))
}
