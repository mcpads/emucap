use super::encode;
use crate::bundle::instruction_block::{decode, Schema, MAX_BYTES};

#[test]
fn all_native_fields_and_ticks_survive_page_encoding() {
    let mut rows = Vec::new();
    let first = 7000;
    for i in 0u64..128 {
        let mut row = [0; 96];
        row[..8].copy_from_slice(&(first + i).to_le_bytes());
        row[8..16].copy_from_slice(&(10 + i / 2).to_le_bytes());
        row[16..20].copy_from_slice(&(0xf000u32 + 2 * i as u32).to_le_bytes());
        row[20..22].copy_from_slice(&(0xab00u16 | i as u16).to_le_bytes());
        row[22..24].copy_from_slice(&0x2000u16.to_le_bytes());
        for j in 0..18 {
            let value = (i as u32).wrapping_mul(0x9e3779b9).rotate_left(j as u32);
            let idx = 24 + 4 * j;
            row[idx..idx + 4].copy_from_slice(&value.to_le_bytes());
        }
        row.copy_within(84..88, 92);
        rows.extend_from_slice(&row);
    }
    let data = encode(&rows, first, 128).unwrap();
    assert!(data.len() <= MAX_BYTES);
    let mut n = 0usize;
    decode(Schema::M68000, &data, |ord, tick, _, state| {
        let row = &rows[n * 96..n * 96 + 96];
        assert_eq!(ord, first + n as u64);
        assert_eq!(tick, 10 + n as u64 / 2);
        assert_eq!(&state[..4], &row[16..20]);
        assert_eq!(&state[4..6], &row[20..22]);
        assert_eq!(&state[8..10], &row[22..24]);
        assert_eq!(&state[12..], &row[24..]);
        n += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(n, 128);
    assert!(encode(&rows[..95], first, 1).is_err());
    rows[96] = 0;
    assert!(encode(&rows, first, 128).is_err());
}
