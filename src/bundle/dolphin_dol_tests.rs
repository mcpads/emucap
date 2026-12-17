use super::*;

fn segment(image: &mut [u8], i: usize, offset: u32, address: u32, size: u32) {
    for (base, value) in [(0, offset), (0x48, address), (0x90, size)] {
        image[base + 4 * i..base + 4 * i + 4].copy_from_slice(&value.to_be_bytes());
    }
}

#[test]
fn physical_aliases_padding_and_mem2_bounds() {
    let mut raw = vec![0; 0x160];
    segment(&mut raw, 0, 0x100, 0x80003100, 30);
    segment(&mut raw, 7, 0x120, 0xd0000040, 4);
    raw[0x11c..0x120].copy_from_slice(&0x12345678u32.to_be_bytes());
    let table = sections(&raw, true).unwrap();
    let pad = Hit::new(&raw, &table, 0x311c, 1);
    assert!(pad.includes_alignment_padding);
    assert_eq!(pad.original_opcode, Some(0x12345678));
    assert_eq!(
        Hit::new(&raw, &table, 0x10000040, 2).file_offset,
        Some(0x120)
    );
    assert!(sections(&raw, false).is_err());
    segment(&mut raw, 7, 0x120, 0xc0003110, 4);
    assert!(sections(&raw, true).is_err());
    segment(&mut raw, 7, 0x15f, 0x80004000, 1);
    assert!(sections(&raw, true).is_err());
}

#[test]
fn ancast_encrypted_bytes_have_no_direct_opcode_coordinate() {
    let mut raw = vec![0; 0x400];
    segment(&mut raw, 0, 0x100, 0x80003100, 32);
    segment(&mut raw, 7, 0x120, 0x81330000, 0x240);
    raw[0x120..0x124].copy_from_slice(&0xefa282d9u32.to_be_bytes());
    assert!(sections(&raw, true).is_err());
}

#[test]
fn typed_profile_checks_real_pvr_and_register_set() {
    let mut state = [0u8; 237 * 4];
    // mfspr r3,HID4 (SPR 1011): defined on 750CL only.
    let spr: u32 = 1011;
    let opcode = (31u32 << 26) | (3 << 21) | ((spr & 31) << 16) | ((spr >> 5) << 11) | (339 << 1);
    state[4..8].copy_from_slice(&opcode.to_le_bytes());
    let hit = super::Hit::new(&[], &[], 0x3300, 1);
    state[816..820].copy_from_slice(&0x00087102u32.to_le_bytes());
    assert!(super::decode::interpret("wii", 0, 0, 0x80003300, &state, &hit).is_ok());
    assert!(super::decode::interpret("gamecube", 0, 0, 0x80003300, &state, &hit).is_err());
    state[816..820].copy_from_slice(&0x00083214u32.to_le_bytes());
    assert!(super::decode::interpret("gamecube", 0, 0, 0x80003300, &state, &hit).is_err());
}
