use super::*;
use serde_json::json;

#[test]
fn direct_saved_dispatch_requires_every_register_and_zero_relative_tick() {
    let boundary = Boundary {
        cpu: "sh2_master".into(),
        save_sha256: "ab".repeat(32),
        save_bytes: 4096,
        disc_game_md5: "a0".repeat(16),
        media_graph_sha256: "ba".repeat(32),
        bios_sha256: "01".repeat(32),
        source_frame: 12,
        source_clock_tick: 590,
        clock_delta: 0,
        pc: 0x202,
        opcode: 9,
        delay_slot: true,
        r: std::array::from_fn(|i| i as u32),
        sr: 11,
        gbr: 12,
        vbr: 13,
        mach: 14,
        macl: 15,
        pr: 16,
    };
    let mut row = json!({"ordinal":0,"pc":0x202,"opcode":9,"delay_slot":true,"sr":11,
        "gbr":12,"vbr":13,"mach":14,"macl":15,"pr":16});
    for (i, r) in boundary.r.iter().enumerate() {
        row[format!("r{i}")] = json!(r);
    }
    assert!(boundary.check_dispatch(CPU, DOMAIN, 0, &row).is_ok());
    for key in row.as_object().unwrap().keys() {
        let mut altered = row.clone();
        altered.as_object_mut().unwrap().remove(key);
        assert!(
            boundary.check_dispatch(CPU, DOMAIN, 0, &altered).is_err(),
            "{key}"
        );
    }
    assert!(boundary.check_dispatch(CPU, DOMAIN, 1, &row).is_err());
    assert!(boundary
        .check_dispatch("saturn_slave_instruction", DOMAIN, 0, &row)
        .is_err());
    assert!(boundary
        .check_dispatch(CPU, "saturn.slave_sh2_cycle", 0, &row)
        .is_err());
    assert!(boundary
        .validate(0, boundary.save_bytes, &boundary.save_sha256)
        .is_ok());
    assert!(boundary
        .validate(1, boundary.save_bytes, &boundary.save_sha256)
        .is_err());
}
