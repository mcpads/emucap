//! Compare V810 dispatches with the disc's original initial program load image.
use super::{
    dispatch_samples::Samples,
    instruction_trace::{number, verify_checked_window_observing},
    pcfx_ipl,
    publish::verify_published_recording,
};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{collections::BTreeSet, path::Path};
use typed_isa_core::{ControlAction, ControlTarget, StaticSemantics};

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    disc_graph_sha256: String,
    track: String,
    track_sha256: String,
    index01_sector: u32,
    sector_bytes: u32,
    first_ipl_sector: u32,
    ram_start: u32,
    entry: u32,
    ipl_bytes: usize,
    pc: u32,
    track_file_offset: Option<u64>,
    expected_halfword: Option<u16>,
    instruction_records: u64,
    matching_dispatches: u64,
    differing_dispatches: u64,
    outside_dispatches: u64,
    matched: Samples,
    differed: Samples,
    outside: Samples,
    #[serde(skip_serializing_if = "Option::is_none")]
    typed: Option<TypedDispatch>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ipl_dispatches: Vec<TypedDispatch>,
}
pub fn lookup(bundle: &Path, digest: &str, cue: &Path, address: u64) -> Result<Receipt> {
    lookup_selected(bundle, digest, cue, address, None, &[])
}

pub fn lookup_selected(
    bundle: &Path,
    digest: &str,
    cue: &Path,
    address: u64,
    ordinal: Option<u64>,
    ipl_ordinals: &[u64],
) -> Result<Receipt> {
    ensure!(
        ipl_ordinals.len() <= 512 && (ordinal.is_none() || ipl_ordinals.is_empty()),
        "select one PC ordinal or up to 512 IPL ordinals"
    );
    let requested: BTreeSet<_> = ipl_ordinals.iter().copied().collect();
    ensure!(
        requested.len() == ipl_ordinals.len(),
        "duplicate V810 ordinal"
    );
    let pc: u32 = address.try_into()?;
    ensure!(pc.is_multiple_of(2), "unaligned V810 PC");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    ensure!(
        m.runtime.system == "pcfx"
            && m.runtime.adapter_id == "mednafen"
            && m.request.event_classes.iter().any(|e| matches!(
                e.id.as_str(),
                "pcfx_cpu_instruction" | super::pcfx_program::ROW
            )),
        "expected Mednafen V810 trace"
    );
    let sha = m
        .runtime
        .content
        .sha256
        .as_deref()
        .context("missing disc graph digest")?;
    let boot = pcfx_ipl::load(cue, sha, m.runtime.content.bytes)?;
    let expected = boot.word(pc);
    let mut r = Receipt {
        manifest_sha256: digest.into(),
        disc_graph_sha256: sha.into(),
        track: boot.track.clone(),
        track_sha256: boot.track_sha.clone(),
        index01_sector: boot.index01,
        sector_bytes: boot.stride,
        first_ipl_sector: boot.first_sector,
        ram_start: boot.start,
        entry: boot.entry,
        ipl_bytes: boot.data.len(),
        pc,
        track_file_offset: expected.map(|x| x.0),
        expected_halfword: expected.map(|x| x.1),
        instruction_records: 0,
        matching_dispatches: 0,
        differing_dispatches: 0,
        outside_dispatches: 0,
        matched: Samples::default(),
        differed: Samples::default(),
        outside: Samples::default(),
        typed: None,
        ipl_dispatches: Vec::with_capacity(requested.len()),
    };
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let observed = number(e, "pc")?.try_into()?;
        let opcode: u16 = number(e, "opcode")?.try_into()?;
        let current = number(e, "ordinal")?;
        if let Some(prev) = r
            .typed
            .as_mut()
            .or_else(|| r.ipl_dispatches.last_mut())
            .filter(|prev| prev.ordinal.checked_add(1) == Some(current))
        {
            prev.observe_successor(e, observed)?;
        }
        if ordinal == Some(current) && observed == pc {
            r.typed = Some(typed_dispatch(e, pc, opcode, &boot)?);
        }
        if requested.contains(&current) {
            ensure!(
                boot.word(observed).is_some(),
                "requested V810 ordinal lies outside the IPL"
            );
            r.ipl_dispatches
                .push(typed_dispatch(e, observed, opcode, &boot)?);
        }
        let samples = match boot.word(observed) {
            Some((_, raw)) if raw == opcode => {
                r.matching_dispatches += 1;
                &mut r.matched
            }
            Some(_) => {
                r.differing_dispatches += 1;
                &mut r.differed
            }
            None => {
                r.outside_dispatches += 1;
                &mut r.outside
            }
        };
        if observed == pc {
            samples.record(number(e, "ordinal")?, e.clock.tick, u32::from(opcode));
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified()
            && r.matching_dispatches + r.differing_dispatches + r.outside_dispatches
                == trace.instruction_records,
        "incomplete V810 dispatch count"
    );
    ensure!(
        ordinal.is_none() || r.typed.is_some(),
        "requested PC and ordinal absent from V810 interval"
    );
    ensure!(
        r.ipl_dispatches.len() == requested.len(),
        "missing V810 IPL ordinal"
    );
    r.instruction_records = trace.instruction_records;
    Ok(r)
}

