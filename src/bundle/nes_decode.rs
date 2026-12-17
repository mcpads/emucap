//! Decode a selected verified cartridge opcode in a native RP2A03 opcode-read interval.
use super::mesen_cartridge;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;
use typed_isa_core::{ControlAction, ControlBoundary, ControlTarget, StaticSemantics};

pub fn verify(
    dir: &Path,
    digest: &str,
    rom: &Path,
    ordinal: u64,
    finish: Option<(&Path, &str)>,
) -> Result<Value> {
    let mut selected = None;
    let mut successor = None;
    let mut operands = Vec::new();
    let mut non_prg_opcodes = 0u64;
    let mut single = 0;
    let mut multiple = 0;
    let receipt = mesen_cartridge::visit(dir, digest, rom, 0, false, true, |row| {
        if row.operand {
            if row.ordinal == ordinal && selected.is_some() {
                ensure!(operands.len() < 2, "excess RP2A03 operand bus reads");
                operands.push(row);
            }
            return Ok(());
        }
        if row.file_offset.is_none() {
            non_prg_opcodes += 1;
        }
        if row.file_offset.is_some() {
            if rp2a03::OPCODE_TABLE[row.opcode as usize].encoded_len() == 1 {
                single += 1u64;
            } else {
                multiple += 1u64;
            }
        }
        if row.ordinal == ordinal {
            selected = Some(row);
        } else if Some(row.ordinal) == ordinal.checked_add(1) {
            successor = Some(row);
        }
        Ok(())
    })?;
    let row = selected.context("selected native opcode ordinal outside NES cartridge window")?;
    ensure!(
        row.file_offset.is_some(),
        "selected NES opcode was not serviced from PRG ROM"
    );
    let length = rp2a03::OPCODE_TABLE[row.opcode as usize].encoded_len();
    let program = row.program_read_ordinal.is_some();
    ensure!(
        program || length == 1,
        "selected NES opcode needs {length} bytes; archive services only the opcode"
    );
    let mut continuation = None;
    if let Some((path, sha)) = finish {
        ensure!(
            program && successor.is_none() && operands.len() + 1 < length,
            "continuation requires an incomplete final RP2A03 opcode"
        );
        let mut leading = Vec::new();
        let mut following = None;
        let next = mesen_cartridge::visit(path, sha, rom, 0, false, true, |read| {
            if following.is_none() {
                if read.operand {
                    ensure!(leading.len() < 2, "too many leading RP2A03 operand reads");
                    leading.push(read);
                } else {
                    following = Some(read);
                }
            }
            Ok(())
        })?;
        ensure!(
            next["join_identity"] == receipt["join_identity"]
                && next["capture_id"] != receipt["capture_id"]
                && next["scope"]["origin"] == "next_frame_boundary"
                && next["scope"]["start"] == receipt["scope"]["end"]
                && next["opening"] == receipt["closing"],
            "continuation does not share the native NES field seam"
        );
        let next_opcode =
            following.context("missing next opcode after continued RP2A03 encoding")?;
        ensure!(
            Some(next_opcode.ordinal) == ordinal.checked_add(1)
                && leading.iter().all(|r| r.ordinal == ordinal),
            "continued RP2A03 reads differ from the selected opcode owner"
        );
        continuation = Some(
            json!({"manifest_sha256":sha,"seam":next["opening"],"leading_operand_reads":leading.len()}),
        );
        operands.extend(leading);
        successor = Some(next_opcode);
    }
    let mut encoding = vec![row.opcode];
    for operand in &operands {
        ensure!(
            operand.pc == row.pc.wrapping_add(encoding.len() as u16)
                && operand.file_offset.is_some(),
            "RP2A03 operand differs from its owner's instruction address or PRG source"
        );
        encoding.push(operand.opcode);
    }
    ensure!(
        encoding.len() == length,
        "incomplete serviced RP2A03 encoding at selected opcode"
    );
    let instruction = rp2a03::decode_bytes(&encoding)?;
    ensure!(
        rp2a03::encode_bytes(&instruction)? == encoding,
        "RP2A03 instruction encoding differs"
    );
    let flow = rp2a03::Rp2A03::semantics(&instruction, &row.pc)
        .unwrap()
        .control_flow;
    let mut direct = None;
    let mut link = None;
    let mut target_rule = |target| match target {
        ControlTarget::Direct(pc) => {
            direct = Some(pc);
            None
        }
        ControlTarget::Indirect(rule) => Some(format!("{rule:?}")),
    };
    let (action, rule, resume) = match flow.action {
        ControlAction::Transfer { target } => ("transfer", target_rule(target), None),
        ControlAction::LinkedTransfer {
            target,
            return_site,
        } => {
            link = Some(return_site);
            ("linked_transfer", target_rule(target), None)
        }
        ControlAction::Continue => ("continue", None, None),
        ControlAction::Return { target } => ("return", Some(format!("{target:?}")), None),
        ControlAction::ExceptionReturn { target } => {
            ("exception_return", Some(format!("{target:?}")), None)
        }
        ControlAction::Boundary(ControlBoundary::Trap { target, resume, .. }) => {
            ("trap", target.map(|t| format!("{t:?}")), resume)
        }
        ControlAction::Boundary(ControlBoundary::Stop { .. }) => ("stop", None, None),
        _ => anyhow::bail!("unexpected control action for single-byte RP2A03 instruction"),
    };
    Ok(
        json!({"manifest_sha256":digest,"image_sha256":receipt["image_sha256"],"mapper":receipt["mapper"],
        "opening":receipt["opening"],"closing":receipt["closing"],"single_byte_prg_fetches":single,
        "multi_byte_prg_fetches":multiple,"non_cartridge_fetches":non_prg_opcodes,"encoding":encoding,"serviced_operands":operands,
        "selected":row,"instruction":rp2a03::format_instruction(instruction,row.pc),
        "documented_opcode":rp2a03::opcode_is_documented(row.opcode),
        "static_control":{"action":action,"fallthrough_pc":flow.fallthrough,"direct_target_pc":direct,"return_site_pc":link,"target_rule":rule,"trap_resume_pc":resume},
        "observed_next_opcode_fetch":successor,"continuation":continuation}),
    )
}
