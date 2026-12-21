use super::*;

#[test]
fn parse_trainer_and_exponent_sizes() {
    let mut raw = vec![0u8; 16 + 512 + 0x10000 + 0x2000];
    raw[..4].copy_from_slice(b"NES\x1a");
    raw[4..10].copy_from_slice(&[16 << 2, 1, 0x24, 8, 0x20, 15]);
    let image = Image::parse(&raw).unwrap();
    assert_eq!(image.prg_base, 528);
    assert_eq!(image.prg_bytes, 0x10000);
    assert_eq!(image.mapper, 2);
    assert_eq!(image.submapper, Some(2));
    raw[14] = 1;
    assert!(Image::parse(&raw).is_err());
    raw[14] = 0;
    raw.pop();
    assert!(Image::parse(&raw).is_err());
    assert!(rom_size(0xff, 15, BANK).is_err());
}

#[test]
fn reject_another_mapper_and_ambiguous_old_headers() {
    let mut raw = vec![0; 16 + 0x4000];
    raw[..4].copy_from_slice(b"NES\x1a");
    raw[4] = 1;
    raw[6] = 0x40;
    assert!(Image::parse(&raw).is_err());
    raw[6] = 0;
    raw[12] = 1;
    assert!(Image::parse(&raw).is_err());
}
