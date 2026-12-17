use super::*;

fn program(start: u32, bytes: &[u8]) -> Decl {
    Decl {
        name: "A.PRG".into(),
        ram_start: start,
        lba: 50,
        size: bytes.len() as u32,
        sha256: hash(bytes),
        bytes: bytes.to_vec(),
    }
}

#[test]
fn overlap_outside_and_different_program_bytes_stay_distinct() {
    let image = Image {
        cue_sha256: String::new(),
        track: String::new(),
        track_sha256: String::new(),
        sector_bytes: 2352,
        index01_sector: 2,
        ipl_lba: 19,
        ipl_sha256: String::new(),
        programs: vec![program(0, &[0; 256]), program(0x82, &[0, 0])],
    };
    let check = |pc| word(pc, &[image.candidates(pc), image.candidates(pc + 1)]);
    assert_eq!(check(0), None);
    assert_eq!(check(0x80), Some(0));
    assert_eq!(check(0x82), None);
    assert_eq!(image.candidates(0x82).len(), 2);
    assert_eq!(check(0x100), None);
    let source = &image.candidates(0x80)[0];
    assert_eq!(source.track_offset, 52 * 2352 + 16 + 0x80);
}

#[test]
fn rejects_unreadable_raw_sectors_and_disagreeing_endian_extents() {
    let mut r = vec![0; 2352];
    let t = Track {
        raw: r.clone(),
        stride: 2352,
        index01: 0,
    };
    assert!(t.read(0, 2).is_err());
    r[1..11].fill(255);
    r[15] = 1;
    r[16] = 17;
    let t = Track {
        raw: r,
        stride: 2352,
        index01: 0,
    };
    assert_eq!(t.read(0, 1).unwrap(), [17]);
    assert!(t.read(0, 2049).is_err());
    assert!(dual(&[1, 0, 0, 0, 0, 0, 0, 2], 0).is_err());
}
