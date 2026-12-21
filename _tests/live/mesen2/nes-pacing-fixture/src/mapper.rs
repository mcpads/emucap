// Mapper 2 alternates the lower PRG window and executes two opcodes written to RAM.
use rp2a03::{AddressingMode::*, Assembler, Instruction, Mnemonic::*, Operand};
use std::path::Path;

pub fn write(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut fixed = Assembler::new();
    fixed.label("loop");
    for bank in [0, 1] {
        super::byte(&mut fixed, Lda, bank);
        // Store to a fixed byte of 0xff so boards modeling bus conflict preserve the data.
        super::addr(&mut fixed, Sta, 0xff00);
        super::addr(&mut fixed, Jsr, 0x8000);
    }
    // Emit opcodes from the same assembler used to create the ROM code.
    let implied = |mnemonic| -> Result<u8, Box<dyn std::error::Error>> {
        let mut asm = Assembler::new();
        asm.emit(Instruction::new(mnemonic, Implied, Operand::None)?);
        Ok(asm.assemble(0x0200)?.bytes()[0])
    };
    super::byte(&mut fixed, Lda, implied(Rts)?);
    super::addr(&mut fixed, Sta, 0x0201);
    for mnemonic in [Inx, Dex] {
        super::byte(&mut fixed, Lda, implied(mnemonic)?);
        super::addr(&mut fixed, Sta, 0x0200);
        super::addr(&mut fixed, Jsr, 0x0200);
    }
    fixed.emit_label_ref(Jmp, Absolute, "loop");
    let mut rom = vec![0xff; 16 + 4 * 16384];
    rom[..16].fill(0);
    rom[..4].copy_from_slice(b"NES\x1a");
    rom[4] = 4;
    rom[6] = 0x20;
    for (bank, mnemonic) in [Inx, Dex].into_iter().enumerate() {
        let start = 16 + bank * 16384;
        rom[start..start + 2].copy_from_slice(&[implied(mnemonic)?, implied(Rts)?]);
    }
    let base = 16 + 3 * 16384;
    let program = fixed.assemble(0xc000)?;
    rom[base..base + program.bytes().len()].copy_from_slice(program.bytes());
    for offset in [0x3ffa, 0x3ffc, 0x3ffe] {
        rom[base + offset..base + offset + 2].copy_from_slice(&0xc000u16.to_le_bytes());
    }
    std::fs::write(path, rom)?;
    Ok(())
}
