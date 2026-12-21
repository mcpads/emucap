//! Join 65816 decoder-entry state to serviced PRG opcode and operand reads.
use std::path::Path;

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use typed_isa_core::{ControlAction, ControlTarget, StaticSemantics};
use w65c816::{
    decode_bytes, encode_bytes, AnalysisPoint, CodeLocation, CpuMode, Width, WidthState,
};

use super::event::EventEnvelope;
use super::instruction_trace::{self, number};
use super::recording_manifest::{EventOrder, RecordingOrigin};
use super::snes_fetch::{visit_cartridge_events, PrgRead};
use crate::event_contracts::EventContractRegistry;

#[derive(Serialize)]
struct Point {
    ordinal: u64,
    epoch: u64,
    pc: u64,
    master_clock: u64,
    cpu_cycle: u64,
    emulation: bool,
    ps: u8,
}

#[derive(Serialize)]
struct Instruction {
    #[serde(flatten)]
    point: Point,
    bytes: Vec<u8>,
    file_offsets: Vec<u64>,
    mnemonic: String,
    addressing_mode: String,
    operand: String,
    static_control: StaticControl,
}

#[derive(Serialize)]
struct StaticControl {
    action: &'static str,
    fallthrough_pc: Option<u32>,
    direct_target_pc: Option<u32>,
    return_site_pc: Option<u32>,
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    declared_copier_header_bytes: usize,
    instruction_records: u64,
    executed_prg_bytes: u64,
    verified_prg_reads: u64,
    decoded_stream_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    continuation: Option<Continuation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected: Option<Instruction>,
}

#[derive(Serialize)]
struct Continuation {
    manifest_sha256: String,
    first_native_ordinal: u64,
    seam_tick: u64,
    leading_instruction_reads: u64,
}

struct Pending {
    point: Point,
    length: usize,
    bytes: [u8; 4],
    offsets: [u64; 4],
    opcode: u8,
    last_cycle: u64,
    last_tick: u64,
}

impl Pending {
    fn start(e: &EventEnvelope) -> Result<Self> {
        let cpu_cycle = number(e, "cpu_cycle")?;
        let pc = number(e, "pc")?;
        let ps = u8::try_from(number(e, "ps")?)?;
        let emulation = e.payload["emulation"]
            .as_bool()
            .context("missing 65816 E flag")?;
        ensure!(
            number(e, "k")? == pc >> 16,
            "65816 program bank differs from the dispatch PC"
        );
        ensure!(
            !emulation || ps & 0x30 == 0x30,
            "65816 emulation dispatch lacks M/X flags"
        );
        Ok(Self {
            length: 0,
            bytes: [0; 4],
            offsets: [0; 4],
            point: Point {
                ordinal: number(e, "ordinal")?,
                epoch: number(e, "epoch")?,
                pc,
                master_clock: e.clock.tick,
                cpu_cycle,
                emulation,
                ps,
            },
            opcode: u8::try_from(number(e, "opcode")?)?,
            last_cycle: cpu_cycle,
            last_tick: e.clock.tick,
        })
    }

    fn read(&mut self, e: &EventEnvelope, r: PrgRead) -> Result<()> {
        let i = &self.point;
        let pos = self.length;
        let address = (i.pc & 0xff0000) | ((i.pc + pos as u64) & 0xffff);
        ensure!(
            pos < 4
                && r.bus_address == address
                && (r.operation == 2) == (pos == 0)
                && (pos != 0 || r.value == self.opcode),
            "PRG instruction read differs from dispatch {} at {:#08x}",
            i.ordinal,
            address
        );
        let cycle = number(e, "cpu_cycle")?;
        ensure!(
            cycle > self.last_cycle && e.clock.tick >= self.last_tick,
            "PRG read clock outside dispatch {} at {:#08x}",
            i.ordinal,
            address
        );
        self.last_cycle = cycle;
        self.last_tick = e.clock.tick;
        self.bytes[pos] = r.value;
        self.offsets[pos] = r.file_offset;
        self.length += 1;
        Ok(())
    }

