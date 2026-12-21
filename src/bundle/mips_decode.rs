//! Place one witnessed MIPS dispatch and retain the following native dispatch coordinates.
use super::{event::EventEnvelope, instruction_trace::number};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use typed_isa_core::{
    AccessKind, AccessOccurrence, ControlAction, ControlFlow, ControlTarget, DelaySlotExecution,
    LocationAccess, StaticSemantics,
};

#[path = "mips_decode_allegrex.rs"]
mod psp;
pub(super) use psp::allegrex_dispatch;

#[derive(Serialize)]
pub(super) struct Word {
    profile: &'static str,
    placed_pc: u64,
    instruction_bytes: [u8; 4],
    media_relation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    vfpu_prefix_words: Option<[u32; 3]>,
    form: String,
    instruction: String,
    static_accesses: Vec<Access>,
    static_control: Control,
}

#[derive(Serialize)]
struct Access {
    location: String,
    kind: &'static str,
    conditional: bool,
}

fn accesses<L: std::fmt::Debug>(locations: Vec<LocationAccess<L>>) -> Vec<Access> {
    locations
        .into_iter()
        .map(|a| Access {
            location: format!("{:?}", a.location),
            kind: match a.kind {
                AccessKind::Read => "read",
                AccessKind::Write => "write",
            },
            conditional: a.occurrence == AccessOccurrence::Conditional,
        })
        .collect()
}

#[derive(Serialize)]
struct Control {
    action: &'static str,
    direct_target_pc: Option<u64>,
    fallthrough_pc: Option<u64>,
    return_site_pc: Option<u64>,
    delay_slot_pc: Option<u64>,
    delay_slot_execution: Option<&'static str>,
}

fn control<P, I, B>(flow: ControlFlow<P, I, B>, pc: impl Fn(P) -> u64) -> Control {
    let (action, target, ret) = match flow.action {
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
    let direct_target_pc = match target {
        Some(ControlTarget::Direct(at)) => Some(pc(at)),
        _ => None,
    };
    let (slot, rule) = flow
        .delay_slot
        .map(|s| {
            (
                Some(pc(s.point)),
                Some(match s.execution {
                    DelaySlotExecution::Always => "always",
                    DelaySlotExecution::WhenTransferOccurs => "when_transfer_occurs",
                    DelaySlotExecution::WhenFallthroughOccurs => "when_fallthrough_occurs",
                }),
            )
        })
        .unwrap_or_default();
    Control {
        action,
        direct_target_pc,
        return_site_pc: ret.map(&pc),
        fallthrough_pc: flow.fallthrough.map(pc),
        delay_slot_pc: slot,
        delay_slot_execution: rule,
    }
}

pub(super) fn psx(pc: u32, opcode: u32, media_relation: &'static str) -> Result<Word> {
    let i = psx_r3000a::decode_word(opcode, pc).context("R3000A dispatch outside typed profile")?;
    ensure!(
        psx_r3000a::encode_word(&i, pc)? == opcode,
        "R3000A typed word differs from dispatch"
    );
    let semantics = psx_r3000a::PsxR3000A::semantics(&i, &pc)?;
    Ok(Word {
        profile: psx_r3000a::PROFILE_ID,
        placed_pc: pc.into(),
        instruction_bytes: opcode.to_le_bytes(),
        form: format!("{:?}", i.form()),
        instruction: format!("{i:?}"),
        static_accesses: accesses(semantics.location_accesses),
        media_relation,
        vfpu_prefix_words: None,
        static_control: control(semantics.control_flow, u64::from),
    })
}

pub(super) fn ee(pc: u32, opcode: u32, media_relation: &'static str) -> Result<Word> {
    let i = r5900::decode_word(opcode, pc).context("R5900 dispatch outside typed profile")?;
    ensure!(
        r5900::encode_word(&i, pc)? == opcode,
        "R5900 typed word differs from dispatch"
    );
    let semantics = r5900::R5900::semantics(&i, &r5900::AnalysisPoint::new(pc))?;
    Ok(Word {
        profile: r5900::PROFILE_ID,
        placed_pc: pc.into(),
        instruction_bytes: opcode.to_le_bytes(),
        media_relation,
        form: format!("{:?}", i.form()),
        instruction: r5900::format_instruction(&i),
        vfpu_prefix_words: None,
        static_accesses: accesses(semantics.location_accesses),
        static_control: control(semantics.control_flow, |p| p.location.into()),
    })
}

pub(super) fn n64(pc: u32, opcode: u32, status: u32, media_relation: &'static str) -> Result<Word> {
    // The interpreter exposes a 32-bit virtual PC. Place it in its sign-extended address space.
    let pc = i64::from(pc as i32) as u64;
    let (fr, profile) = if status & (1 << 26) != 0 {
        (vr4300::StatusFr::One, vr4300::FR1_PROFILE_ID)
    } else {
        (vr4300::StatusFr::Zero, vr4300::FR0_PROFILE_ID)
    };
    let i =
        vr4300::decode_word(opcode, pc, fr).context("VR4300 dispatch outside typed FR profile")?;
    ensure!(
        vr4300::encode_word(&i, pc, fr)? == opcode,
        "VR4300 typed word differs from dispatch"
    );
    let at = vr4300::AnalysisPoint::new(pc);
    let semantics = match fr {
        vr4300::StatusFr::Zero => vr4300::Vr4300Fr0::semantics(&i, &at),
        vr4300::StatusFr::One => vr4300::Vr4300Fr1::semantics(&i, &at),
    }?;
    Ok(Word {
        profile,
        placed_pc: pc,
        instruction_bytes: opcode.to_be_bytes(),
        form: format!("{:?}", i.form()),
        instruction: format!("{i:?}"),
        static_accesses: accesses(semantics.location_accesses),
        media_relation,
        vfpu_prefix_words: None,
        static_control: control(semantics.control_flow, |p| p.location),
    })
}

#[path = "mips_dispatch_selection.rs"]
mod selection;
pub(super) use selection::{Dispatch, Point, Selection};

#[cfg(test)]
#[path = "mips_decode_tests.rs"]
mod tests;
