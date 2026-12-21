//! Placed TLCS-900/H semantics from the bytes serviced by the instruction reader.
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use tlcs900h::{
    AnalysisPoint, Condition, DestinationMemoryInstruction as D, Instruction, MainInstruction,
    RegisterInstruction, Tlcs900H,
};
use typed_isa_core::{ControlAction, ControlBoundary, ControlTarget, StaticSemantics, TypedIsa};

fn branch_predicate(condition: Condition, sr: u16) -> (&'static str, bool) {
    let sign = sr & 0x80 != 0;
    let zero = sr & 0x40 != 0;
    let overflow = sr & 4 != 0;
    let carry = sr & 1 != 0;
    match condition {
        Condition::False => ("false", false),
        Condition::LessThan => ("S != V", sign != overflow),
        Condition::LessOrEqual => ("Z || (S != V)", zero || sign != overflow),
        Condition::UnsignedLessOrEqual => ("C || Z", carry || zero),
        Condition::ParityEvenOrOverflow => ("V", overflow),
        Condition::Minus => ("S", sign),
        Condition::Zero => ("Z", zero),
        Condition::Carry => ("C", carry),
        Condition::True => ("true", true),
        Condition::GreaterOrEqual => ("S == V", sign == overflow),
        Condition::GreaterThan => ("!Z && (S == V)", !zero && sign == overflow),
        Condition::UnsignedGreaterThan => ("!C && !Z", !carry && !zero),
        Condition::ParityOddOrNoOverflow => ("!V", !overflow),
        Condition::Plus => ("!S", !sign),
        Condition::NotZero => ("!Z", !zero),
        Condition::NotCarry => ("!C", !carry),
    }
}

/// Decode the complete native instruction and resolve direct targets using its entry PC.
pub fn decode(bytes: &[u8], pc: u32, sr: u16) -> Result<Value> {
    ensure!(pc <= 0xff_ffff, "expected a 24-bit TLCS-900/H PC");
    let decoded = Tlcs900H::decode_one(bytes, &pc)?;
    let i = decoded.instruction();
    ensure!(
        decoded.source().as_slice() == bytes && Tlcs900H::encode_one(i, &pc)?.as_slice() == bytes,
        "TLCS-900/H served byte extent or round-trip differs"
    );
    // NeoPop's statusRFP selects one of four physical GPR banks.
    let bank = ((sr >> 8) & 3) as u8;
    let semantics = Tlcs900H::semantics(i, &AnalysisPoint::with_current_bank(pc, bank))?;
    let f = semantics.control_flow;
    let (action, target, link, resume, boundary) = match f.action {
        ControlAction::Continue => ("continue", None, None, None, None),
        ControlAction::Transfer { target } => ("transfer", Some(target), None, None, None),
        ControlAction::LinkedTransfer {
            target,
            return_site,
        } => (
            "linked_transfer",
            Some(target),
            Some(return_site),
            None,
            None,
        ),
        ControlAction::Return { target } => (
            "return",
            Some(ControlTarget::Indirect(target)),
            None,
            None,
            None,
        ),
        ControlAction::ExceptionReturn { target } => (
            "exception_return",
            Some(ControlTarget::Indirect(target)),
            None,
            None,
            None,
        ),
        ControlAction::Boundary(ControlBoundary::Trap {
            kind,
            target,
            resume,
        }) => ("trap", target, None, resume, Some(kind)),
        ControlAction::Boundary(ControlBoundary::Wait { kind, resume }) => {
            ("wait", None, None, Some(resume), Some(kind))
        }
        ControlAction::Boundary(ControlBoundary::Stop { kind }) => {
            ("stop", None, None, None, Some(kind))
        }
        ControlAction::Boundary(ControlBoundary::ProfileExit { kind, target }) => {
            ("profile_exit", target, None, None, Some(kind))
        }
    };
    let (direct, indirect) = match target {
        Some(ControlTarget::Direct(p)) => (Some(p.location), None),
        Some(ControlTarget::Indirect(t)) => (None, Some(format!("{t:?}"))),
        None => (None, None),
    };
    let control_condition = match i {
        Instruction::Main(
            MainInstruction::JumpRelative { condition, .. }
            | MainInstruction::JumpRelativeLong { condition, .. },
        ) => Some(*condition),
        Instruction::DestinationMemory(op) => match op.instruction {
            D::Jump(c) | D::Call(c) | D::Return(c) => Some(c),
            _ => None,
        },
        _ => None,
    };
    let predicate = |c: Condition, output: &str| {
        let (formula, value) = branch_predicate(c, sr);
        json!({"condition":format!("{c:?}"),"formula":formula,(output):value,
            "flags":{"S":sr&0x80!=0,"Z":sr&0x40!=0,"V":sr&4!=0,"C":sr&1!=0}})
    };
    let branch = control_condition.map(|c| predicate(c, "taken"));
    let set_condition = match i {
        Instruction::Register(op) => match op.instruction {
            RegisterInstruction::SetCondition(c) => Some(predicate(c, "value")),
            _ => None,
        },
        _ => None,
    };
    let accesses: Vec<_> = semantics
        .location_accesses
        .iter()
        .map(|a| {
            json!({
                "location":format!("{:?}",a.location),"kind":format!("{:?}",a.kind),
                "occurrence":format!("{:?}",a.occurrence)
            })
        })
        .collect();
    Ok(json!({
        "profile":Tlcs900H::PROFILE_ID,"instruction":format!("{i:?}"),
        "form":format!("{:?}",i.form()),"byte_len":bytes.len(),"encoded_hex":hex::encode(bytes),
        "pc":pc,"register_bank":bank,"static_accesses":accesses,"conditional_branch":branch,"set_condition":set_condition,"static_control":{"action":action,"direct_target":direct,
        "indirect_target":indirect,"return_site":link.map(|p|p.location),"resume":resume.map(|p|p.location),
        "fallthrough":f.fallthrough.map(|p|p.location),"boundary":boundary.map(|b|format!("{b:?}"))}
    }))
}

#[cfg(test)]
#[path = "tlcs900h_decode_tests.rs"]
mod tests;
