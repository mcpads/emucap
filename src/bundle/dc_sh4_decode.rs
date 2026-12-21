//! Placed SH-4 semantics for a single native dispatch in a sealed standalone ELF run.
use super::dc_elf_fetch::{self, Coordinate, Dispatch};
use super::publish::verify_published_recording;
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sh4::{AnalysisPoint, FloatBank, GeneralRegisterBank, Sh4Profile};
use std::path::Path;
use typed_isa_core::{ControlAction, ControlBoundary, ControlTarget, StaticSemantics, TypedIsa};

#[derive(Serialize)]
struct Meaning {
    profile: &'static str,
    instruction: String,
    form: String,
    encoded_le: String,
    alternate_float_bank: bool,
    banked_gpr: bool,
    action: &'static str,
    direct_target_pc: Option<u32>,
    indirect_target: Option<String>,
    fallthrough_pc: Option<u32>,
    return_site_pc: Option<u32>,
    resume_pc: Option<u32>,
    delay_slot_pc: Option<u32>,
}

fn placed<P>(row: Dispatch) -> Result<Meaning>
where
    P: Sh4Profile
        + StaticSemantics<
            AnalysisPoint = AnalysisPoint,
            IndirectTarget = sh4::IndirectTarget,
            Boundary = sh4::Boundary,
            Location = sh4::Location,
            Reference = sh4::Reference,
            SemanticError = sh4::SemanticError,
        > + TypedIsa<CodeLocation = u32, DecodeError = sh4::DecodeError, EncodeError = sh4::EncodeError>,
{
    let bytes = row.opcode.to_le_bytes();
    let decoded = P::decode_one(&bytes, &row.pc)
        .map_err(|e| anyhow::anyhow!("unsupported SH-4 opcode or FPSCR state: {e:?}"))?;
    let ins = decoded.instruction();
    ensure!(
        P::encode_one(ins, &row.pc)
            .map_err(|e| anyhow::anyhow!("{e:?}"))?
            .as_slice()
            == bytes,
        "SH-4 decode did not round trip"
    );
    let banked_gpr = row.sr & 0x6000_0000 == 0x6000_0000;
    let alternate_float_bank = row.fpscr & (1 << 21) != 0;
    let point = AnalysisPoint::for_profile::<P>(
        row.pc,
        if banked_gpr {
            GeneralRegisterBank::Banked
        } else {
            GeneralRegisterBank::Primary
        },
        if alternate_float_bank {
            FloatBank::Alternate
        } else {
            FloatBank::Primary
        },
    );
    let flow = P::semantics(ins, &point)
        .map_err(|e| anyhow::anyhow!("unsupported SH-4 semantics: {e:?}"))?
        .control_flow;
    let (action, target, link, resume) = match flow.action {
        ControlAction::Continue => ("continue", None, None, None),
        ControlAction::Transfer { target } => ("transfer", Some(target), None, None),
        ControlAction::LinkedTransfer {
            target,
            return_site,
        } => ("linked_transfer", Some(target), Some(return_site), None),
        ControlAction::Return { target } => {
            ("return", Some(ControlTarget::Indirect(target)), None, None)
        }
        ControlAction::ExceptionReturn { target } => (
            "exception_return",
            Some(ControlTarget::Indirect(target)),
            None,
            None,
        ),
        ControlAction::Boundary(ControlBoundary::Trap { target, resume, .. }) => {
            ("trap", target, None, resume)
        }
        ControlAction::Boundary(ControlBoundary::Wait { resume, .. }) => {
            ("wait", None, None, Some(resume))
        }
        ControlAction::Boundary(_) => anyhow::bail!("unsupported SH-4 control boundary"),
    };
    let (direct_target_pc, indirect_target) = match target {
        Some(ControlTarget::Direct(p)) => (Some(p.location), None),
        Some(ControlTarget::Indirect(t)) => (None, Some(format!("{t:?}"))),
        None => (None, None),
    };
    Ok(Meaning {
        profile: P::PROFILE_ID,
        instruction: ins.to_string(),
        form: format!("{:?}", ins.form()),
        encoded_le: hex::encode(bytes),
        alternate_float_bank,
        banked_gpr,
        action,
        direct_target_pc,
        indirect_target,
        fallthrough_pc: flow.fallthrough.map(|p| p.location),
        return_site_pc: link.map(|p| p.location),
        resume_pc: resume.map(|p| p.location),
        delay_slot_pc: flow.delay_slot.map(|d| d.point.location),
    })
}