    fn decode(self, hash: &mut Sha256, wanted: Option<u64>) -> Result<Option<Instruction>> {
        let i = self.point;
        let bytes = &self.bytes[..self.length];
        let offsets = &self.offsets[..self.length];
        let width = |mask| {
            if i.emulation || (i.ps & mask) != 0 {
                Width::Eight
            } else {
                Width::Sixteen
            }
        };
        let widths = WidthState::new(width(0x20), width(0x10));
        let decoded = decode_bytes(bytes, widths).with_context(|| {
            format!(
                "incomplete serviced PRG encoding at dispatch {} PC {:#08x}",
                i.ordinal, i.pc
            )
        })?;
        ensure!(
            decoded.len == bytes.len() && encode_bytes(&decoded.instruction, widths)? == bytes,
            "typed encoding differs from PRG reads at dispatch {}",
            i.ordinal
        );
        hash.update(i.ordinal.to_le_bytes());
        hash.update(i.epoch.to_le_bytes());
        hash.update(i.pc.to_le_bytes());
        hash.update(i.master_clock.to_le_bytes());
        hash.update(i.cpu_cycle.to_le_bytes());
        hash.update([i.ps, u8::from(i.emulation), self.length as u8]);
        hash.update(bytes);
        for offset in offsets {
            hash.update(offset.to_le_bytes());
        }
        if wanted != Some(i.ordinal) {
            return Ok(None);
        }
        let mode = if i.emulation {
            CpuMode::Emulation
        } else {
            CpuMode::Native(widths)
        };
        let location = CodeLocation::new((i.pc >> 16) as u8, i.pc as u16);
        let at = AnalysisPoint::new(location, mode);
        let semantics = match widths {
            WidthState::M8_X8 => w65c816::W65C816M8X8::semantics(&decoded.instruction, &at),
            WidthState::M8_X16 => w65c816::W65C816M8X16::semantics(&decoded.instruction, &at),
            WidthState::M16_X8 => w65c816::W65C816M16X8::semantics(&decoded.instruction, &at),
            WidthState::M16_X16 => w65c816::W65C816M16X16::semantics(&decoded.instruction, &at),
        }
        .with_context(|| format!("static ISA semantics unavailable at PC {:#08x}", i.pc))?;
        let (action, target, return_site) = match semantics.control_flow.action {
            ControlAction::Continue => ("continue", None, None),
            ControlAction::Transfer { target } => ("transfer", Some(target), None),
            ControlAction::LinkedTransfer {
                target,
                return_site,
            } => ("linked_transfer", Some(target), Some(return_site)),
            ControlAction::Return { .. } => ("return", None, None),
            ControlAction::ExceptionReturn { .. } => ("exception_return", None, None),
            ControlAction::Boundary(_) => ("boundary", None, None),
        };
        let pc = |p: AnalysisPoint| p.location().to_u32();
        Ok(Some(Instruction {
            point: i,
            bytes: bytes.to_vec(),
            file_offsets: offsets.to_vec(),
            mnemonic: decoded.instruction.mnemonic.to_string(),
            addressing_mode: format!("{:?}", decoded.instruction.mode),
            operand: format!("{:?}", decoded.instruction.operand),
            static_control: StaticControl {
                action,
                fallthrough_pc: semantics.control_flow.fallthrough.map(pc),
                direct_target_pc: match target {
                    Some(ControlTarget::Direct(p)) => Some(pc(p)),
                    _ => None,
                },
                return_site_pc: return_site.map(pc),
            },
        }))
    }
}

fn verified_epoch(window: &instruction_trace::VerifiedWindow) -> Result<u64> {
    match window.receipt.producer_coverage {
        instruction_trace::ProducerCoverage::NativeOrdinals { clock_epoch, .. }
            if window.receipt.event_class == "snes_cpu_dispatch" =>
        {
            Ok(clock_epoch)
        }
        _ => anyhow::bail!("expected native ordinal coverage for the SNES 65816"),
    }
}

