use super::*;

#[test]
fn classic_and_wait_state_aliases_respect_devices_and_image_bounds() {
    let mut raw = vec![0; MIB];
    raw[0xac] = b'F';
    raw[0xc4..0xc8].copy_from_slice(&[1, 2, 3, 4]);
    let pak = GamePak::new(&raw).unwrap();
    assert_eq!(pak.locate(0x080000c8, 4).source, "possible_gpio");
    assert_eq!(pak.locate(0x0a0000c4, 2).original_opcode, Some(0x0201));
    assert_eq!(pak.locate(0x0c3000c4, 4).original_opcode, Some(0x04030201));
    assert_eq!(pak.locate(0x08400000, 2).source, "outside_loaded_image");
    assert_eq!(pak.locate(0x0d000000, 2).source, "possible_eeprom");
    raw[0xac] = b'G';
    raw.push(1);
    assert_eq!(
        GamePak::new(&raw)
            .unwrap()
            .locate(0x08100000, 2)
            .file_offset,
        None
    );
    let large = vec![0; 32 * MIB];
    let pak = GamePak::new(&large).unwrap();
    assert_eq!(pak.locate(0x0d000000, 4).file_offset, Some(16 * MIB));
    assert_eq!(pak.locate(0x0dffff00, 4).file_offset, None);
    assert_eq!(pak.locate(0x02000000, 4).file_offset, None);
}

#[test]
fn typed_contexts_preserve_bank_and_refuse_unobserved_bl_suffix() {
    let mut contexts = super::decode::Contexts::default();
    for (ordinal, mode) in [0x33, 0x3f, 0x33].into_iter().enumerate() {
        contexts.observe(
            0x08000100,
            mode,
            0x4770,
            ordinal as u64,
            100 + ordinal as u64,
        );
    }
    contexts.observe(0x08000100, 0x30, 0xf000, 3, 103);
    contexts.observe(0x08000100, 0x20, 0x4770, 4, 104);
    let value = serde_json::to_value(contexts).unwrap();
    assert_eq!(value[0]["count"], 2);
    assert_eq!(value[0]["interpretation"]["status"], "decoded");
    assert_ne!(
        value[0]["interpretation"]["indirect_target"],
        value[1]["interpretation"]["indirect_target"]
    );
    assert_eq!(
        value[2]["interpretation"]["status"],
        "requires_following_halfword"
    );
    assert_eq!(value[3]["interpretation"]["status"], "unsupported_mode");
}
