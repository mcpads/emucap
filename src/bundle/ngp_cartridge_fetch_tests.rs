use super::{locate, Source};

#[test]
fn fixed_windows_obey_exact_raw_image_length_and_origin() {
    let mut image = vec![0; 0x200002];
    image[0x1fffff] = 0xab;
    image[0x200001] = 0xcd;
    for (pc, offset, byte) in [(0x3fffff, 0x1fffff, 0xab), (0x800001, 0x200001, 0xcd)] {
        let hit = locate(&image, pc, byte);
        assert_eq!(hit.source, Source::CartridgeMatching);
        assert_eq!(hit.cartridge_offset, Some(offset));
        let changed = locate(&image, pc, byte ^ 1);
        assert_eq!(changed.source, Source::CartridgeChanged);
        assert_eq!(changed.raw_byte, Some(byte));
    }
    for pc in [0x1fffff, 0x400000, 0x7fffff, 0x800002, 0xa00000] {
        assert_eq!(locate(&image, pc, 0).source, Source::UnmappedOrDevice);
    }
    assert_eq!(
        locate(&image[..1], 0x200001, 0).source,
        Source::UnmappedOrDevice
    );
    for pc in [0x220000, 0x230000] {
        let hit = locate(&image, pc, 0xff);
        assert_eq!(hit.source, Source::FlashStatusOrCartridge);
        assert_eq!(hit.cartridge_offset, None);
    }
    for pc in [0xff0000, 0xffffff] {
        assert_eq!(locate(&image, pc, 0).source, Source::HleBios);
    }
}
