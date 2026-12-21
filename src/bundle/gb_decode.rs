//! Decode only SM83 instructions fully serviced by the cartridge within the selected field.
use super::{event::EventEnvelope, gb_fetch, instruction_trace::number};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;
use typed_isa_core::{ControlAction, ControlBoundary, ControlTarget, StaticSemantics};

#[derive(Serialize)]
struct Instruction {
    ordinal: u64,
    pc: u16,
    tick: u64,
    halt_bug: bool,
    bytes: Vec<u8>,
    file_offsets: Vec<u32>,
    instruction: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    static_control: Option<StaticControl>,
}

#[derive(Serialize)]
struct StaticControl {
    action: &'static str,
    sequential_cursor: u16,
    fallthrough_pc: Option<u16>,
    direct_target_pc: Option<u16>,
    return_site_pc: Option<u16>,
    wait_resume_pc: Option<u16>,
}

fn control_flow(instruction: &sm83::Instruction, pc: u16, halt_bug: bool) -> StaticControl {
    // Sm83 computes all placed control values from next = at + encoded_len.
    // The HALT bug suppresses one increment but leaves absolute targets unchanged.
    let placement = pc.wrapping_sub(u16::from(halt_bug));
    let flow = sm83::Sm83::semantics(instruction, &placement)
        .unwrap()
        .control_flow;
    let (action, target, link, resume) = match flow.action {
        ControlAction::Continue => ("continue", None, None, None),
        ControlAction::Transfer { target } => ("transfer", Some(target), None, None),
        ControlAction::LinkedTransfer {
            target,
            return_site,
        } => ("linked_transfer", Some(target), Some(return_site), None),
        ControlAction::Return { .. } => ("return", None, None, None),
        ControlAction::ExceptionReturn { .. } => ("exception_return", None, None, None),
        ControlAction::Boundary(ControlBoundary::Wait { resume, .. }) => {
            ("wait", None, None, Some(resume))
        }
        ControlAction::Boundary(_) => ("boundary", None, None, None),
    };
    StaticControl {
        action,
        sequential_cursor: placement.wrapping_add(instruction.encoded_len() as u16),
        fallthrough_pc: flow.fallthrough,
        direct_target_pc: match target {
            Some(ControlTarget::Direct(pc)) => Some(pc),
            _ => None,
        },
        return_site_pc: link,
        wait_resume_pc: resume,
    }
}

struct Pending {
    row: Instruction,
    preview: u8,
}

impl Pending {
    fn dispatch(e: &EventEnvelope) -> Result<Self> {
        let row = Instruction {
            ordinal: number(e, "ordinal")?,
            pc: number(e, "pc")?.try_into()?,
            tick: e.clock.tick,
            halt_bug: e.payload["halt_bug"]
                .as_bool()
                .context("missing SM83 HALT bug state")?,
            bytes: Vec::with_capacity(3),
            file_offsets: Vec::with_capacity(3),
            instruction: String::new(),
            static_control: None,
        };
        Ok(Self {
            row,
            preview: number(e, "opcode_prefix")?.try_into()?,
        })
    }

    fn fetch(&mut self, e: &EventEnvelope) -> Result<()> {
        let r = &mut self.row;
        let pos = r.bytes.len();
        let operand = e.payload["operand"]
            .as_bool()
            .context("missing SM83 fetch kind")?;
        let delta = pos - usize::from(r.halt_bug && pos != 0);
        let value = number(e, "value")?.try_into()?;
        ensure!(
            pos < 3
                && operand == (pos > 0)
                && u64::from(r.pc.wrapping_add(delta as u16)) == number(e, "bus_address")?
                && (operand || value == self.preview),
            "serviced SM83 fetch disagrees with dispatch {} at {:#06x}",
            r.ordinal,
            r.pc
        );
        r.bytes.push(value);
        r.file_offsets
            .push(number(e, "content_offset")?.try_into()?);
        Ok(())
    }
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    native_fetch_sha256: String,
    clock_epoch: u64,
    instruction_records: u64,
    executed_cartridge_bytes: u64,
    cb_instructions: u64,
    halt_bug_dispatches: u64,
    decoded_stream_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected: Option<Instruction>,
}

pub fn verify(bundle: &Path, digest: &str, media: &Path, wanted: Option<u64>) -> Result<Receipt> {
    let mut pending: Option<Pending> = None;
    let (mut total, mut bytes, mut cb, mut bugs) = (0, 0, 0, 0);
    let mut hash = Sha256::new();
    let mut selected = None;
    let mut finish = |p: Pending| -> Result<()> {
        let mut r = p.row;
        let decoded = sm83::decode_bytes(&r.bytes).with_context(|| {
            format!(
                "incomplete or illegal serviced SM83 encoding at ordinal {} PC {:#06x}",
                r.ordinal, r.pc
            )
        })?;
        let asm = decoded.instruction();
        ensure!(
            decoded.length() == r.bytes.len() && sm83::encode_bytes(asm) == r.bytes,
            "serviced bytes exceed typed SM83 encoding"
        );
        total += 1;
        bytes += r.bytes.len() as u64;
        cb += u64::from(r.bytes[0] == 0xcb);
        bugs += u64::from(r.halt_bug);
        hash.update(r.ordinal.to_le_bytes());
        hash.update(r.pc.to_le_bytes());
        hash.update(r.tick.to_le_bytes());
        hash.update([u8::from(r.halt_bug), r.bytes.len() as u8]);
        hash.update(&r.bytes);
        for offset in &r.file_offsets {
            hash.update(offset.to_le_bytes());
        }
        if Some(r.ordinal) == wanted {
            r.static_control = Some(control_flow(asm, r.pc, r.halt_bug));
            r.instruction = format!("{asm:?}");
            selected = Some(r);
        }
        Ok(())
    };
    let fetch = gb_fetch::visit(bundle, digest, media, None, |e| {
        match e.class.as_str() {
            "gb_sm83_dispatch" => {
                if let Some(p) = pending.take() {
                    finish(p)?;
                }
                pending = Some(Pending::dispatch(e)?);
            }
            "gb_cartridge_fetch" => pending
                .as_mut()
                .context("cartridge fetch without in-window SM83 dispatch")?
                .fetch(e)?,
            _ => (),
        }
        Ok(())
    })?;
    if let Some(p) = pending {
        finish(p)?;
    }
    ensure!(
        total == fetch.instruction_records
            && total == fetch.verified_opcode_fetches
            && bytes == total + fetch.verified_operand_fetches,
        "SM83 typed count differs from sealed native fetches"
    );
    ensure!(
        wanted.is_none() || selected.is_some(),
        "selected ordinal outside SM83 field"
    );
    Ok(Receipt {
        manifest_sha256: fetch.manifest_sha256,
        media_sha256: fetch.media_sha256,
        native_fetch_sha256: fetch
            .native_fetch_sha256
            .context("missing native fetch digest")?,
        clock_epoch: fetch.clock_epoch,
        instruction_records: total,
        executed_cartridge_bytes: bytes,
        cb_instructions: cb,
        halt_bug_dispatches: bugs,
        decoded_stream_sha256: hex::encode(hash.finalize()),
        selected,
    })
}
