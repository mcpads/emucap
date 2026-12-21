use super::*;

fn set_entry(root: &mut [u8], name: &[u8], right: u16) {
    root[2..4].copy_from_slice(&right.to_le_bytes());
    root[4..8].copy_from_slice(&35u32.to_le_bytes());
    root[8..12].copy_from_slice(&0x400u32.to_le_bytes());
    root[13] = name.len() as u8;
    root[14..14 + name.len()].copy_from_slice(name);
}
#[test]
fn hashes_whole_disc_and_extracts_exact_root_member() {
    let mut data = vec![0; 36 * 2048];
    let d = DESCRIPTOR as usize;
    data[d..d + 20].copy_from_slice(MAGIC);
    data[d + 2028..d + 2048].copy_from_slice(MAGIC);
    data[d + 20..d + 24].copy_from_slice(&33u32.to_le_bytes());
    data[d + 24..d + 28].copy_from_slice(&2048u32.to_le_bytes());
    set_entry(&mut data[33 * 2048..], b"DEFAULT.XBE", 0);
    data[35 * 2048] = 123;
    let f = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(f.path(), &data).unwrap();
    let digest = hex::encode(Sha256::digest(&data));
    let image = Image::read(f.path(), data.len() as u64, &digest).unwrap();
    assert_eq!(image.disc_offset, 35 * 2048);
    assert_eq!(image.xbe, &data[35 * 2048..35 * 2048 + 0x400]);
    data[2048] ^= 1;
    std::fs::write(f.path(), &data).unwrap();
    assert!(Image::read(f.path(), data.len() as u64, &digest).is_err());
}
#[test]
fn rejects_duplicate_root_entries_and_bad_children() {
    let mut root = vec![0; 64];
    set_entry(&mut root, b"default.xbe", 8);
    set_entry(&mut root[32..], b"DEFAULT.XBE", 0);
    assert!(executable(&root, 100000).is_err());
    set_entry(&mut root[32..], b"other", 8);
    assert!(executable(&root, 100000).is_err());
    set_entry(&mut root[32..], b"other", 1000);
    assert!(executable(&root, 100000).is_err());
}
