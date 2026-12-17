use super::*;
use std::fs;

#[test]
fn checked_ip_uses_big_endian_cached_and_cache_through_words() {
    let tmp = tempfile::tempdir().unwrap();
    let cue = tmp.path().join("boot.cue");
    fs::write(
        &cue,
        "FILE \"disc.bin\" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n",
    )
    .unwrap();
    let mut image = vec![0u8; 4096];
    image[..16].copy_from_slice(b"SEGA SEGASATURN ");
    image[0xe0..0xe4].copy_from_slice(&0x802u32.to_be_bytes());
    image[2048..2050].copy_from_slice(&[0x12, 0x34]);
    let path = tmp.path().join("disc.bin");
    fs::write(&path, &image).unwrap();
    let g = cue::mednafen_graph_identity(&cue).unwrap();
    let boot = load(&cue, &g.sha256, g.size).unwrap();
    for pc in [0x06002800, 0x26002800] {
        assert_eq!(boot.word(pc), Some((2048, 0x1234)));
    }
    for pc in [0x06002802, 0xc6002800, 0x06001ffe] {
        assert_eq!(boot.word(pc), None);
    }
    image[0xe0..0xe4].copy_from_slice(&0x8002u32.to_be_bytes());
    fs::write(&path, &image).unwrap();
    assert!(load(&cue, &g.sha256, g.size).is_err());
    let g = cue::mednafen_graph_identity(&cue).unwrap();
    assert!(load(&cue, &g.sha256, g.size).is_err());
}
#[test]
fn shared_audio_requires_a_nonoverlapping_index() {
    let begin = "FILE d.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\nTRACK 02 AUDIO\n";
    assert!(first_track(Path::new("d.cue"), begin.as_bytes()).is_err());
    for (index, valid) in [
        ("INDEX 01 00:00:15", false),
        ("INDEX 01 00:00:16", true),
        ("INDEX 01 00:01:00\nINDEX 01 00:01:01", false),
    ] {
        assert_eq!(
            first_track(Path::new("d.cue"), format!("{begin}{index}").as_bytes()).is_ok(),
            valid
        );
    }
}