#[derive(Serialize)]
struct TypedDispatch {
    ordinal: u64,
    pc: u32,
    tick: u64,
    profile: &'static str,
    executed_bytes: String,
    instruction: String,
    source_halfwords: Vec<Option<(u64, u16)>>,
    matches_ipl: Option<bool>,
    action: String,
    direct_target: Option<u32>,
    fallthrough: Option<u32>,
    psw: u32,
    branch_taken: Option<bool>,
    branch_predicate: Option<&'static str>,
    expected_branch_pc: Option<u32>,
    next_pc: Option<u32>,
    gprs_before: [u32; 32],
    gprs_after: Option<[u32; 32]>,
    changed_registers: Option<Vec<Change>>,
}

#[derive(Serialize)]
struct Change {
    register: usize,
    before: u32,
    after: u32,
}

fn gprs(e: &super::event::EventEnvelope) -> Result<[u32; 32]> {
    let mut values = [0; 32];
    for (i, v) in values.iter_mut().enumerate() {
        *v = number(e, &format!("r{i}"))?.try_into()?;
    }
    Ok(values)
}

impl TypedDispatch {
    fn observe_successor(&mut self, e: &super::event::EventEnvelope, pc: u32) -> Result<()> {
        self.next_pc = Some(pc);
        let after = gprs(e)?;
        self.gprs_after = Some(after);
        self.changed_registers = Some(
            self.gprs_before
                .iter()
                .copied()
                .zip(after)
                .enumerate()
                .filter_map(|(register, (before, after))| {
                    (before != after).then_some(Change {
                        register,
                        before,
                        after,
                    })
                })
                .collect(),
        );
        Ok(())
    }
}

fn typed_dispatch(
    e: &super::event::EventEnvelope,
    pc: u32,
    opcode: u16,
    boot: &pcfx_ipl::Boot,
) -> Result<TypedDispatch> {
    let mut words = vec![opcode];
    if e.class == super::pcfx_program::ROW && number(e, "program_bytes")? == 4 {
        words.push(number(e, "extension")?.try_into()?);
    }
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let instruction = v810::decode_bytes(&bytes)
        .context("incomplete or unsupported serviced V810 instruction")?
        .into_instruction();
    ensure!(
        v810::encode_bytes(&instruction)? == bytes,
        "V810 encoding differs from serviced bytes"
    );
    let flow = v810::V810::semantics(&instruction, &pc)?.control_flow;
    let direct_target = match &flow.action {
        ControlAction::Transfer {
            target: ControlTarget::Direct(pc),
        }
        | ControlAction::LinkedTransfer {
            target: ControlTarget::Direct(pc),
            ..
        } => Some(*pc),
        _ => None,
    };
    let source_halfwords: Vec<_> = (0..words.len())
        .map(|i| boot.word(pc.wrapping_add((i * 2) as u32)))
        .collect();
    let matches_ipl = source_halfwords
        .iter()
        .zip(&words)
        .try_fold(true, |same, (source, word)| {
            Some(same && source.as_ref()?.1 == *word)
        });
    let psw = number(e, "psw")?.try_into()?;
    let predicate = match instruction {
        v810::Instruction::Branch { condition, .. } => Some(condition_holds(condition, psw)),
        _ => None,
    };
    let branch_taken = predicate.map(|(_, taken)| taken);
    Ok(TypedDispatch {
        ordinal: number(e, "ordinal")?,
        pc,
        tick: e.clock.tick,
        profile: v810::PROFILE_ID,
        executed_bytes: hex::encode(bytes),
        instruction: format!("{instruction:?}"),
        source_halfwords,
        matches_ipl,
        action: format!("{:?}", flow.action),
        direct_target,
        fallthrough: flow.fallthrough,
        psw,
        branch_taken,
        branch_predicate: predicate.map(|(formula, _)| formula),
        expected_branch_pc: branch_taken.and_then(|taken| {
            if taken {
                direct_target
            } else {
                flow.fallthrough
            }
        }),
        next_pc: None,
        gprs_before: gprs(e)?,
        gprs_after: None,
        changed_registers: None,
    })
}

fn condition_holds(condition: v810::Condition, psw: u32) -> (&'static str, bool) {
    use v810::Condition::*;
    let zero = psw & 1 != 0;
    let sign = psw & 2 != 0;
    let overflow = psw & 4 != 0;
    let carry = psw & 8 != 0;
    let less = sign != overflow;
    match condition {
        Overflow => ("OV", overflow),
        CarryOrLower => ("CY", carry),
        ZeroOrEqual => ("Z", zero),
        NotHigher => ("CY || Z", carry || zero),
        Negative => ("S", sign),
        Always => ("true", true),
        LessThan => ("S != OV", less),
        LessOrEqual => ("Z || (S != OV)", less || zero),
        NoOverflow => ("!OV", !overflow),
        NoCarryOrNotLower => ("!CY", !carry),
        NotZeroOrNotEqual => ("!Z", !zero),
        Higher => ("!CY && !Z", !carry && !zero),
        Positive => ("!S", !sign),
        Never => ("false", false),
        GreaterOrEqual => ("S == OV", !less),
        GreaterThan => ("!Z && (S == OV)", !less && !zero),
    }
}
