use super::Fetch;
use crate::bundle::event::EventEnvelope;
use serde_json::json;

fn event(pc: u32, source: u8, offset: u32, bank: u8) -> EventEnvelope {
    serde_json::from_value(json!({
        "sequence": 2, "class":"md_cartridge_instruction",
        "contract_sha256": "0".repeat(64),
        "clock":{"domain":"md.m68k_clock", "tick":16}, "frame":0,
        "payload":{"ordinal":0,"pc":pc,"opcode":0x4e71,"bus_address":pc & 0xfffffe,
            "fetch_source":source,"source_offset":offset,"bank":bank}
    }))
    .unwrap()
}

#[test]
fn checks_both_cartridge_lanes_and_current_ssf2_bank() {
    let size = 0x300000;
    let row = event(0x01080002, 3, 0x200002, 4);
    assert!(Fetch::parse(&row, size).is_ok());
    assert!(Fetch::parse(&row, 0x200003).is_err());
    assert!(Fetch::parse(&event(0x80002, 3, 0x280002, 4), size).is_err());
    assert!(Fetch::parse(&event(0x00200, 3, 0x080200, 1), size).is_err());
    assert!(Fetch::parse(&event(0x00200, 1, 0x00200, 1), size).is_err());
}

#[test]
fn restricts_ram_alias_and_unknown_source_coordinates() {
    assert!(Fetch::parse(&event(0xe00100, 4, 0x100, 0), 512).is_ok());
    assert!(Fetch::parse(&event(0xff0100, 4, 0x100, 0), 512).is_ok());
    assert!(Fetch::parse(&event(0xdf0100, 4, 0x100, 0), 512).is_err());
    assert!(Fetch::parse(&event(0xff0100, 4, 0x101, 0), 512).is_err());
    assert!(Fetch::parse(&event(0x200, 0, 0, 0), 512).is_ok());
    assert!(Fetch::parse(&event(0x200, 0, 0x200, 0), 512).is_err());
}

#[test]
fn extension_word_must_follow_pc_and_fit_the_actual_rom_window() {
    let mut e = event(0x7fffe, 3, 0x7fffe, 0);
    // Crossing a 512 KiB bank boundary: the actual selector is four.
    let mut raw = vec![0];
    raw.extend_from_slice(&20u64.to_le_bytes());
    raw.extend_from_slice(&0x80000u32.to_le_bytes());
    raw.extend_from_slice(&0x1234u16.to_le_bytes());
    raw.extend_from_slice(&[3, 4]);
    raw.extend_from_slice(&0x200000u32.to_le_bytes());
    let check = |e: &mut EventEnvelope, bytes: &[u8], size: u64| {
        e.payload["stream_le"] = hex::encode(bytes).into();
        super::stream(e, size, |_, _| Ok(()))
    };
    assert!(check(&mut e, &raw, 0x300000).is_ok());
    assert!(check(&mut e, &raw, 0x200001).is_err());
    raw[9] = 2;
    assert!(check(&mut e, &raw, 0x300000).is_err());
    raw[9] = 0;
    raw[0] = 2;
    assert!(check(&mut e, &raw, 0x300000).is_err());
    raw[0] = 0;
    raw[1] = 15;
    assert!(check(&mut e, &raw, 0x300000).is_err());
    assert!(check(&mut e, &raw[..20], 0x300000).is_err());
}
