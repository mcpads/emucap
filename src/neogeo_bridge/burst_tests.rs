use super::*;
use std::io::Cursor;

#[test]
fn sealed_native_frames_match_their_two_positions_and_physical_bytes() {
    let first = Fence {
        frame: 0,
        ordinal: 0,
        tick: 0,
        epoch: 1,
    };
    let mut data = format!(
        "0 0 0 1\n1 1 202752 1 1\n{}1 1 202752 1\n2 1 405504 1 0\n",
        "ab".repeat(96)
    );
    let mut buf = Cursor::new(data.as_bytes());
    let (second, n, raw) = read_field(&mut buf, first).unwrap();
    assert_eq!((second.frame, n, raw), (1, 1, vec![0xab; 96]));
    let (third, n, raw) = read_field(&mut buf, second).unwrap();
    assert_eq!((third.frame, n, raw), (2, 0, vec![]));
    assert!(buf.fill_buf().unwrap().is_empty());
    for (old, new) in [
        ("0 0 0 1", "0 0 1 1"),
        ("202752 1 1", "202752 2 1"),
        ("202752 1 1", "202752 1 0"),
        ("1 1 202752", "2 1 202752"),
        ("abab", "ZZab"),
    ] {
        let changed = data.replacen(old, new, 1);
        assert!(read_field(&mut Cursor::new(changed), first).is_err());
    }
    data.truncate(30);
    assert!(read_field(&mut Cursor::new(data), first).is_err());
}
