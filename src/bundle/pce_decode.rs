//! Typed HuC6280 decode from CPU-serviced instruction bytes.
use super::{
    event::EventEnvelope,
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use typed_isa_core::{ControlAction, ControlTarget, StaticSemantics};

pub(super) const CLASS: &str = "pce_hucard_program_instruction";
pub(super) const FENCE: &str = "pce_hucard_program_fence";

#[derive(Serialize)]
pub(super) struct Read {
    pub(super) tick: u64,
    logical: u16,
    physical: u32,
    returned: u8,
    source_kind: u8,
    file_offset: u32,
    raw_byte: u8,
}
pub(super) fn operands(e: &EventEnvelope, image_bytes: u64) -> Result<(Vec<u8>, Vec<Read>)> {
    let s = e.payload["program_le"]
        .as_str()
        .context("missing HuCard program read list")?;
    ensure!(
        (2..=254).contains(&s.len()),
        "invalid HuCard program list size"
    );
    let wire = hex::decode(s)?;
    let count = wire[0] as usize;
    ensure!(
        count <= 6 && wire.len() == 1 + 21 * count,
        "invalid HuCard native program read count"
    );
    let pc = u16::try_from(number(e, "pc")?)?;
    let mut last = e.clock.tick;
    let mut reads = Vec::with_capacity(count);
    for (i, b) in wire[1..].as_chunks::<21>().0.iter().enumerate() {
        let r = Read {
            tick: u64::from_le_bytes(b[..8].try_into()?),
            physical: u32::from_le_bytes(b[8..12].try_into()?),
            logical: u16::from_le_bytes(b[12..14].try_into()?),
            returned: b[14],
            source_kind: b[15],
            file_offset: u32::from_le_bytes(b[16..20].try_into()?),
            raw_byte: b[20],
        };
        let bank = u8::try_from(number(e, &format!("mpr{}", r.logical >> 13))?)?;
        ensure!(
            r.tick >= last
                && r.logical == pc.wrapping_add(i as u16 + 1)
                && r.physical == (u32::from(bank) << 13 | u32::from(r.logical & 0x1fff)),
            "HuCard operand clock, logical address or MPR differs"
        );
        ensure!(
            match r.source_kind {
                0 => r.file_offset == 0 && r.raw_byte == 0,
                1 | 2 =>
                    u64::from(r.file_offset) < image_bytes
                        && r.returned
                            == if r.source_kind == 1 {
                                r.raw_byte
                            } else {
                                r.raw_byte.reverse_bits()
                            },
                _ => false,
            },
            "invalid HuCard operand source or byte transform"
        );
        last = r.tick;
        reads.push(r);
    }
    Ok((wire, reads))
}
fn branch(op: u8, p: u8) -> Option<Value> {
    let mask = match op {
        0x10 | 0x30 => 0x80,
        0x50 | 0x70 => 0x40,
        0x90 | 0xb0 => 1,
        0xd0 | 0xf0 => 2,
        _ => return None,
    };
    let expected_set = op & 0x20 != 0;
    Some(
        json!({"status_mask":mask,"expected_set":expected_set,"taken":(p & mask != 0)==expected_set}),
    )
}
fn placed(pc: u16, p: u8, bytes: &[u8], successor: Option<u16>) -> Result<Value> {
    let predicate = branch(bytes[0], p);
    let taken = predicate.as_ref().and_then(|c| c["taken"].as_bool());
    if taken == Some(false) {
        ensure!(
            bytes.len() == 1,
            "untaken HuC6280 flag branch unexpectedly read its displacement"
        );
        let next = pc.wrapping_add(2);
        return Ok(
            json!({"decode_status":"incomplete_unserviced_displacement","condition_taken":false,"predicate":predicate,"fallthrough_pc":next,"successor_matches_fallthrough":successor.map(|s| s==next)}),
        );
    }
    let i = huc6280::decode_bytes(bytes)?;
    ensure!(
        huc6280::encode_bytes(&i)? == bytes,
        "serviced HuC6280 instruction does not round trip"
    );
    let at = huc6280::AnalysisPoint::new(
        pc,
        if p & 0x20 != 0 {
            huc6280::TState::Set
        } else {
            huc6280::TState::Clear
        },
    );
    let flow = huc6280::HuC6280::semantics(&i, &at)?.control_flow;
    let direct = match &flow.action {
        ControlAction::Transfer {
            target: ControlTarget::Direct(t),
        }
        | ControlAction::LinkedTransfer {
            target: ControlTarget::Direct(t),
            ..
        } => Some(t.location),
        _ => None,
    };
    let return_site = match flow.action {
        ControlAction::LinkedTransfer { return_site, .. } => Some(return_site.location),
        _ => None,
    };
    let fallthrough = flow.fallthrough.map(|t| t.location);
    Ok(
        json!({"decode_status":"complete","instruction":huc6280::format_instruction(i,pc),"control_action":format!("{:?}",flow.action),"condition_taken":taken,"predicate":predicate,"direct_target_pc":direct,"return_site_pc":return_site,"fallthrough_pc":fallthrough,"observed_successor_matches_direct_target":direct.zip(successor).map(|(t,s)|t==s)}),
    )
}
pub fn verify(bundle: &Path, digest: &str, media: &Path, ordinal: u64) -> Result<Value> {
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    let ids = &m.request.event_classes;
    ensure!(
        m.runtime.system == "pce"
            && m.runtime.adapter_id == "mednafen"
            && ids.len() == 4
            && [CLASS, FENCE, "frame_boundary", "frame_completed"]
                .iter()
                .all(|id| ids.iter().any(|i| i.id == *id)),
        "expected four-class native HuCard program read archive"
    );
    let image = path_safety::read_bounded_regular_file_no_follow(media, 128 << 20)?;
    let sha = hex::encode(Sha256::digest(&image));
    ensure!(
        m.runtime.content.bytes == image.len() as u64
            && m.runtime.content.sha256.as_deref() == Some(&sha),
        "raw HuCard differs from managed primary"
    );
    let mut chosen = None;
    let mut successor = None;
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let ord = number(e, "ordinal")?;
        let pc = u16::try_from(number(e, "pc")?)?;
        let (_, reads) = operands(e, image.len() as u64)?;
        if number(e, "source_kind")? != 0 {
            ensure!(
                image
                    .get(usize::try_from(number(e, "file_offset")?)?)
                    .copied()
                    == Some(number(e, "raw_byte")?.try_into()?),
                "HuCard opcode differs from original file"
            );
        }
        for r in &reads {
            ensure!(
                r.source_kind == 0 || image.get(r.file_offset as usize) == Some(&r.raw_byte),
                "HuCard operand differs from original file"
            );
        }
        if ord == ordinal {
            ensure!(
                number(e, "source_kind")? != 0 && reads.iter().all(|r| r.source_kind != 0),
                "selected instruction includes bytes without primary HuCard source"
            );
            let mut bytes = vec![u8::try_from(number(e, "opcode")?)?];
            bytes.extend(reads.iter().map(|r| r.returned));
            chosen = Some((
                pc,
                number(e, "p")? as u8,
                bytes,
                reads,
                number(e, "file_offset")?,
            ));
        } else if ordinal.checked_add(1) == Some(ord) {
            successor = Some(pc);
        }
        Ok(())
    })?
    .receipt;
    let (pc, p, bytes, reads, offset) = chosen.context("selected HuC6280 dispatch absent")?;
    Ok(
        json!({"manifest_sha256":trace.manifest_sha256,"media_sha256":sha,"instruction_records":trace.instruction_records,"ordinal":ordinal,"pc":pc,"p":p,"opcode_file_offset":offset,"serviced_bytes":hex::encode(&bytes),"operand_reads":reads,"observed_next_pc":successor,"projection":placed(pc,p,&bytes,successor)?}),
    )
}

#[cfg(test)]
#[path = "pce_decode_tests.rs"]
mod tests;
