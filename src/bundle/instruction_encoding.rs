//! Per-ISA encoding checks for individual archived dispatches.
use super::{number, EventEnvelope};
use anyhow::{ensure, Context, Result};

pub(super) fn validate_dispatch(event: &EventEnvelope, neo_cd: bool) -> Result<()> {
    if matches!(
        event.class.as_str(),
        "pc98_np2kai_ia32_instruction" | "pc98_mame_i386sx_instruction"
    ) {
        validate_ia32_encoding(event)?;
    }
    crate::bundle::msx_fetch::validate_coordinates(event)?;
    if event.class == "ngp_z80_instruction" {
        ensure!(number(event, "im")? <= 2, "invalid NGP Z80 interrupt mode");
    }
    if matches!(
        event.class.as_str(),
        crate::bundle::neogeo_m68k_dispatch::WORDS | crate::bundle::neogeo_m68k_dispatch::BRANCH
    ) {
        crate::bundle::neogeo_m68k_dispatch::validate_word(event)?;
    }
    if event.class == "neogeo_z80_instruction" {
        crate::bundle::neogeo_sound_state::validate(event, neo_cd)?;
    }
    if event.class == "md_z80_instruction" {
        ensure!(
            number(event, "im")? <= 2 && number(event, "bank")? & 0x7fff == 0,
            "invalid MD sound Z80 IM or bank base"
        );
    }
    if event.class == "psp_allegrex_instruction" {
        validate_allegrex_registers(event)?;
    }
    Ok(())
}

pub(super) fn validate_allegrex_registers(row: &EventEnvelope) -> Result<()> {
    let gpr = row.payload["gpr_le"]
        .as_str()
        .context("missing PSP GPR bank")?;
    let slot = row.payload["delay_slot"]
        .as_bool()
        .context("missing PSP delay-slot flag")?;
    let fpcond = row.payload["fpcond"]
        .as_bool()
        .context("missing PSP FP condition")?;
    ensure!(
        gpr.starts_with("00000000")
            && (slot || number(row, "next_pc")? == 0)
            && fpcond == (number(row, "fcr31")? & (1 << 23) != 0),
        "Allegrex zero register, delayed target or floating-point condition is inconsistent"
    );
    Ok(())
}

/// Sparse bits represent decoder operands that NP2kai advances past without fetching.
pub(super) fn validate_ia32_encoding(event: &EventEnvelope) -> Result<()> {
    let count = number(event, "byte_count")?;
    let mask = number(event, "fetched_mask")?;
    let bytes = event.payload["instruction_bytes"]
        .as_str()
        .context("missing IA32 byte string")?;
    ensure!(
        (1..=24).contains(&count)
            && bytes.len() as u64 == count * 2
            && mask & 1 == 1
            && mask >> count == 0,
        "IA32 decoder byte span and fetched mask disagree"
    );
    ensure!(
        bytes
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .all(|(i, byte)| mask & (1 << i) != 0 || byte == b"00"),
        "IA32 unfetched byte has a value"
    );
    ensure!(
        number(event, "pc")?
            == (number(event, "cs_base")? as u32).wrapping_add(number(event, "eip")? as u32) as u64,
        "IA32 linear PC differs from CS base plus EIP"
    );
    for key in [
        "operand_width",
        "address_width",
        "default_operand_width",
        "default_address_width",
    ] {
        ensure!(
            matches!(number(event, key)?, 16 | 32),
            "invalid IA32 decode width"
        );
    }
    let rep = number(event, "rep_prefix")?;
    let outcome = number(event, "outcome")?;
    let vector = number(event, "exception_vector")?;
    ensure!(
        matches!(rep, 0 | 0xf2 | 0xf3)
            && number(event, "prefix_count")? <= count
            && (rep != 0
                || (outcome != 1
                    && number(event, "rep_resume")? == 0
                    && number(event, "rep_iterations")? == 0)),
        "invalid IA32 REP or prefix evidence"
    );
    ensure!(
        if outcome == 2 {
            vector <= 255
        } else {
            vector == u32::MAX as u64
        },
        "IA32 exception vector and decode outcome disagree"
    );
    Ok(())
}
