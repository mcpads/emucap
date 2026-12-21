use super::*;

#[test]
fn restored_rom_digest_binds_every_chunk_and_canonical_name() {
    let mut calls = 0;
    let mut read = |cmd: &str| {
        if cmd.starts_with("debug size") {
            let (_, _, size) = firmware_roms("msx2p")?
                .iter()
                .find(|(device, _, _)| cmd == format!("debug size {{{device}}}"))
                .unwrap();
            return Ok(size.to_string());
        }
        let (_, tail) = cmd.rsplit_once("} ").unwrap();
        let (offset, size) = tail.trim_end_matches(']').split_once(' ').unwrap();
        let offset: usize = offset.parse().unwrap();
        let size: usize = size.parse().unwrap();
        assert!(size <= 32768);
        calls += 1;
        Ok(hex::encode(vec![(offset / 32768) as u8; size]))
    };
    let actual = loaded_firmware_digest("msx2p", &mut read).unwrap();
    let expected: Vec<_> = firmware_roms("msx2p")
        .unwrap()
        .iter()
        .map(|&(_, name, size)| {
            let data: Vec<_> = (0..size).map(|i| (i / 32768) as u8).collect();
            crate::launch::openmsx::StagedFirmware {
                canonical_name: name.into(),
                sha1: hex::encode(Sha1::digest(data)),
                size,
            }
        })
        .collect();
    assert_eq!(actual, crate::launch::openmsx::firmware_digest(&expected));
    assert_eq!(calls, 77);
}

#[test]
fn invalid_restored_size_or_bytes_fail() {
    assert!(loaded_firmware_digest("msx1", |_| Ok("65536".into())).is_err());
    for payload in ["zz", "00"] {
        assert!(
            loaded_firmware_digest("msx1", |cmd| Ok(if cmd.starts_with("debug size") {
                "32768".into()
            } else {
                payload.into()
            }))
            .is_err()
        );
    }
    assert!(loaded_firmware_digest("other", |_| unreachable!()).is_err());
}
