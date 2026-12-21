use super::*;
use crate::gdb_rsp::GdbRspClient;
use crate::live::dispatch_recording::Source;
use sha2::{Digest, Sha256};

#[test]
fn native_m68k_row_retains_all_stack_banks_registers_opcode_and_dispatch_clock() {
    let mut row = [0u8; STRIDE];
    row[..8].copy_from_slice(&93u64.to_le_bytes());
    row[8..16].copy_from_slice(&2191u64.to_le_bytes());
    row[16..20].copy_from_slice(&0x125678u32.to_le_bytes());
    row[20..22].copy_from_slice(&0x4afcu16.to_le_bytes());
    row[22..24].copy_from_slice(&0x2511u16.to_le_bytes());
    for i in 0..18 {
        row[24 + 4 * i..28 + 4 * i].copy_from_slice(&(0xaabb0000u32 + i as u32).to_le_bytes());
    }
    let (tick, payload) = NeoGeoBridge::<GdbRspClient>::decode(&row, 29, 93).unwrap();
    assert_eq!(tick, 2191);
    assert_eq!(payload["pc"], 0x125678);
    assert_eq!(payload["opcode"], 0x4afc);
    assert_eq!(payload["sr"], 0x2511);
    for i in 0..8 {
        assert_eq!(payload[format!("d{i}")], 0xaabb0000u32 + i);
        assert_eq!(payload[format!("a{i}")], 0xaabb0008u32 + i);
    }
    assert_eq!(payload["usp"], 0xaabb0010u32);
    assert_eq!(payload["ssp"], 0xaabb0011u32);
    assert!(NeoGeoBridge::<GdbRspClient>::decode(&row, 29, 94).is_err());
    assert_eq!(
        archive::capability(&PROFILE).unwrap().event_classes.len(),
        4
    );
}

#[test]
fn loaded_region_digest_requires_the_actual_driver_and_aes_cart() {
    let table = json!({"version":1,"driver":"aes","system_bios":1,"storage_byte_order":"little",
        "software":[{"device":":cart","list":"neogeo","name":"puzzledp"}],
        "regions":[{"tag":"aes:mainbios","size":131072,"byte_width":2,"byte_order":"big","sha256":"ab".repeat(32)}]});
    let bytes = serde_json::to_string(&table).unwrap();
    assert_eq!(
        loaded_rom_regions(&bytes, NeoGeoProfile::Aes, Path::new("puzzledp.zip"))
            .unwrap()
            .1,
        hex::encode(Sha256::digest(bytes.as_bytes()))
    );
    let formatted = serde_json::to_string_pretty(&table).unwrap();
    assert_eq!(
        loaded_rom_regions(&formatted, NeoGeoProfile::Aes, Path::new("PUZZLEDP.ZIP")).unwrap(),
        loaded_rom_regions(&bytes, NeoGeoProfile::Aes, Path::new("puzzledp.zip")).unwrap(),
    );
    assert!(loaded_rom_regions(&bytes, NeoGeoProfile::Aes, Path::new("different.zip")).is_err());
    assert!(loaded_rom_regions(&bytes, NeoGeoProfile::Mvs, Path::new("puzzledp.zip")).is_err());
    let mut duplicate = table;
    let existing = duplicate["regions"][0].clone();
    duplicate["regions"].as_array_mut().unwrap().push(existing);
    assert!(loaded_rom_regions(
        &duplicate.to_string(),
        NeoGeoProfile::Aes,
        Path::new("puzzledp.zip")
    )
    .is_err());
}

#[test]
fn sound_row_keeps_actual_first_m1_and_map_offset() {
    use super::super::sound_recording::Sound;
    let mut row = [0_u8; 61];
    row[0..8].copy_from_slice(&67_u64.to_le_bytes());
    row[8..16].copy_from_slice(&1200_u64.to_le_bytes());
    row[16..18].copy_from_slice(&0x8000_u16.to_le_bytes());
    row[18] = 0xdd;
    row[50] = 1;
    row[51..55].copy_from_slice(&0x2c000_u32.to_le_bytes());
    row[60] = 0x37;
    let (_, payload) = <Sound<'_, GdbRspClient> as Source<61>>::decode(&row, 3, 67).unwrap();
    assert_eq!(payload["opcode"], 0xdd);
    assert_eq!(payload["bank_8000"], 0x37);
    assert_eq!(payload["map_offset"], 0x2c000);
    row[47] = 3;
    assert!(<Sound<'_, GdbRspClient> as Source<61>>::decode(&row, 3, 67).is_err());
}
