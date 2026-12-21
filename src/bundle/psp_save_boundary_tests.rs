use super::*;
use serde_json::json;

#[test]
fn first_dispatch_binds_delay_slot_control_and_every_register_bank_to_the_saved_bytes() {
    let mut payload = json!({"ordinal":0,"pc":0x08804010,"opcode":0,"next_pc":0x08803000,"delay_slot":true,"hi":2,"lo":3,
        "llbit":true,"fcr0":0x3351,"fcr31":0x800000,"fpcond":true,
        "gpr_le":hex::encode([0;128]),"fpr_bits_le":hex::encode([1;128]),"vfpu_bits_le":hex::encode([2;512]),"vfpu_ctrl_le":hex::encode([3;64])});
    let mut row = Vec::new();
    for w in [0x08803000u32, 1, 2, 3, 1, 0x3351, 0x800000, 1] {
        row.extend(w.to_le_bytes());
    }
    row.extend([0; 128]);
    row.extend([1; 128]);
    row.extend([2; 512]);
    row.extend([3; 64]);
    let saved = Boundary {
        content_sha256: "ab".repeat(32),
        saved_vblank: 12,
        tick: 987,
        pc: 0x08804010,
        opcode: 0,
        allegrex_registers_sha256: hex::encode(Sha256::digest(row)),
    };
    saved.check_dispatch(CPU, CLOCK, 987, &payload).unwrap();
    for key in [
        "ordinal",
        "pc",
        "opcode",
        "next_pc",
        "delay_slot",
        "hi",
        "lo",
        "llbit",
        "fcr0",
        "fcr31",
        "fpcond",
        "gpr_le",
        "fpr_bits_le",
        "vfpu_bits_le",
        "vfpu_ctrl_le",
    ] {
        let original = payload[key].clone();
        payload[key] = match &original {
            Value::Bool(b) => json!(!b),
            Value::String(s) => json!(format!("ff{}", &s[2..])),
            n => json!(n.as_u64().unwrap() ^ 1),
        };
        assert!(
            saved.check_dispatch(CPU, CLOCK, 987, &payload).is_err(),
            "{key}"
        );
        payload[key] = original;
    }
    assert!(saved.check_dispatch(CPU, CLOCK, 988, &payload).is_err());
}

fn ppst(body: &[u8], compressed: bool) -> Vec<u8> {
    let stored = if compressed {
        zstd::bulk::compress(body, 1).unwrap()
    } else {
        body.to_vec()
    };
    let mut file = vec![0; 176];
    for (field, value) in [
        5,
        if compressed { 2 } else { 0 },
        stored.len() as u32,
        body.len() as u32,
    ]
    .into_iter()
    .enumerate()
    {
        file[field * 4..field * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    file.extend(stored);
    file
}

#[test]
fn reads_only_complete_marked_software_versions_with_their_own_boot_layout() {
    for version in [5u32, 8] {
        let mut body = b"SaveStart\0\0\0\0\0\0\0".to_vec();
        body.extend(version.to_le_bytes());
        if version == 8 {
            body.extend([b'X'; 16]);
            body.extend([b'B'; 8]);
            body.push(1);
        }
        let rtc = body.len();
        body.push(1);
        body.extend("ab".repeat(32).as_bytes());
        body.extend(42u32.to_le_bytes());
        body.extend(0u64.to_le_bytes());
        body.extend(987u64.to_le_bytes());
        body.extend(0x08804010u32.to_le_bytes());
        body.extend(0x1234abcd_u32.to_le_bytes());
        body.extend([0x42; 864]);
        let end = body.len();
        for compressed in [false, true] {
            for tail in [0, 37] {
                let mut stream = body.clone();
                stream.resize(end + tail, 0x88);
                let saved = Boundary::from_save(&ppst(&stream, compressed)).unwrap();
                assert_eq!(saved.content_sha256, "ab".repeat(32));
                assert_eq!((saved.saved_vblank, saved.tick), (42, 987));
                assert_eq!((saved.pc, saved.opcode), (0x08804010, 0x1234abcd));
                assert_eq!(
                    saved.allegrex_registers_sha256,
                    hex::encode(Sha256::digest([0x42; 864]))
                );
            }
            assert!(Boundary::from_save(&ppst(&body[..end - 1], compressed)).is_err());
            for other in [4, 5, 6, 7, 8, 9, 10] {
                if other == version {
                    continue;
                }
                let mut wrong = body.clone();
                wrong[16..20].copy_from_slice(&other.to_le_bytes());
                assert!(Boundary::from_save(&ppst(&wrong, compressed)).is_err());
            }
            let mut wrong_clock = body.clone();
            wrong_clock[rtc] = 0;
            assert!(Boundary::from_save(&ppst(&wrong_clock, compressed)).is_err());
        }
    }
}
