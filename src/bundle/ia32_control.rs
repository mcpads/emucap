//! Static IA-32 control transfers for the shared integer instruction set.
use i386::{AddressSize, AnalysisPoint};
use serde_json::{json, Value};
use typed_isa_core::{ControlAction, ControlBoundary, ControlTarget};

fn location(p: AnalysisPoint) -> Value {
    json!({"cs": p.location.selector(), "eip": p.location.offset()})
}

pub(super) fn control(flow: i386::ControlFlow) -> Value {
    let (action, target, link, resume, boundary) = match flow.action {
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
        ControlAction::Boundary(b) => match b {
            ControlBoundary::Trap {
                kind,
                target,
                resume,
            } => ("trap", target, None, resume, Some(kind)),
            ControlBoundary::Wait { kind, resume } => {
                ("wait", None, None, Some(resume), Some(kind))
            }
            ControlBoundary::Stop { kind } => ("stop", None, None, None, Some(kind)),
            ControlBoundary::ProfileExit { kind, target } => {
                ("profile_exit", target, None, None, Some(kind))
            }
        },
    };
    let (direct, indirect) = match target {
        Some(ControlTarget::Direct(p)) => (Some(location(p)), None),
        Some(ControlTarget::Indirect(t)) => (None, Some(format!("{t:?}"))),
        None => (None, None),
    };
    json!({"action":action, "direct_target":direct, "indirect_target":indirect,
        "fallthrough":flow.fallthrough.map(location), "return_site":link.map(location),
        "resume":resume.map(location), "boundary":boundary.map(|b| format!("{b:?}"))})
}

fn condition_predicate(condition: i386::Condition, flags: u32) -> (&'static str, bool) {
    use i386::Condition::*;
    let carry = flags & 1 != 0;
    let parity = flags & (1 << 2) != 0;
    let zero = flags & (1 << 6) != 0;
    let sign = flags & (1 << 7) != 0;
    let overflow = flags & (1 << 11) != 0;
    match condition {
        Overflow => ("OF", overflow),
        NotOverflow => ("!OF", !overflow),
        Below => ("CF", carry),
        NotBelow => ("!CF", !carry),
        Equal => ("ZF", zero),
        NotEqual => ("!ZF", !zero),
        BelowOrEqual => ("CF || ZF", carry || zero),
        Above => ("!CF && !ZF", !carry && !zero),
        Sign => ("SF", sign),
        NotSign => ("!SF", !sign),
        Parity => ("PF", parity),
        NotParity => ("!PF", !parity),
        Less => ("SF != OF", sign != overflow),
        GreaterOrEqual => ("SF == OF", sign == overflow),
        LessOrEqual => ("ZF || (SF != OF)", zero || sign != overflow),
        Greater => ("!ZF && (SF == OF)", !zero && sign == overflow),
    }
}

pub(super) fn branch_predicate(
    ins: &i386::Instruction,
    flags: u32,
    ecx: u32,
) -> Option<(String, bool)> {
    use i386::{LoopCondition, Operation};
    let (counter, mask) = match ins.prefixes().effective_address_size(ins.code_mode()) {
        AddressSize::Bits16 => ("CX", u32::from(u16::MAX)),
        AddressSize::Bits32 => ("ECX", u32::MAX),
    };
    match ins.operation() {
        Operation::ConditionalJump(c) => {
            let (expression, taken) = condition_predicate(c, flags);
            Some((expression.into(), taken))
        }
        Operation::JumpCounterZero => Some((format!("{counter} == 0"), ecx & mask == 0)),
        Operation::Loop(c) => {
            let zero = flags & (1 << 6) != 0;
            let (extra, active) = match c {
                LoopCondition::Always => ("", true),
                LoopCondition::Equal => (" && ZF", zero),
                LoopCondition::NotEqual => (" && !ZF", !zero),
            };
            Some((
                format!("{counter}.wrapping_sub(1) != 0{extra}"),
                ecx.wrapping_sub(1) & mask != 0 && active,
            ))
        }
        _ => None,
    }
}
