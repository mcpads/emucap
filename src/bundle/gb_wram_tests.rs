use super::*;

fn row(seq: u64, frontier: u64, bus: u16, offset: u16, kind: u8, value: u8) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes[..8].copy_from_slice(&seq.to_le_bytes());
    bytes[8..16].copy_from_slice(&frontier.to_le_bytes());
    bytes[24..26].copy_from_slice(&bus.to_le_bytes());
    bytes[26..28].copy_from_slice(&bus.to_le_bytes());
    bytes[28..30].copy_from_slice(&offset.to_le_bytes());
    bytes[30] = kind;
    bytes[31] = value;
    bytes
}

#[test]
fn cgb_bank_and_echo_are_physical_coordinates() {
    assert!(mapped(0xd123, 0x2123, 1) && mapped(0xf123, 0x2123, 1));
    assert!(!mapped(0xf123, 0x2123, 0));
    assert!(!mapped(0xe123, 0x2123, 1));
    assert!(!mapped(0xfe00, 0x2e00, 1));
}

#[test]
fn preceding_window_writer_needs_an_observed_dispatch_for_attribution() {
    let mut l = Ledger {
        cpu: 9,
        ..Ledger::default()
    };
    l.row(&row(9, 9, 0xe101, 0x101, 1, 0xc9), 0xc101).unwrap();
    l.row(&row(10, 9, 0xc101, 0x101, 0, 0xc9), 0xc101).unwrap();
    assert_eq!(l.known, 1);
    assert!(l.matches[0]["last_write"]["dispatch"].is_null());
    assert!(l.row(&row(11, 10, 0xc101, 0x101, 0, 0x0), 0xc101).is_err());
}
