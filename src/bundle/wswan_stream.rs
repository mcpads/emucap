//! Resolve the bytes returned through V30MZ FETCH, FETCHOP and FETCHuint16.
use super::{
    event::EventEnvelope,
    instruction_trace::{number, verify_checked_window_observing},
    mednafen_fetch::wswan_file_offset,
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use typed_isa_core::{ControlAction, ControlTarget, StaticSemantics, TypedIsa};
use v30mz::{
    AnalysisPoint, CodeLocation, Condition, InterruptState, LoopCondition, V30Mz,
    VSeriesInstruction,
};

pub(super) const CLASS: &str = "wswan_stream_instruction";
pub(super) const FENCE: &str = "wswan_stream_instruction_fence";

#[derive(Serialize)]
pub(super) struct Byte {
    lane: u8,
    pub(super) tick: u64,
    address: u32,
    returned: u8,
    selector: u8,
    file_offset: Option<u32>,
}

pub(super) fn reads(
    e: &EventEnvelope,
    size: u64,
    mut visit: impl FnMut(Byte, &[u8]) -> Result<()>,
) -> Result<()> {
    let text = e.payload["stream_le"]
        .as_str()
        .context("missing WonderSwan encoding bytes")?;
    ensure!(
        text.len() <= 31 * 42 && text.len().is_multiple_of(42),
        "invalid WonderSwan instruction stream extent"
    );
    let data = hex::decode(text)?;
    let cs = u32::from(u16::try_from(number(e, "cs")?)?);
    let mut ip = u16::try_from(number(e, "ip")?)?.wrapping_add(1);
    let mut expected_high = None;
    let mut tick = e.clock.tick;
    for b in data.as_chunks::<21>().0 {
        let lane = b[0];
        let time = u64::from_le_bytes(b[1..9].try_into()?);
        let address = u32::from_le_bytes(b[9..13].try_into()?);
        let offset = u32::from_le_bytes(b[13..17].try_into()?);
        let (returned, raw, kind, selector) = (b[17], b[18], b[19], b[20]);
        ensure!(
            time >= tick && lane <= 3 && (lane == 2) == expected_high.is_some(),
            "invalid WonderSwan word pair or time"
        );
        let physical = expected_high
            .take()
            .unwrap_or_else(|| ((cs << 4) + u32::from(ip)) & 0xfffff);
        ensure!(
            address == physical,
            "WonderSwan instruction read differs from native CS:IP or word lane"
        );
        ip = ip.wrapping_add(1);
        if lane == 1 {
            expected_high = Some((physical + 1) & 0xfffff);
        }
        let page = address >> 16;
        let expected_selector = if page < 4 {
            number(e, &format!("bank{page}"))? as u8
        } else {
            ((number(e, "bank0")? as u8) << 4) | page as u8
        };
        ensure!(
            selector == expected_selector,
            "WonderSwan stream bank differs from native dispatch"
        );
        let file_offset = match kind {
            0 if raw == 0 && offset == 0 => None,
            1 if page >= 2
                && raw == returned
                && wswan_file_offset(address, selector, size) == Some(u64::from(offset)) =>
            {
                Some(offset)
            }
            _ => anyhow::bail!("invalid WonderSwan stream byte source"),
        };
        visit(
            Byte {
                lane,
                tick: time,
                address,
                returned,
                selector,
                file_offset,
            },
            b,
        )?;
        tick = time;
    }
    ensure!(expected_high.is_none(), "truncated native word read");
    Ok(())
}

fn condition(c: Condition, flags: u16, cx: u16) -> (&'static str, bool) {
    let (carry, parity, zero, sign, overflow) = (
        flags & 1 != 0,
        flags & 4 != 0,
        flags & 0x40 != 0,
        flags & 0x80 != 0,
        flags & 0x800 != 0,
    );
    use Condition::*;
    match c {
        O => ("OF", overflow),
        No => ("!OF", !overflow),
        B => ("CF", carry),
        Nb => ("!CF", !carry),
        E => ("ZF", zero),
        Ne => ("!ZF", !zero),
        Be => ("CF || ZF", carry || zero),
        A => ("!CF && !ZF", !carry && !zero),
        S => ("SF", sign),
        Ns => ("!SF", !sign),
        P => ("PF", parity),
        Np => ("!PF", !parity),
        L => ("SF != OF", sign != overflow),
        Ge => ("SF == OF", sign == overflow),
        Le => ("ZF || SF != OF", zero || sign != overflow),
        G => ("!ZF && SF == OF", !zero && sign == overflow),
        Cxz => ("CX == 0", cx == 0),
    }
}

fn decode(code: &[u8], loc: CodeLocation, flags: u16, cx: u16) -> Result<Value> {
    let decoded = V30Mz::decode_one(code, &loc)?;
    let instruction = decoded.instruction();
    ensure!(
        decoded.source().as_slice() == code
            && V30Mz::encode_one(instruction, &loc)?.as_slice() == code,
        "V30MZ encoding extent or round-trip differs"
    );
    // IF clear is conclusive. IF set alone does not establish absence of a native interrupt shadow.
    let mode = if flags & 0x200 == 0 {
        InterruptState::Disabled
    } else {
        InterruptState::Unknown
    };
    let sem = V30Mz::semantics(instruction, &AnalysisPoint::new(loc, mode))?;
    let coord = |p: AnalysisPoint| json!({"cs":p.location.seg,"ip":p.location.off,"physical":((u32::from(p.location.seg)<<4)+u32::from(p.location.off))&0xfffff});
    let target = match &sem.control_flow.action {
        ControlAction::Transfer {
            target: ControlTarget::Direct(p),
        }
        | ControlAction::LinkedTransfer {
            target: ControlTarget::Direct(p),
            ..
        } => Some(coord(*p)),
        _ => None,
    };
    let mut inner = instruction.as_v_series();
    while let VSeriesInstruction::SegmentOverride { instruction, .. }
    | VSeriesInstruction::BusLock(instruction) = inner
    {
        inner = instruction;
    }
    let branch = match inner {
        VSeriesInstruction::Jcc { cond, .. } => {
            let (predicate, taken) = condition(*cond, flags, cx);
            Some(json!({"condition":format!("{cond:?}"),"predicate":predicate,"taken":taken}))
        }
        VSeriesInstruction::Loop {
            condition: cond, ..
        } => {
            let dec = cx.wrapping_sub(1);
            let (predicate, taken) = match cond {
                LoopCondition::Always => ("CX_after != 0", dec != 0),
                LoopCondition::Equal => ("CX_after != 0 && ZF", dec != 0 && flags & 0x40 != 0),
                LoopCondition::NotEqual => ("CX_after != 0 && !ZF", dec != 0 && flags & 0x40 == 0),
            };
            Some(
                json!({"condition":format!("Loop{cond:?}"),"predicate":predicate,"decremented_cx":dec,"taken":taken}),
            )
        }
        _ => None,
    };
    let accesses=sem.location_accesses.iter().map(|a|json!({"location":format!("{:?}",a.location),"kind":format!("{:?}",a.kind),"occurrence":format!("{:?}",a.occurrence)})).collect::<Vec<_>>();
    Ok(
        json!({"profile":V30Mz::PROFILE_ID,"instruction":format!("{inner:?}"),"encoded_hex":hex::encode(code),"byte_len":code.len(),"interrupt_state":format!("{mode:?}"),"form":format!("{:?}",instruction.form()),"action":format!("{:?}",sem.control_flow.action),"direct_target":target,"fallthrough":sem.control_flow.fallthrough.map(coord),"branch":branch,"static_accesses":accesses}),
    )
}

pub fn lookup(
    bundle: &Path,
    digest: &str,
    media: &Path,
    address: u64,
    ordinal: u64,
) -> Result<Value> {
    let reg = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &reg)?;
    ensure!(
        address <= 0xfffff
            && checked.manifest.runtime.system == "wswan"
            && checked.manifest.runtime.adapter_id == "mednafen"
            && checked
                .manifest
                .request
                .event_classes
                .iter()
                .any(|c| c.id == CLASS),
        "expected a WonderSwan instruction-stream archive and 20-bit address"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(media, 64 << 20)?;
    let sha = hex::encode(Sha256::digest(&image));
    ensure!(
        checked.manifest.runtime.content.sha256.as_ref() == Some(&sha)
            && checked.manifest.runtime.content.bytes == image.len() as u64,
        "raw WonderSwan cartridge differs from managed media"
    );
    let mut selected = None;
    let mut successor = None;
    let verified = verify_checked_window_observing(checked, digest, &reg, None, |e| {
        let n = number(e, "ordinal")?;
        if Some(n) == ordinal.checked_add(1) {
            successor = Some(
                json!({"ordinal":n,"pc":number(e,"pc")?,"cs":number(e,"cs")?,"ip":number(e,"ip")?,"flags":number(e,"flags")?,"ax":number(e,"ax")?,"tick":e.clock.tick}),
            );
        }
        if n != ordinal {
            return Ok(());
        }
        ensure!(
            number(e, "pc")? == address,
            "WonderSwan ordinal has different bus PC"
        );
        let opcode = u8::try_from(number(e, "opcode")?)?;
        let file = (number(e, "source_kind")? == 1).then_some(number(e, "file_offset")?);
        if let Some(off) = file {
            ensure!(
                image.get(off as usize) == Some(&opcode),
                "WonderSwan opcode differs from cartridge"
            );
        }
        let mut bytes = vec![opcode];
        let mut words = vec![];
        let mut all_rom = file.is_some();
        reads(e, image.len() as u64, |b, _| {
            if let Some(off) = b.file_offset {
                ensure!(
                    image.get(off as usize) == Some(&b.returned),
                    "WonderSwan operand differs from cartridge"
                );
            } else {
                all_rom = false;
            }
            bytes.push(b.returned);
            words.push(b);
            Ok(())
        })?;
        let loc = CodeLocation {
            seg: number(e, "cs")?.try_into()?,
            off: number(e, "ip")?.try_into()?,
        };
        let flags = number(e, "flags")?.try_into()?;
        let cx = number(e, "cx")?.try_into()?;
        selected = Some(
            json!({"ordinal":n,"pc":address,"cs":loc.seg,"ip":loc.off,"flags":flags,"cx":cx,"tick":e.clock.tick,
            "rep_refetch":e.payload["rep_refetch"],"opcode_file_offset":file,"stream_reads":words,"all_instruction_bytes_match_cartridge":all_rom,
            "typed":decode(&bytes,loc,flags,cx)?}),
        );
        Ok(())
    })?;
    Ok(
        json!({"manifest_sha256":digest,"media_sha256":sha,"instruction_records":verified.receipt.instruction_records,"selected":selected.context("WonderSwan ordinal outside verified recording")?,"observed_successor":successor}),
    )
}

#[cfg(test)]
#[path = "wswan_stream_tests.rs"]
mod tests;
