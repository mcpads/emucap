use super::*;

#[test]
fn launch_and_irq3_require_qualified_patchsets() {
    let current = include_str!("../../adapters/xemu/upstream.lock")
        .lines()
        .find_map(|s| s.strip_prefix("XEMU_PATCHSET_SHA256="))
        .unwrap();
    for pin in [current, PIC_IRQ3_PATCH] {
        assert!(supported_patch(pin));
        assert!(supports_pic_irq3(pin));
    }
    assert!(supported_patch(PATCH));
    assert!(!supports_pic_irq3(PATCH));
    let unknown = "0".repeat(64);
    assert!(!supported_patch(&unknown));
    assert!(!supports_pic_irq3(&unknown));
}

#[test]
fn sha256_suffix_and_sibling_firmware_are_bound() {
    let bytes: Vec<_> = (0..512).map(|i| ((i * 17 + 11) % 251) as u8).collect();
    let machine = XemuMachineIdentity {
        mcpx_sha256: Some(hex::encode(Sha256::digest(&bytes))),
        flash_sha256: Some("11".repeat(32)),
        hdd_template_sha256: Some("22".repeat(32)),
        eeprom_initial_sha256: Some("33".repeat(32)),
    };
    let firmware = hex::encode(Sha256::digest(serde_json::to_vec(&machine).unwrap()));
    let encoded = proof(&bytes, &machine).unwrap();
    assert_eq!(reset_bytes(&encoded, &firmware).unwrap(), bytes[496..]);
    for at in [0, 32, 80, 96, 128, 160] {
        let mut corrupt = hex::decode(&encoded).unwrap();
        corrupt[at] ^= 1;
        assert!(reset_bytes(&hex::encode(corrupt), &firmware).is_err());
    }
    let mut changed = bytes.clone();
    changed[0] ^= 1;
    assert!(proof(&changed, &machine).is_err());
}

#[test]
fn decoded_reset_row_requires_cs_physical_address_and_firmware_bytes() {
    let mut reset = [0u8; 16];
    reset[..3].copy_from_slice(&[0xe9, 0x0d, 0xfe]);
    let mut words = [0u32; 145];
    words[0] = 0xfffffff0;
    words[1] = 0xfff0;
    words[2] = words[0];
    words[4] = 0xfffffff2;
    words[6] = 3;
    words[7] = 0xfe0de9;
    words[11..14].fill(16);
    words[31] = 0xf000;
    words[32] = 0xffff0000;
    words[144] = 1;
    let mut raw = b"EIB1".to_vec();
    raw.extend(145u16.to_le_bytes());
    raw.extend(1u16.to_le_bytes());
    raw.extend(0u64.to_le_bytes());
    raw.extend(1u64.to_le_bytes());
    raw.extend(words.into_iter().flat_map(u32::to_le_bytes));
    check_first(&raw, &reset).unwrap();
    for (offset, bit) in [
        (8, 1),
        (16, 1),
        (24 + 13 * 4, 48),
        (24 + 14 * 4, 1),
        (24 + 63 * 4, 1),
        (24 + 31 * 4, 1),
        (24 + 2 * 4 + 2, 1),
        (24 + 7 * 4, 1),
    ] {
        let mut bad = raw.clone();
        bad[offset] ^= bit;
        assert!(check_first(&bad, &reset).is_err());
    }
}
