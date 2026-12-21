//! Placed MC68000 semantics for exact, producer-observed instruction bytes.
use anyhow::{ensure, Result};
use m68000::{
    AnalysisPoint, BranchKind, CodeLocation, Condition, Instruction, Mc68000, PrivilegeMode,
};
use serde_json::{json, Value};
use typed_isa_core::{ControlAction, ControlBoundary, ControlTarget, StaticSemantics, TypedIsa};

fn flag_condition(c: Condition, sr: u16) -> bool {
    let (carry, overflow, zero, negative) = (sr & 1 != 0, sr & 2 != 0, sr & 4 != 0, sr & 8 != 0);
    use Condition::*;
    match c {
        True => true,
        False => false,
        High => !carry && !zero,
        LowOrSame => carry || zero,
        CarryClear => !carry,
        CarrySet => carry,
        NotEqual => !zero,
        Equal => zero,
        OverflowClear => !overflow,
        OverflowSet => overflow,
        Plus => !negative,
        Minus => negative,
        GreaterOrEqual => negative == overflow,
        LessThan => negative != overflow,
        GreaterThan => !zero && negative == overflow,
        LessOrEqual => zero || negative != overflow,
    }
}

fn point(p: AnalysisPoint) -> Value {
    json!({"pc":p.location.logical_address(),"bus_address":p.location.bus_address(),"privilege":format!("{:?}",p.privilege)})
}

/// Decode exactly one big-endian instruction at a native logical PC using the entry SR.
pub fn decode(bytes: &[u8], pc: u32, sr: u16) -> Result<Value> {
    let at = CodeLocation::new(pc);
    let d = Mc68000::decode_one(bytes, &at)?;
    let i = d.instruction();
    let encoded = Mc68000::encode_one(i, &at)?;
    ensure!(
        d.source().as_slice() == bytes && encoded.as_slice() == bytes,
        "MC68000 consumed extent or round-trip bytes differ"
    );
    let privilege = if sr & 0x2000 != 0 {
        PrivilegeMode::Supervisor
    } else {
        PrivilegeMode::User
    };
    let semantics = Mc68000::semantics(i, &AnalysisPoint::new(at, privilege))?;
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
        Some(ControlTarget::Direct(p)) => (Some(point(p)), None),
        Some(ControlTarget::Indirect(t)) => (None, Some(format!("{t:?}"))),
        None => (None, None),
    };
    let cond = match i {
        Instruction::Branch {
            kind: BranchKind::Conditional(c),
            ..
        } => Some(json!({"condition":format!("{c:?}"),"taken":flag_condition(*c,sr)})),
        _ => None,
    };
    let db_condition = match i {
        Instruction::DecrementBranch {
            condition,
            register,
            ..
        } => Some(
            json!({"condition":format!("{condition:?}"),"holds":flag_condition(*condition,sr),"register":format!("{register:?}").to_lowercase()}),
        ),
        _ => None,
    };
    let accesses: Vec<_> = semantics.location_accesses.iter().map(|a| json!({"location":format!("{:?}",a.location),"kind":format!("{:?}",a.kind),"occurrence":format!("{:?}",a.occurrence)})).collect();
    Ok(
        json!({"profile":Mc68000::PROFILE_ID,"instruction":format!("{i:?}"),"form":format!("{:?}",i.form()),"byte_len":bytes.len(),"encoded_hex":hex::encode(bytes),"static_accesses":accesses,"static_control":{"action":action,"direct_target":direct,"indirect_target":indirect,"return_site":link.map(point),"resume":resume.map(point),"fallthrough":f.fallthrough.map(point),"boundary":boundary.map(|b| format!("{b:?}"))},"conditional_branch":cond,"decrement_condition":db_condition}),
    )
}

#[cfg(test)]
#[path = "m68000_decode_tests.rs"]
mod tests;
