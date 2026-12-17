use super::*;
use std::path::PathBuf;

#[test]
fn selected_machine_and_sound_board_files_keep_mame_search_order_and_private_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("first");
    let b = temp.path().join("second");
    let home = temp.path().join("home");
    fs::create_dir_all(a.join("pc9801rs")).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::create_dir(&home).unwrap();
    fs::write(a.join("pc9801rs/bios_rs.rom"), b"machine").unwrap();
    fs::write(a.join("pc9801rs/upd7220.bin"), b"video").unwrap();
    fs::write(b.join("upd7220.zip"), b"video-set").unwrap();
    fs::write(a.join("pc9801rs/notes"), b"unrelated").unwrap();
    fs::write(b.join("pc9801_26.zip"), b"board").unwrap();
    let roots = PathBuf::from(format!("{};{}", a.display(), b.display()));
    let (paths, data) = firmware(&roots, &home, "pc9801_26").unwrap();
    assert_eq!(
        paths,
        format!(
            "{};{}",
            home.join("roms-0").display(),
            home.join("roms-1").display()
        )
    );
    assert_eq!(data.as_array().unwrap().len(), 4);
    assert_eq!(data[0]["root_index"], 0);
    assert_eq!(data[1]["name"], "pc9801rs/upd7220.bin");
    assert_eq!(data[2]["name"], "upd7220.zip");
    assert_eq!(data[3]["name"], "pc9801_26.zip");
    assert!(!home.join("roms-0/pc9801rs/notes").exists());
    fs::write(a.join("pc9801rs/bios_rs.rom"), b"later").unwrap();
    assert_eq!(
        fs::read(home.join("roms-0/pc9801rs/bios_rs.rom")).unwrap(),
        b"machine"
    );
}
