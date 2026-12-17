use super::*;
use sha2::{Digest, Sha256};

fn sample(s: Schema, rows: u16, tail: &[u8]) -> Vec<u8> {
    let mut d = Vec::from(*b"EIB1");
    d.extend((s.cells() as u16).to_le_bytes());
    d.extend(rows.to_le_bytes());
    d.extend(100u64.to_le_bytes());
    d.extend(20u64.to_le_bytes());
    d.resize(24 + 4 * s.cells(), 0);
    if matches!(s, Schema::Dolphin) {
        d[28] = 1;
    }
    if matches!(s, Schema::Vu0 | Schema::Vu1) {
        d[24 + 6 * 4] = 1;
        d[24 + 21 * 4..24 + 22 * 4].copy_from_slice(&0x3f800000u32.to_le_bytes());
    }
    if matches!(s, Schema::Xbox) {
        for (index, value) in [(6, 1), (7, 0x90), (11, 32), (12, 32), (13, 32), (144, 1)] {
            d[24 + 4 * index] = value;
        }
    }
    d.extend(tail);
    d
}

#[test]
fn rejects_noncanonical_or_unbounded_changes() {
    for tail in [
        vec![128, 0, 0],
        vec![0, 1, 0, 0],
        vec![0, 1, 72, 1],
        vec![0, 73],
        vec![0, 0, 1],
        vec![255; 12],
        vec![0, 1, 0, 255],
        vec![0, 1, 0, 128, 128, 128, 128, 16],
    ] {
        assert!(
            decode(
                Schema::Sh4,
                &sample(Schema::Sh4, 2, &tail),
                |_, _, _, _| Ok(())
            )
            .is_err(),
            "{tail:?}"
        );
    }
    let mut valid = sample(Schema::Sh4, 2, &[0, 0]);
    assert!(decode(Schema::Sh4, &valid, |_, _, _, _| Ok(())).is_ok());
    valid[8..16].fill(255);
    assert!(header(Schema::Sh4, &valid).is_err());
    valid[8..16].fill(0);
    valid[16..24].fill(255);
    let delta = 24 + 4 * 72;
    valid[delta] = 1;
    assert!(decode(Schema::Sh4, &valid, |_, _, _, _| Ok(())).is_err());
    for (schema, ix, value) in [
        (Schema::Dolphin, 203, 3),
        (Schema::Dolphin, 3, 2),
        (Schema::Sh4, 2, 3),
        (Schema::EmotionEngine, 285, 1),
        (Schema::Iop, 2, 2),
        (Schema::Iop, 3, 1),
        (Schema::Vu1, 191, 3),
        (Schema::Vu1, 193, 1),
        (Schema::Vu1, 195, 2),
        (Schema::Vu0, 3, 1),
        (Schema::Vu0, 6, 0),
        (Schema::Vu0, 189, 2),
        (Schema::Vu0, 146, 1),
        (Schema::Vu0, 172, 8),
        (Schema::R4300, 1, 3),
        (Schema::R4300, 3, 2),
        (Schema::R4300, 4, 1),
        (Schema::R4300, 105, 1),
        (Schema::R4300, 170, 2),
        (Schema::Xbox, 6, 16),
        (Schema::Xbox, 8, 1),
        (Schema::Xbox, 11, 64),
        (Schema::Xbox, 1, 1),
        (Schema::Xbox, 4, 1),
        (Schema::Xbox, 144, 0),
    ] {
        let mut d = sample(schema, 1, &[]);
        assert!(decode(schema, &d, |_, _, _, _| Ok(())).is_ok());
        d[24 + ix * 4] = value;
        assert!(decode(schema, &d, |_, _, _, _| Ok(())).is_err());
    }
}

// Run with the native fixture script. An independent state machine checks every cell.
#[test]
#[ignore = "run _tests/native/instruction-block.sh with a C++17 compiler"]
fn decode_native_fixture() {
    use std::io::{BufReader, Read};
    let mut reader =
        BufReader::new(std::fs::File::open(std::env::var("EIB_FIXTURE").unwrap()).unwrap());
    let mut hash = Sha256::new();
    let mut count = 0u64;
    let mut tick = 100u64;
    let mut expected = [0u32; 237];
    let start = std::time::Instant::now();
    loop {
        let mut size = [0; 4];
        if reader.read(&mut size[..1]).unwrap() == 0 {
            break;
        }
        reader.read_exact(&mut size[1..]).unwrap();
        let length = u32::from_le_bytes(size) as usize;
        assert!(length <= MAX_BYTES);
        let mut d = vec![0; length];
        reader.read_exact(&mut d).unwrap();
        decode(Schema::Dolphin, &d, |ord, t, pc, state| {
            let i = count;
            tick += i % 5;
            expected[0] = 0x1000 + 4 * (i % 97) as u32;
            expected[2] = expected[0];
            expected[1] = 0xaabb0011 ^ (i % 13) as u32;
            expected[12 + (i % 32) as usize] = (i as u32).wrapping_mul(2654435761);
            assert_eq!((ord, t, pc), (500 + i, tick, expected[0]));
            for (cell, word) in state.as_chunks::<4>().0.iter().zip(&expected) {
                assert_eq!(*cell, word.to_le_bytes());
            }
            hash.update(t.to_le_bytes());
            hash.update(state);
            count += 1;
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(
        count,
        std::env::var("EIB_ROWS").unwrap().parse::<u64>().unwrap()
    );
    println!(
        "{} rows in {:.3}s; stream={}",
        count,
        start.elapsed().as_secs_f64(),
        hex::encode(hash.finalize())
    );
}