fn finish_from_next(
    primary: &instruction_trace::VerifiedWindow,
    next: (&Path, &str),
    media: &Path,
    copier_header: bool,
    mut pending: Option<&mut Pending>,
    registry: &EventContractRegistry,
) -> Result<Continuation> {
    let (path, digest) = next;
    let next = instruction_trace::verify_window(path, digest, registry, None)?;
    let end = primary
        .positions
        .context("missing closing native dispatch counter")?
        .1;
    let start = next
        .positions
        .context("missing continuation native dispatch counter")?
        .0;
    ensure!(
        verified_epoch(&next)? == verified_epoch(primary)?
            && primary.runtime == next.runtime
            && primary.receipt.launch_id == next.receipt.launch_id
            && primary.receipt.capture_id != next.receipt.capture_id
            && next.receipt.origin == RecordingOrigin::NextFrameBoundary
            && primary.receipt.f_end == next.receipt.f_start
            && end == start,
        "continuation does not share the native SNES field seam"
    );

    let mut reads = 0;
    let mut leading = true;
    let stream = visit_cartridge_events(path, digest, media, copier_header, |e, read| {
        if leading && e.class == "snes_cpu_dispatch" {
            if let Some(p) = pending.as_ref() {
                ensure!(
                    p.last_tick <= e.clock.tick && p.last_cycle <= number(e, "cpu_cycle")?,
                    "continued read extends past the next dispatch"
                );
            }
            leading = false;
        }
        if leading {
            if let Some(r) = read.filter(|r| matches!(r.operation, 2 | 3)) {
                pending
                    .as_mut()
                    .context("continuation read has no primary dispatch")?
                    .read(e, r)?;
                reads += 1;
            }
        }
        Ok(())
    })?;
    ensure!(
        stream.event_order == Some(EventOrder::GuestEmission),
        "expected guest-ordered continuation"
    );
    Ok(Continuation {
        manifest_sha256: stream.manifest_sha256,
        first_native_ordinal: start.ordinal,
        seam_tick: start.tick,
        leading_instruction_reads: reads,
    })
}

pub fn verify(
    bundle: &Path,
    manifest_sha256: &str,
    media: &Path,
    copier_header: bool,
    ordinal: Option<u64>,
    continuation: Option<(&Path, &str)>,
) -> Result<Receipt> {
    let registry = EventContractRegistry::builtin()?;
    let window = instruction_trace::verify_window(bundle, manifest_sha256, &registry, None)?;
    verified_epoch(&window)?;

    let mut pending: Option<Pending> = None;
    let mut records = 0;
    let mut executed_bytes = 0;
    let mut selected = None;
    let mut hash = Sha256::new();
    let mut finish = |p: Pending| -> Result<()> {
        executed_bytes += p.length as u64;
        if let Some(instruction) = p.decode(&mut hash, ordinal)? {
            selected = Some(instruction);
        }
        records += 1;
        Ok(())
    };
    let stream = visit_cartridge_events(
        bundle,
        manifest_sha256,
        media,
        copier_header,
        |event, read| {
            if event.class == "snes_cpu_dispatch" {
                if let Some(previous) = pending.take() {
                    ensure!(
                        previous.last_tick <= event.clock.tick
                            && previous.last_cycle <= number(event, "cpu_cycle")?,
                        "prior PRG read extends past the next dispatch"
                    );
                    finish(previous)?;
                }
                pending = Some(Pending::start(event)?);
            }
            if let Some(r) = read.filter(|r| matches!(r.operation, 2 | 3)) {
                pending
                    .as_mut()
                    .context("serviced instruction read precedes its dispatch")?
                    .read(event, r)?;
            }
            Ok(())
        },
    )?;
    ensure!(
        stream.event_order == Some(EventOrder::GuestEmission),
        "expected guest-ordered PRG reads"
    );
    let continuation = continuation
        .map(|next| {
            finish_from_next(
                &window,
                next,
                media,
                copier_header,
                pending.as_mut(),
                &registry,
            )
        })
        .transpose()?;
    if let Some(p) = pending {
        finish(p)?;
    }
    ensure!(
        records == window.receipt.instruction_records,
        "decoded count differs from native instruction coverage"
    );
    ensure!(
        ordinal.is_none() || selected.is_some(),
        "selected ordinal outside the decoded interval"
    );
    Ok(Receipt {
        manifest_sha256: stream.manifest_sha256,
        media_sha256: stream.media_sha256,
        declared_copier_header_bytes: stream.header_bytes,
        instruction_records: records,
        executed_prg_bytes: executed_bytes,
        verified_prg_reads: stream.reads,
        decoded_stream_sha256: hex::encode(hash.finalize()),
        selected,
        continuation,
    })
}
