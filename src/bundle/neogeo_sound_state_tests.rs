use super::*;
use crate::bundle::event::ClockPoint;
use serde_json::json;

fn fetch(pc: u16, kind: u8, offset: u32) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: "neogeo_z80_instruction".into(),
        contract_sha256: String::new(),
        frame: 7,
        clock: ClockPoint {
            domain: "mame.device_execute".into(),
            tick: 12,
        },
        payload: json!({"pc":pc,"im":1,"map_kind":kind,"map_offset":offset,"bank_main":0,
            "bank_f000":0,"bank_e000":0,"bank_c000":0,"bank_8000":0}),
    }
}

#[test]
fn loaded_rom_and_ram_offsets_follow_the_active_board() {
    assert!(validate(&fetch(0x180, 2, 0x180), false).is_ok());
    assert!(validate(&fetch(0x8003, 1, 0x2c003), false).is_ok());
    assert!(validate(&fetch(0x8003, 1, 0x2c004), false).is_err());
    assert!(validate(&fetch(0xf800, 3, 0), false).is_ok());
    assert!(validate(&fetch(0xf800, 3, 0xf800), false).is_err());
    let mut cd = fetch(0x8003, 4, 0x8003);
    assert!(validate(&cd, true).is_err());
    cd.payload["bank_main"] = json!(65535);
    assert!(validate(&cd, true).is_ok());
    cd.payload["bank_f000"] = json!(12);
    assert!(validate(&cd, true).is_err());
}
