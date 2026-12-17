use super::*;
use crate::cue;
use std::fs;

#[test]
fn checked_boot_block_uses_declared_track_offsets_and_bounds() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("test.cue");
    fs::write(
        &p,
        "FILE \"d.bin\" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:01\n",
    )
    .unwrap();
    let mut raw = vec![0u8; 5 * 2048];
    raw[2048..2063].copy_from_slice(b"PC-FX:Hu_CD-ROM");
    for (i, v) in [2u32, 2, 0x8000, 0x8002].into_iter().enumerate() {
        let n = 4096 + 32 + i * 4;
        raw[n..n + 4].copy_from_slice(&v.to_le_bytes());
    }
    raw[8192..8194].copy_from_slice(&[0x34, 0x12]);
    let data = d.path().join("d.bin");
    fs::write(&data, &raw).unwrap();
    let g = cue::mednafen_graph_identity(&p).unwrap();
    let expected = g.sha256.clone();
    let b = load(&p, &expected, g.size).unwrap();
    assert_eq!(b.entry, 0x8002);
    assert_eq!(b.word(0x8800), Some((8192, 0x1234)));
    assert!(b.word(0x9000).is_none());
    raw[4096 + 36] = 3;
    fs::write(&data, &raw).unwrap();
    assert!(load(&p, &expected, g.size).is_err());
    let g = cue::mednafen_graph_identity(&p).unwrap();
    assert!(load(&p, &g.sha256, g.size).is_err());
}

#[test]
fn ambiguous_data_tracks_and_invalid_index_are_rejected() {
    for cue in [
        "FILE a BINARY\nTRACK 01 MODE1/2352\nFILE b BINARY\nTRACK 02 MODE1/2048\nINDEX 01 00:00:00",
        "FILE a BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:75",
        "FILE a BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\nINDEX 01 00:00:05",
    ] {
        assert!(track(Path::new("test.cue"), cue.as_bytes()).is_err());
    }
}
