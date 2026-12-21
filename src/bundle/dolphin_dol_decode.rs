//! Decode the actual I-cache word at the effective PC and preserve media provenance.
use super::Hit;
use anyhow::{ensure, Result};
use powerpc_gekko_750cl as ppc;
use serde::Serialize;
use typed_isa_core::{AccessKind, AccessOccurrence, ControlAction, ControlTarget, StaticSemantics};

#[derive(Serialize)]
pub(super) struct Dispatch {
    ordinal: u64,
    tick: u64,
    virtual_pc: u32,
    physical_pc: u32,
    pvr: u32,
    msr: u32,
    lr: u32,
    ctr: u32,
    profile: &'static str,
    bytes_be: [u8; 4],
    media_relation: &'static str,
    compared_dol_offset: Option<usize>,
    instruction: String,
    static_accesses: Vec<Access>,
    control_action: &'static str,
    direct_target_pc: Option<u32>,
    indirect_target: Option<String>,
    fallthrough_pc: Option<u32>,
    return_site_pc: Option<u32>,
    next_native_dispatch: Option<Successor>,
}

#[derive(Serialize)]
struct Access {
    location: String,
    kind: &'static str,
    conditional: bool,
}

#[derive(Serialize)]
struct Successor {
    ordinal: u64,
    tick: u64,
    pc: u32,
}

impl Dispatch {
    pub(super) fn observe_successor(&mut self, ordinal: u64, tick: u64, pc: u32) {
        if self.ordinal.checked_add(1) == Some(ordinal) {
            self.next_native_dispatch = Some(Successor { ordinal, tick, pc });
        }
    }
}

pub(super) fn interpret(
    system: &str,
    ordinal: u64,
    tick: u64,
    pc: u32,
    state: &[u8],
    hit: &Hit,
) -> Result<Dispatch> {
    let cell = |i: usize| u32::from_le_bytes(state[i * 4..i * 4 + 4].try_into().unwrap());
    let (opcode, msr, pvr) = (cell(1), cell(4), cell(204));
    ensure!(
        msr & 1 == 0,
        "little-endian PPC execution outside qualified profiles"
    );
    let point = ppc::AnalysisPoint::new(pc);
    let (profile, instruction, encoded, semantics) = match (system, pvr) {
        ("gamecube", 0x00083214) => {
            let i = ppc::decode_gekko_word(opcode, pc)?;
            let encoded = ppc::encode_gekko_word(&i, pc)?;
            let semantics = ppc::PowerPcGekko::semantics(&i, &point)?;
            (ppc::GEKKO_PROFILE_ID, i, encoded, semantics)
        }
        ("wii", 0x00087102) => {
            let i = ppc::decode_750cl_word(opcode, pc)?;
            let encoded = ppc::encode_750cl_word(&i, pc)?;
            let semantics = ppc::PowerPc750Cl::semantics(&i, &point)?;
            (ppc::POWERPC_750CL_PROFILE_ID, i, encoded, semantics)
        }
        _ => anyhow::bail!("system and observed PPC PVR do not identify a qualified profile"),
    };
    ensure!(
        encoded == opcode,
        "typed encoding differs from actual PPC dispatch"
    );
    let flow = semantics.control_flow;
    let (control_action, target, ret) = match flow.action {
        ControlAction::Continue => ("continue", None, None),
        ControlAction::Transfer { target } => ("transfer", Some(target), None),
        ControlAction::LinkedTransfer {
            target,
            return_site,
        } => ("linked_transfer", Some(target), Some(return_site)),
        ControlAction::Return { target } => ("return", Some(ControlTarget::Indirect(target)), None),
        ControlAction::ExceptionReturn { target } => (
            "exception_return",
            Some(ControlTarget::Indirect(target)),
            None,
        ),
        ControlAction::Boundary(_) => ("boundary", None, None),
    };
    let (direct_target_pc, indirect_target) = match target {
        Some(ControlTarget::Direct(p)) => (Some(p.location), None),
        Some(ControlTarget::Indirect(i)) => (None, Some(format!("{i:?}"))),
        None => (None, None),
    };
    let media_relation = match hit.original_opcode {
        Some(original) if original == opcode => "matches_dol",
        Some(_) => "differs_from_dol",
        None => "outside_dol",
    };
    let static_accesses = semantics
        .location_accesses
        .into_iter()
        .map(|a| Access {
            location: format!("{:?}", a.location),
            kind: match a.kind {
                AccessKind::Read => "read",
                AccessKind::Write => "write",
            },
            conditional: a.occurrence == AccessOccurrence::Conditional,
        })
        .collect();
    Ok(Dispatch {
        ordinal,
        tick,
        virtual_pc: pc,
        physical_pc: cell(2),
        pvr,
        msr,
        lr: cell(7),
        ctr: cell(8),
        profile,
        bytes_be: opcode.to_be_bytes(),
        media_relation,
        compared_dol_offset: hit.file_offset,
        instruction: format!("{instruction:?}"),
        static_accesses,
        control_action,
        direct_target_pc,
        indirect_target,
        fallthrough_pc: flow.fallthrough.map(|p| p.location),
        return_site_pc: ret.map(|p| p.location),
        next_native_dispatch: None,
    })
}
