use super::*;
use serde_json::json;

#[test]
fn acquires_only_matching_declared_save_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("origin.mss");
    std::fs::write(&path, b"test").unwrap();
    let mut value = json!({"path": path, "bytes": 4, "sha256": hex::encode(Sha256::digest(b"test")),
        "alignment_frames":1, "alignment":{"pc":0x808000,"master_clock":34,"cpu_cycle":5,
        "a":0,"x":1,"y":2,"d":0,"db":0,"sp":511,"p":52,"emulation":true}});
    let input: SaveStartInput = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(input.acquire().unwrap(), b"test");
    std::fs::write(&path, b"tEst").unwrap();
    assert!(input.acquire().is_err());
    value["extra"] = json!(true);
    assert!(serde_json::from_value::<SaveStartInput>(value).is_err());
}

#[test]
fn retained_save_handle_does_not_reopen_a_replaced_path() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("origin.mss");
    let moved = directory.path().join("admitted.mss");
    std::fs::write(&path, b"test").unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let input: SaveStartInput = serde_json::from_value(json!({
        "path": path,
        "bytes": 4,
        "sha256": hex::encode(Sha256::digest(b"test")),
        "alignment_frames": 1,
        "alignment": {"pc":0x808000,"master_clock":34,"cpu_cycle":5,
            "a":0,"x":1,"y":2,"d":0,"db":0,"sp":511,"p":52,"emulation":true}
    }))
    .unwrap();
    std::fs::rename(&input.path, moved).unwrap();
    std::fs::write(&input.path, b"evil").unwrap();

    assert_eq!(input.acquire_from_file(&file).unwrap(), b"test");
    assert!(input.acquire().is_err());
}

#[test]
fn every_register_and_clock_is_bound_to_the_first_dispatch() {
    let declaration: SaveStart = serde_json::from_value(json!({"bytes":1,"sha256":"a".repeat(64),
        "alignment_frames":1,"alignment":{"pc":0x808000,"master_clock":34,"cpu_cycle":5,
        "a":0,"x":1,"y":2,"d":0,"db":0,"sp":511,"p":52,"emulation":true}}))
    .unwrap();
    let event: EventEnvelope =
        serde_json::from_value(json!({"sequence":2,"class":"snes_cpu_dispatch",
        "contract_sha256":"a".repeat(64),"frame":1,"clock":{"domain":"snes_master","tick":34},
        "payload":{"ordinal":0,"pc":0x808000,"k":0x80,"cpu_cycle":5,"a":0,"x":1,"y":2,
            "d":0,"dbr":0,"sp":511,"ps":52,"emulation":true}}))
        .unwrap();
    declaration.check_first_dispatch(&event).unwrap();
    for field in [
        "ordinal",
        "pc",
        "k",
        "cpu_cycle",
        "a",
        "x",
        "y",
        "d",
        "dbr",
        "sp",
        "ps",
        "emulation",
    ] {
        let mut changed = event.clone();
        changed.payload[field] = serde_json::Value::Null;
        assert!(
            declaration.check_first_dispatch(&changed).is_err(),
            "{field}"
        );
    }
    let mut changed = event;
    changed.clock.tick += 1;
    assert!(declaration.check_first_dispatch(&changed).is_err());
}

#[test]
fn r4300_save_anchor_covers_every_architectural_register_and_fetch_coordinate() {
    use crate::bundle::r4300_save_boundary::R4300Boundary;
    let mut e: EventEnvelope = serde_json::from_value(json!({"sequence":2,"class":"n64_r4300_instruction",
        "contract_sha256":"b".repeat(64),"frame":7,"clock":{"domain":"mupen64plus.interpreter_count","tick":48},
        "payload":{"ordinal":0,"epoch":8,"pc":0x80001234u32,"physical_address":0x1234,"opcode":0x24080001,
        "delay_slot":false,"hi":1,"lo":2,"fcr0":3,"fcr31":4,"llbit":true}})).unwrap();
    for i in 0..32 {
        for (prefix, word) in [("r", i), ("cp0_", i), ("f", u64::MAX - i)] {
            e.payload[format!("{prefix}{i}")] = json!(word);
        }
    }
    let anchor = R4300Boundary::from_dispatch(&"e".repeat(64), 48, &e.payload).unwrap();
    let save: SaveStart = serde_json::from_value(json!({"sha256":"a".repeat(64),"bytes":4096,
        "alignment_frames":0,"alignment":anchor}))
    .unwrap();
    save.validate().unwrap();
    assert_eq!(save.identity().format, "mupen64plus-native");
    save.check_first_dispatch(&e).unwrap();
    for key in e
        .payload
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| *key != "epoch")
    {
        let mut bad = e.clone();
        bad.payload[key] = serde_json::Value::Null;
        assert!(save.check_first_dispatch(&bad).is_err(), "{key}");
    }
    let mut wrong_tick = e.clone();
    wrong_tick.clock.tick += 1;
    assert!(save.check_first_dispatch(&wrong_tick).is_err());
    let mut invalid = anchor;
    invalid.ordinal = 1;
    assert!(invalid.validate(0).is_err());
    invalid.validate(1).unwrap();
}

#[test]
fn m68k_save_binds_the_hash_and_each_first_opcode_register() {
    let save_hash = "ae".repeat(32);
    let mut declaration = json!({
        "sha256": save_hash, "bytes": 512, "alignment_frames": 0,
        "alignment": {"cpu":"m68000","content_md5":"2b".repeat(16),"content_sha256":"36".repeat(32),
            "save_sha256":save_hash,"clock_tick":123,"pc":0x1000,"opcode":0x4e71,"sr":0x2000,
            "usp":0x4000,"ssp":0xfff000,"d":[1,2,3,4,5,6,7,8],"a":[11,12,13,14,15,16,17,18]}
    });
    let start: SaveStart = serde_json::from_value(declaration.clone()).unwrap();
    start.validate().unwrap();
    let mut p = json!({"ordinal":0,"pc":0x1000,"opcode":0x4e71,"sr":0x2000,
                       "usp":0x4000,"ssp":0xfff000});
    for i in 0..8 {
        p[format!("d{i}")] = json!(i + 1);
        p[format!("a{i}")] = json!(i + 11);
    }
    let check =
        |p: &serde_json::Value| start.check_dispatch("md_cpu_instruction", "md.m68k_clock", 123, p);
    check(&p).unwrap();
    for name in p.as_object().unwrap().keys() {
        let mut altered = p.clone();
        altered[name] = json!(altered[name].as_u64().unwrap() ^ 1);
        assert!(check(&altered).is_err(), "{name}");
    }
    assert!(start
        .check_dispatch("md_cpu_instruction", "md.m68k_clock", 124, &p)
        .is_err());
    declaration["alignment_frames"] = json!(1);
    assert!(serde_json::from_value::<SaveStart>(declaration.clone())
        .unwrap()
        .validate()
        .is_err());
    declaration["alignment_frames"] = json!(0);
    declaration["alignment"]["save_sha256"] = json!("ff".repeat(32));
    assert!(serde_json::from_value::<SaveStart>(declaration)
        .unwrap()
        .validate()
        .is_err());
}
