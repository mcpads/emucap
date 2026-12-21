use super::*;

#[test]
fn distinguishes_fixed_region_banks_and_loader_padding() {
    assert!(verify_offset(1, 0x14000, 0x100, 0x100).is_ok());
    assert!(verify_offset(1, 0x14000, 0xc100, 0x100).is_err());
    assert!(verify_offset(2, 0x14000, 0xc100, 0x100).is_ok());
    assert!(verify_offset(0, 0x6000, 0x7000, 0x7000).is_err());
    assert!(non_rom_source(0, 0x7000, 5, 0x6000, 0).is_ok());
    assert!(non_rom_source(0, 0x1000, 5, 0x6000, 0).is_err());
    assert!(non_rom_source(1, 0x100, 5, 0x14000, 0).is_err());
    assert!(non_rom_source(2, 0x9000, 3, 0x14000, 0x3e).is_err());
    assert!(non_rom_source(2, 0xa000, 3, 0x14000, 0x3e).is_ok());
}

#[test]
fn parses_the_pre_padding_image_after_the_copier_header() {
    let mut raw = vec![0u8; 0x14200];
    raw[0x200 + 0x7fe6..0x200 + 0x7fea].copy_from_slice(&[1, 0, 255, 255]);
    assert_eq!(image_identity(&raw).unwrap(), (2, None, 512, 0x14000));
    assert_eq!(image_identity(&raw[512..]).unwrap(), (2, None, 0, 0x14000));
    raw[512 + 0x7fe6] = 0;
    assert_eq!(image_identity(&raw).unwrap().0, 1);
}
