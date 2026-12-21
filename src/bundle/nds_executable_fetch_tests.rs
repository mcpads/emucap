use super::*;
use std::io::Write;

#[test]
fn partial_segment_intersection_and_secure_file_range_remain_explicit() {
    let mut raw = vec![0u8; 0x4010];
    let address = 0x02000000u32;
    raw[0x20..0x24].copy_from_slice(&0x4000u32.to_le_bytes());
    raw[0x28..0x2c].copy_from_slice(&address.to_le_bytes());
    raw[0x2c..0x30].copy_from_slice(&2u32.to_le_bytes());
    raw[0x4000..0x4004].copy_from_slice(&[1, 2, 3, 4]);
    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.write_all(&raw).unwrap();
    let sha = hex::encode(Sha256::digest(&raw));
    let image = Image::read(tmp.path(), address, raw.len() as u64, Some(&sha)).unwrap();
    let g = image.group(1, address, 4);
    let candidate = &g.header_candidates[0];
    assert!(candidate.in_arm9_secure_area_file_range);
    assert_eq!(
        candidate.file_byte_offsets,
        [Some(0x4000), Some(0x4001), None, None]
    );
    assert_eq!(candidate.raw_opcode, None);
    assert_eq!(
        image.group(0, address, 2).header_candidates[0].raw_opcode,
        Some(0x201)
    );
}

#[test]
fn wrapping_load_header_is_rejected() {
    let mut header = [0; 64];
    header[0x28..0x2c].copy_from_slice(&0xfffffffcu32.to_le_bytes());
    header[0x2c..0x30].copy_from_slice(&8u32.to_le_bytes());
    assert!(Segment::parse(&header, 0, 128).is_err());
}
