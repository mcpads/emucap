use super::*;
#[test]
fn z80_wire_fields_and_fences_match_registry() {
    let capability = capability(false, false, false, false, false, false, false).unwrap();
    assert_eq!(capability.event_classes.len(), 4);
    assert_eq!(
        super::capability(true, false, false, false, false, false, false)
            .unwrap()
            .event_classes
            .len(),
        5
    );
    let bios_only = super::capability(true, false, true, true, false, false, false).unwrap();
    assert!(bios_only
        .event_classes
        .iter()
        .any(|class| class.id == BIOS_PROFILE.opcode));
    assert!(!bios_only
        .event_classes
        .iter()
        .any(|class| class.id == ROM_PROFILE.opcode));
    let reset = super::capability(true, true, true, true, false, false, false).unwrap();
    assert!(reset
        .origins
        .contains(&crate::live::recording_capability::RecordingCapabilityOrigin::ResetRelease));
    assert!(reset
        .event_classes
        .iter()
        .any(|class| class.id == RESET_FENCE));
    assert!(!capability
        .event_classes
        .iter()
        .any(|class| class.id == RESET_FENCE));
    let external =
        crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment;
    assert!(!reset.origins.contains(&external));
    assert!(
        super::capability(true, true, true, true, true, false, false)
            .unwrap()
            .origins
            .contains(&external)
    );
    let mut bytes = [0u8; STRIDE];
    bytes[..8].copy_from_slice(&91u64.to_le_bytes());
    bytes[8..16].copy_from_slice(&789u64.to_le_bytes());
    bytes[16..19].copy_from_slice(&[0xef, 0xbe, 0xed]);
    bytes[39..46].copy_from_slice(&[0xda, 0xfe, 0xaa, 0x77, 2, 1, 0]);
    let (tick, payload) = decode_row(&bytes, 8, 91).unwrap();
    assert_eq!(
        (tick, payload["pc"].as_u64(), payload["opcode"].as_u64()),
        (789, Some(0xbeef), Some(0xed))
    );
    assert_eq!(payload["sp"], 0xfeda);
    assert_eq!(payload["iff1"], true);
    assert_eq!(payload["iff2"], false);
    let mut mapped = bytes.to_vec();
    mapped.extend([3, 2]);
    let (_, selectors) = decode_row(&mapped, 8, 91).unwrap();
    assert_eq!(selectors["primary_slot"], 3);
    assert_eq!(selectors["expanded"], true);
    assert_eq!(selectors["secondary_slot"], 2);
    mapped[47] = 0xff;
    let (_, unexpanded) = decode_row(&mapped, 8, 91).unwrap();
    assert_eq!(unexpanded["expanded"], false);
    assert_eq!(unexpanded["secondary_slot"], 0);
    assert_eq!(
        super::capability(true, true, false, false, false, false, false)
            .unwrap()
            .event_classes
            .len(),
        6
    );
    let mut cartridge = mapped.clone();
    cartridge.extend([1, 0x20, 0x81, 0, 0, 4]);
    let (_, raw) = decode_row(&cartridge, 8, 91).unwrap();
    assert_eq!(raw["rom_offset"], 0x8120);
    assert_eq!(raw["mapper"], 4);
    cartridge[48] = 2;
    assert!(decode_row(&cartridge, 8, 91).is_err());
    cartridge[49..53].fill(0);
    assert!(decode_row(&cartridge, 8, 91).is_ok());
    cartridge[53] = 0;
    assert!(decode_row(&cartridge, 8, 91).is_err());
    mapped[47] = 4;
    assert!(decode_row(&mapped, 8, 91).is_err());
    assert!(decode_row(&bytes, 8, 90).is_err());
    bytes[44] = 2;
    assert!(decode_row(&bytes, 8, 91).is_err());
    assert!(archive::position("4 91 789 8 52", false).is_err());
    assert_eq!(archive::position("4 91 789 8 52", true).unwrap().1, 52);
}
