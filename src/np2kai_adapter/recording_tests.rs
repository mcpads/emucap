use super::*;

fn write_word(row: &mut [u8; STRIDE], index: usize, value: u32) {
    row[16 + 4 * index..20 + 4 * index].copy_from_slice(&value.to_le_bytes());
}

fn row() -> [u8; STRIDE] {
    let mut row = [0; STRIDE];
    row[..8].copy_from_slice(&15_u64.to_le_bytes());
    row[8..16].copy_from_slice(&86_u64.to_le_bytes());
    write_word(&mut row, 0, 0xff00);
    write_word(&mut row, 21, 0xa0000);
    write_word(&mut row, 1, 0xaff00);
    for i in 27..31 {
        write_word(&mut row, i, 16);
    }
    write_word(&mut row, 34, 2);
    write_word(&mut row, 36, u32::MAX);
    write_word(&mut row, 39, 1);
    row[176] = 0x75;
    row
}

#[test]
fn not_taken_jump_retains_unfetched_displacement() {
    let (tick, decoded) = decode(&row(), 2, 15).unwrap();
    assert_eq!(tick, 86);
    assert_eq!(decoded["ordinal"], 15);
    assert_eq!(decoded["exception_vector"], u32::MAX);
    assert_eq!(decoded["instruction_bytes"], "7500");
    assert_eq!(decoded["fetched_mask"], 1);
    assert_eq!(decoded["pc"], 0xaff00);
}

#[test]
fn malformed_or_wrong_ordinal_dispatch_has_no_record() {
    assert!(decode(&row(), 2, 14).is_err());
    for (index, value) in [
        (34, 0),
        (34, 25),
        (39, 5),
        (39, 2),
        (1, 99),
        (32, 0xff),
        (28, 8),
        (35, 4),
    ] {
        let mut damaged = row();
        write_word(&mut damaged, index, value);
        assert!(decode(&damaged, 2, 15).is_err());
    }
    let mut peeked = row();
    peeked[177] = 0xff;
    assert!(decode(&peeked, 2, 15).is_err());
}

#[test]
fn fence_requires_native_frame_identity_and_epoch() {
    let p = fence(&[4, 2, 0, 750], 4).unwrap();
    assert_eq!((p.ordinal, p.tick), (0, 750));
    assert!(fence(&[4, 2, 0, 750], 3).is_err());
    assert!(fence(&[4, 0, 0, 750], 4).is_err());
}