fn meaning(row: Dispatch) -> Result<Meaning> {
    ensure!(
        row.fpscr & !0x003f_ffff == 0 && row.fpscr & 3 < 2,
        "unsupported SH-4 FPSCR reserved bits or rounding mode"
    );
    ensure!(
        (row.fetch_sr | row.sr) & !0x7000_83f3 == 0 && (row.slot == 2 || row.fetch_sr == row.sr),
        "invalid SH-4 fetch/execute SR"
    );
    match ((row.fpscr >> 19) & 1, (row.fpscr >> 20) & 1) {
        (0, 0) => placed::<sh4::Sh4Pr0Sz0>(row),
        (0, 1) => placed::<sh4::Sh4Pr0Sz1>(row),
        (1, 0) => placed::<sh4::Sh4Pr1Sz0>(row),
        _ => placed::<sh4::Sh4Pr1Sz1>(row),
    }
}

// Flycast dispatches the untaken BF/S or BT/S successor in its outer loop.
fn outer_successor(owner: Dispatch) -> bool {
    match owner.opcode >> 8 {
        0x8d => owner.sr & 1 == 0,
        0x8f => owner.sr & 1 != 0,
        _ => false,
    }
}

fn check_slot(owner: Dispatch, m: &Meaning, slot: Dispatch) -> Result<()> {
    let kind = if m.action == "exception_return" { 2 } else { 1 };
    ensure!(
        owner.slot == 0
            && owner.ordinal.checked_add(1) == Some(slot.ordinal)
            && m.delay_slot_pc == Some(slot.pc)
            && !outer_successor(owner)
            && slot.slot == kind
            && slot.fetch_sr == owner.sr
            && slot.sr
                == if kind == 2 {
                    owner.ssr & 0x7000_83f3
                } else {
                    owner.sr
                },
        "SH-4 native delay slot disagrees with placed owner"
    );
    Ok(())
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    media_sha256: String,
    isa_revision: &'static str,
    instruction_records: u64,
    dispatch: Dispatch,
    initial_load: Coordinate,
    load_matches: Option<bool>,
    meaning: Meaning,
    observed_slot_owner: Option<Dispatch>,
    observed_delay_slot: Option<Dispatch>,
    observed_untaken_sequential: Option<Dispatch>,
}

pub fn decode(bundle: &Path, digest: &str, media: &Path, ordinal: u64) -> Result<Receipt> {
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest),
        "manifest digest mismatch"
    );
    let manifest_sha256 = checked.manifest_sha256.clone();
    let (elf, media_sha256) = dc_elf_fetch::load_media(&checked, media)?;
    let (mut previous, mut selected, mut next) = (None, None, None);
    let instruction_records = dc_elf_fetch::visit(checked, digest, &registry, |row| {
        if ordinal.checked_sub(1) == Some(row.ordinal) {
            previous = Some(row);
        }
        if ordinal == row.ordinal {
            selected = Some(row);
        }
        if ordinal.checked_add(1) == Some(row.ordinal) {
            next = Some(row);
        }
        Ok(())
    })?;
    let dispatch = selected.context("requested SH-4 dispatch outside the sealed interval")?;
    let decoded = meaning(dispatch)?;
    if dispatch.slot == 0 {
        if let Some(owner) = previous.filter(|r| r.slot == 0 && r.pc.wrapping_add(2) == dispatch.pc)
        {
            ensure!(
                meaning(owner)?.delay_slot_pc.is_none() || outer_successor(owner),
                "SH-4 delay-slot dispatch lost its native slot tag"
            );
        }
    }
    if next.is_some_and(|r| r.slot != 0) {
        ensure!(
            decoded.delay_slot_pc.is_some() && dispatch.slot == 0,
            "native SH-4 slot follows an instruction without a delay slot"
        );
    }
    let observed_slot_owner = if dispatch.slot != 0 {
        let owner = previous.context("SH-4 delay-slot owner outside the sealed interval")?;
        check_slot(owner, &meaning(owner)?, dispatch)?;
        Some(owner)
    } else {
        None
    };
    let mut observed_untaken_sequential = None;
    let observed_delay_slot = if decoded.delay_slot_pc.is_some() {
        let slot = next.context("SH-4 delay slot outside the sealed interval")?;
        if outer_successor(dispatch) {
            ensure!(
                dispatch.slot == 0 && slot.slot == 0 && decoded.delay_slot_pc == Some(slot.pc),
                "untaken SH-4 delayed branch lacks a sequential native dispatch"
            );
            observed_untaken_sequential = Some(slot);
            None
        } else {
            check_slot(dispatch, &decoded, slot)?;
            Some(slot)
        }
    } else {
        None
    };
    let initial_load = Coordinate::parse(&elf, dispatch.pc)?;
    let load_matches = initial_load.load_opcode.map(|word| word == dispatch.opcode);
    Ok(Receipt {
        manifest_sha256,
        media_sha256,
        isa_revision: "ab04e8a4160d56e990e64daac0bdae14477383db",
        instruction_records,
        dispatch,
        initial_load,
        load_matches,
        meaning: decoded,
        observed_slot_owner,
        observed_delay_slot,
        observed_untaken_sequential,
    })
}

#[cfg(test)]
#[path = "dc_sh4_decode_tests.rs"]
mod tests;
