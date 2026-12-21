use super::*;
#[test]
fn declared_word_can_cross_file_and_zero_fill_or_overlapping_segments() {
    let mut raw = vec![0; 0x104];
    raw[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    raw[16..24].copy_from_slice(&[2, 0, 8, 0, 1, 0, 0, 0]);
    raw[28] = 52;
    raw[42] = 32;
    raw[44] = 1;
    fn write_segment(raw: &mut [u8], i: usize, base: u32, file_size: u32) {
        for (n, w) in [1u32, 0x100, base, base, file_size, 4, 7, 4]
            .into_iter()
            .enumerate()
        {
            let at = 52 + 32 * i + 4 * n;
            raw[at..at + 4].copy_from_slice(&w.to_le_bytes());
        }
    }
    write_segment(&mut raw, 0, 0x1000, 2);
    raw[0x100..0x104].copy_from_slice(&[0x23, 0x44, 0xaa, 0xcc]);
    assert_eq!(
        load_word(&raw, 0x1000).unwrap().original_opcode,
        Some(0x4423)
    );
    assert!(load_word(&raw, 0x80001000)
        .unwrap()
        .original_opcode
        .is_none());
    raw[24..28].copy_from_slice(&0x1000u32.to_le_bytes());
    assert!(direct_entry(&raw).is_err());
    write_segment(&mut raw, 0, 0x1000, 4);
    assert_eq!(direct_entry(&raw).unwrap(), (0x1000, 0xccaa4423));
    write_segment(&mut raw, 0, 0x1000, 2);
    raw[44] = 2;
    write_segment(&mut raw, 1, 0x1002, 0);
    let word = load_word(&raw, 0x1000).unwrap();
    assert!(word.original_opcode.is_none());
    assert_eq!(
        word.byte_sources,
        [
            "file",
            "file",
            "overlapping_load_segments",
            "overlapping_load_segments"
        ]
    );
    write_segment(&mut raw, 1, u32::MAX - 1, 2);
    assert!(load_word(&raw, 0x1000).is_err());
}
