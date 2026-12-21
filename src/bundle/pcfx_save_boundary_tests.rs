use super::*;
use serde_json::json;

#[test]
fn delayed_first_consumed_halfword_and_all_registers_are_required() {
    let boundary = Boundary {
        cpu: "v810".into(),
        save_sha256: "ab".repeat(32),
        save_bytes: 4096,
        disc_game_md5: "cd".repeat(16),
        bios_sha256: "de".repeat(32),
        media_graph_sha256: "ef".repeat(32),
        source_frame: 11,
        source_clock_tick: 632,
        restored_opening_tick: 2,
        clock_delta: 7,
        accurate: true,
        pc: 0xfffffe80,
        opcode: 0x1234,
        r: std::array::from_fn(|i| i as u32),
        eipc: 0x10000,
        eipsw: 0,
        fepc: 4,
        fepsw: 5,
        ecr: 0xfe80,
        psw: 0x1000,
        pir: 0x8100,
        tkcw: 8,
        chcw: 9,
        addtre: 10,
        host_sha256: "ab".repeat(32),
        patchset_sha256: "bc".repeat(32),
    };
    let mut p = serde_json::to_value(&boundary).unwrap();
    let mut row = json!({"ordinal":0});
    for key in [
        "pc", "opcode", "accurate", "eipc", "eipsw", "fepc", "fepsw", "ecr", "psw", "pir", "tkcw",
        "chcw", "addtre",
    ] {
        row[key] = p[key].take();
    }
    for (i, r) in boundary.r.iter().enumerate() {
        row[format!("r{i}")] = json!(r);
    }
    assert!(boundary.check_dispatch(CPU, DOMAIN, 9, &row).is_ok());
    assert!(boundary.check_dispatch(CPU, DOMAIN, 2, &row).is_err());
    for k in row.as_object().unwrap().keys() {
        let mut other = row.clone();
        other.as_object_mut().unwrap().remove(k);
        assert!(
            boundary.check_dispatch(CPU, DOMAIN, 9, &other).is_err(),
            "{k}"
        );
    }
    assert!(boundary.validate(0, 4096, &boundary.save_sha256).is_ok());
    assert!(boundary.validate(1, 4096, &boundary.save_sha256).is_err());
}

#[test]
fn pending_and_source_only_packets_cannot_be_archived() {
    for magic in [b"FXV8SRC1", b"MDFNSVST", b"FXV8CAL1"] {
        let mut raw = magic.to_vec();
        raw.extend_from_slice(&8193u32.to_le_bytes());
        assert!(Boundary::from_save(&raw).is_err());
    }
}
