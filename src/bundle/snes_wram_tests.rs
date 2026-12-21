use super::*;

fn raw(seq: u64, cpu: u64, bus: u32, pc: u32, actor: u8, opcode: u8) -> [u8; 48] {
    let mut row = [0; 48];
    row[0..8].copy_from_slice(&seq.to_le_bytes());
    row[8..16].copy_from_slice(&cpu.to_le_bytes());
    row[32..36].copy_from_slice(&bus.to_le_bytes());
    row[36..40].copy_from_slice(&0x1010u32.to_le_bytes());
    row[40..44].copy_from_slice(&pc.to_le_bytes());
    row[44..48].copy_from_slice(&[actor, 0xea, opcode, 255]);
    row
}
#[test]
fn preceding_dispatch_can_fall_before_an_empty_window_prefix() {
    let mut l = Ledger {
        cpu: 7,
        ..Ledger::default()
    };
    l.row(&raw(7, 7, 0x1010, 0x8000, 1, 0x8d), 0x7e1010)
        .unwrap();
    l.row(&raw(8, 7, 0x7e1010, 0x7e1010, 0, 0xea), 0x7e1010)
        .unwrap();
    assert_eq!(l.matches[0]["last_write"]["dispatch_in_window"], false);
    assert_eq!(l.matches[0]["last_write"]["dispatch_ordinal"], 6);
    assert!(l
        .row(&raw(9, 8, 0x1010, 0x8000, 1, 0x8d), 0x7e1010)
        .is_err());
}
