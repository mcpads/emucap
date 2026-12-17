//! Place Allegrex instructions using the three prefix words of the native VFPU bank.
use super::{accesses, control, EventEnvelope, Word};
use allegrex::{
    decode_word, encode_word, Allegrex, AnalysisPoint, DestinationPrefixState, Instruction,
    SourcePrefixState, VfpuOperands, VfpuPrefixState,
};
use anyhow::{ensure, Context, Result};
use typed_isa_core::StaticSemantics;

pub(in crate::bundle) fn allegrex_dispatch(
    pc: u32,
    opcode: u32,
    relation: &'static str,
    e: &EventEnvelope,
) -> Result<Word> {
    let hex_bank = e.payload["vfpu_ctrl_le"]
        .as_str()
        .context("missing Allegrex VFPU control bank")?;
    let mut bank = [0; 64];
    hex::decode_to_slice(hex_bank, &mut bank).context("invalid Allegrex VFPU control bank")?;
    let words =
        std::array::from_fn(|i| u32::from_le_bytes(bank[i * 4..i * 4 + 4].try_into().unwrap()));
    decode(pc, opcode, relation, words)
}

// The low bits of each control register have the operand layout of VPFXS/T/D.
// Use the profile codec for swizzles, constants, write masks and saturation.
fn prefix(base: u32, value: u32, mask: u32) -> Result<VfpuOperands> {
    ensure!(value & !mask == 0, "reserved bits in Allegrex VFPU prefix");
    let Instruction::Vfpu(inst) =
        decode_word(base | value, 0).context("unrepresentable Allegrex VFPU prefix")?
    else {
        anyhow::bail!("expected a VFPU prefix encoding");
    };
    Ok(inst.operands().clone())
}

fn source(base: u32, value: u32) -> Result<SourcePrefixState> {
    if value == 0xe4 {
        return Ok(SourcePrefixState::Inactive);
    }
    let VfpuOperands::SourcePrefix { lanes } = prefix(base, value, 0xfffff)? else {
        anyhow::bail!("expected VFPU source prefix lanes");
    };
    Ok(SourcePrefixState::Known(lanes))
}

fn decode(pc: u32, opcode: u32, relation: &'static str, words: [u32; 3]) -> Result<Word> {
    let instruction = decode_word(opcode, pc).context("Allegrex dispatch outside typed profile")?;
    ensure!(
        encode_word(&instruction, pc)? == opcode,
        "Allegrex typed word differs from dispatch"
    );
    let prefixes = if matches!(instruction, Instruction::Vfpu(_)) {
        let VfpuOperands::DestinationPrefix { lanes } = prefix(0xde00_0000, words[2], 0xfff)?
        else {
            anyhow::bail!("expected VFPU destination prefix lanes");
        };
        VfpuPrefixState {
            source: source(0xdc00_0000, words[0])?,
            target: source(0xdd00_0000, words[1])?,
            destination: if words[2] == 0 {
                DestinationPrefixState::Inactive
            } else {
                DestinationPrefixState::Known(lanes)
            },
        }
    } else {
        // Scalar instructions do not consume vector prefixes.
        VfpuPrefixState::unknown()
    };
    let semantics = Allegrex::semantics(&instruction, &AnalysisPoint::new(pc, prefixes))?;
    Ok(Word {
        profile: allegrex::PROFILE_ID,
        placed_pc: u64::from(pc),
        instruction_bytes: opcode.to_le_bytes(),
        media_relation: relation,
        form: format!("{:?}", instruction.form()),
        instruction: allegrex::format_instruction(&instruction),
        vfpu_prefix_words: Some(words),
        static_accesses: accesses(semantics.location_accesses),
        static_control: control(semantics.control_flow, |p| p.location.into()),
    })
}

#[cfg(test)]
#[path = "mips_decode_allegrex_tests.rs"]
mod tests;
