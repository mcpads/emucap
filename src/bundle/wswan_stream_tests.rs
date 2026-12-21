use super::*;
use serde_json::json;

#[test]
fn condition_uses_guest_flags_and_loop_uses_decremented_count() {
    let loc = CodeLocation {
        seg: 0xf000,
        off: 0xfffc,
    };
    let b = decode(&[0x74, 3], loc, 0x40, 0).unwrap();
    assert_eq!(b["branch"]["taken"], true);
    assert_eq!(b["direct_target"]["ip"], 1);
    assert_eq!(
        decode(&[0xe2, 0xfe], loc, 0, 1).unwrap()["branch"]["taken"],
        false
    );
    assert_eq!(
        decode(&[0xe3, 0xfe], loc, 0, 0).unwrap()["branch"]["taken"],
        true
    );
    assert!(decode(&[0x0f, 0x20], loc, 0, 0).is_err());
    assert!(decode(&[0xc7, 0x06, 0x00, 0x04, 0x34], loc, 0, 0).is_err());
}

fn row(raw: &[u8]) -> EventEnvelope {
    serde_json::from_value(json!({"sequence":1,"class":CLASS,"contract_sha256":"0".repeat(64),"clock":{"domain":"wswan.cpu_cycle","tick":4},"frame":1,
        "payload":{"cs":0xf000,"ip":0xfffe,"bank0":0,"bank1":0,"bank2":0,"bank3":0,"stream_le":hex::encode(raw)}})).unwrap()
}
fn byte(lane: u8, addr: u32, selector: u8) -> Vec<u8> {
    let mut buffer = vec![lane];
    buffer.extend_from_slice(&4u64.to_le_bytes());
    buffer.extend_from_slice(&addr.to_le_bytes());
    buffer.extend_from_slice(&[0; 7]);
    buffer.push(selector);
    buffer
}
#[test]
fn word_fetch_crosses_physical_end_while_two_byte_fetches_wrap_ip() {
    let valid = |raw: &[u8]| reads(&row(raw), 65536, |_, _| Ok(())).is_ok();
    let mut pair = byte(1, 0xfffff, 15);
    assert!(!valid(&pair));
    pair.extend(byte(2, 0, 0));
    assert!(valid(&pair));
    pair[21 + 9..21 + 13].copy_from_slice(&0xf0000u32.to_le_bytes());
    assert!(!valid(&pair));
    let mut individual = byte(0, 0xfffff, 15);
    individual.extend(byte(0, 0xf0000, 15));
    assert!(valid(&individual));
}

#[test]
fn all_short_jump_encodings_read_the_selected_v30_status_bits() {
    let loc = CodeLocation {
        seg: 0x4000,
        off: 0xffff,
    };
    for mask in 0..32u16 {
        let [cf, pf, zf, sf, of] = [0, 1, 2, 3, 4].map(|n| mask & (1 << n) != 0);
        let flags = [0, 2, 6, 7, 11]
            .into_iter()
            .enumerate()
            .fold(0, |value, (index, bit)| {
                value | (((mask >> index) & 1) << bit)
            });
        let unsigned_above = !cf && !zf;
        let signed_less = sf ^ of;
        let positive_sense = [
            of,
            cf,
            zf,
            !unsigned_above,
            sf,
            pf,
            signed_less,
            zf || signed_less,
        ];
        for opcode in 0x70..=0x7fu8 {
            let predicate = positive_sense[usize::from((opcode & 15) >> 1)] ^ (opcode & 1 != 0);
            let result = decode(&[opcode, 2], loc, flags, 0).unwrap();
            assert_eq!(
                result["branch"]["taken"], predicate,
                "opcode={opcode:x} flags={flags:x}"
            );
            assert_eq!(result["direct_target"]["ip"], 3);
        }
    }
}
