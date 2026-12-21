use super::*;

#[test]
fn comparison_preserves_uncertainty_and_skipped_decoder_reads() {
    let mut boot = [0; SIZE];
    boot[..2].copy_from_slice(&[0x75, 0x7f]);
    let mut row = Instruction {
        pc: START,
        eip: 0,
        base: START,
        cr0: 0,
        width: 16,
        bytes: vec![0x75, 0],
        mask: 1,
    };
    assert_eq!(row.location(&boot).0, Class::MatchingObservedBytes);
    row.mask = 3;
    assert_eq!(row.location(&boot).0, Class::DifferingObservedBytes);
    row.bytes[1] = 0x7f;
    assert_eq!(row.location(&boot).0, Class::MatchingAllBytes);
    row.cr0 = 1 << 31;
    assert_eq!(row.location(&boot).0, Class::AddressTranslationUnknown);
    row.cr0 = 0;
    row.eip = 0xffff;
    row.base = START - row.eip;
    assert_eq!(row.location(&boot).0, Class::AddressTranslationUnknown);
    row.pc = START + 1023;
    row.base = row.pc;
    row.eip = 0;
    assert_eq!(row.location(&boot).0, Class::CrossesBoundary);
    row.base += 1;
    row.pc += 1;
    assert_eq!(row.location(&boot).0, Class::OutsideBootImage);
    row.pc = START - 1;
    row.base = row.pc;
    assert_eq!(row.location(&boot).0, Class::CrossesBoundary);
    row.pc = START + 0x100000;
    row.base = row.pc;
    assert_eq!(row.location(&boot).0, Class::AddressTranslationUnknown);
}

#[test]
fn disk_member_hash_covers_header_and_bytes_beyond_the_boot_range() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("boot.hdi");
    let mut b = vec![0; 4096 + SIZE + 1024];
    for (i, w) in [4096u32, 2048, 512, 4, 1, 1].into_iter().enumerate() {
        b[8 + i * 4..12 + i * 4].copy_from_slice(&w.to_le_bytes());
    }
    b[4096] = 0xeb;
    std::fs::write(&path, &b).unwrap();
    let sha = hex::encode(Sha256::digest(&b));
    let (start, ipl) = disk(&path, b.len() as u64, &sha).unwrap();
    assert_eq!((start, ipl[0]), (4096, 0xeb));
    *b.last_mut().unwrap() = 1;
    std::fs::write(&path, &b).unwrap();
    assert!(disk(&path, b.len() as u64, &sha).is_err());
}
