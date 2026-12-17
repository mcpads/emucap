use super::verify;

fn put32(row: &mut [u8], n: usize, v: u32) {
    row[n..n + 4].copy_from_slice(&v.to_le_bytes());
}

fn specimen() -> Vec<u8> {
    let mut data = b"NP2RST01".to_vec();
    let before = [0u64, 3, 0, 0];
    let after = [1, 4, 3, 5, 3];
    let edge = [
        0, 2, 3, 11, 4, 0, 0xf000, 0xffff0000, 0xfff0, 1, 0x1234, 11, 0xf0, 42,
    ];
    for v in before.into_iter().chain(after).chain([1]).chain(edge) {
        data.extend(v.to_le_bytes());
    }
    for (i, base) in [0xf0000, 0, 0xffff0000].into_iter().enumerate() {
        let mut row = [0; 200];
        for field in 27..31 {
            put32(&mut row, 16 + field * 4, 16);
        }
        row[..8].copy_from_slice(&(i as u64).to_le_bytes());
        if i == 1 {
            row[8] = 10;
            put32(&mut row, 16, 0x1234);
            put32(&mut row, 20, 0x1234);
            put32(&mut row, 44, 42);
            put32(&mut row, 152, 2);
            put32(&mut row, 172, 3);
            row[176..178].copy_from_slice(&[0xe6, 0xf0]);
        } else {
            put32(&mut row, 76, 0xf000);
            put32(&mut row, 100, base);
            put32(&mut row, 16, 0xfff0);
            put32(&mut row, 20, base + 0xfff0);
            put32(&mut row, 172, 31);
            put32(&mut row, 152, 5);
            row[176..181].copy_from_slice(&[0xea, 0, 0, 0x80, 0xfd]);
        }
        data.extend(row);
    }
    data
}

#[test]
fn actual_reset_requires_port_owner_and_fetched_target() {
    let original = specimen();
    assert_eq!(verify(original.as_slice(), 1).unwrap().instructions, 3);
    let edge = 8 + 80;
    let rows = edge + 112;
    for bad in [
        edge + 8,
        edge + 32,
        edge + 72,
        edge + 80,
        edge + 96,
        edge + 104,
        rows + 200 + 44,
        rows + 200 + 177,
        rows + 400 + 20,
        rows + 400 + 100,
        rows + 400 + 8,
        rows + 400 + 176,
        rows + 172,
        rows + 152,
    ] {
        let mut false_stream = original.clone();
        false_stream[bad] ^= 1;
        assert!(verify(false_stream.as_slice(), 1).is_err(), "offset {bad}");
    }
    let mut omitted = original.clone();
    omitted[80] = 0;
    omitted.drain(edge..rows);
    assert!(verify(omitted.as_slice(), 1).is_err());
    assert!(verify(&original[..original.len() - 1], 1).is_err());
    assert!(verify(original.as_slice(), 2).is_err());
}
