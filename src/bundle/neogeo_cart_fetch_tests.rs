use super::*;
#[test]
fn fixed_program_uses_little_endian_member_words_at_both_ends() {
    let mut program = vec![0; SIZE];
    program[0x80..0x82].copy_from_slice(&[0x71, 0x4e]);
    program[SIZE - 2..].copy_from_slice(&[0x75, 0x4e]);
    for (pc, expected) in [(0x80, 0x4e71), (0xffffe, 0x4e75)] {
        let c = coordinate(pc, &program);
        assert_eq!(c.file_opcode, Some(expected));
        assert_eq!(c.high_byte_member_offset, Some(pc + 1));
        assert_eq!(c.low_byte_member_offset, Some(pc));
    }
    for pc in [0, 0x7e, 0x100000, 0x200000, 0x2ffffe, 0xc00000] {
        let c = coordinate(pc, &program);
        assert!(c.file_opcode.is_none() && c.low_byte_member_offset.is_none());
    }
}
