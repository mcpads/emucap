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
