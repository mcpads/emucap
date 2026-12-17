use super::wswan_file_offset;

#[test]
fn wswan_file_offsets_exclude_both_padding_regions_and_wrap_the_bank_selector() {
    // Three 64 KiB banks allocated inside four. The last bank is partial.
    let bytes = 0x2_1234;
    assert_eq!(wswan_file_offset(0x2_ffff, 0, bytes), None);
    assert_eq!(wswan_file_offset(0x2_0000, 1, bytes), Some(0));
    assert_eq!(wswan_file_offset(0x3_0800, 6, bytes), Some(0x1_0800));
    assert_eq!(wswan_file_offset(0xf_1233, 0xff, bytes), Some(bytes - 1));
    assert_eq!(wswan_file_offset(0xf_1234, 0xff, bytes), None);
}
