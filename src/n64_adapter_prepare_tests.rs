use super::*;
#[test]
fn rom_admission_bounds_actual_file_before_native_open() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("game.z64");
    std::fs::write(&path, b"rom").unwrap();
    assert_eq!(read_rom(&path).unwrap(), b"rom");
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(MAX_ROM_BYTES + 1).unwrap();
    assert!(matches!(
        read_rom(&path),
        Err(N64Error::Core {
            operation: "ROM_OPEN",
            code: 4
        })
    ));
    file.set_len(c_int::MAX as u64 + 1).unwrap();
    assert!(matches!(read_rom(&path), Err(N64Error::BadParams(_))));
    file.set_len(MAX_ROM_BYTES).unwrap();
    assert_eq!(read_rom(&path).unwrap().len() as u64, MAX_ROM_BYTES);
    assert!(read_rom(tmp.path()).is_err());
}
#[cfg(unix)]
#[test]
fn explicit_rom_symlinks_remain_supported_and_special_files_reject() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("game.z64");
    let link = tmp.path().join("selected.z64");
    std::fs::write(&target, b"explicit ROM").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(read_rom(&link).unwrap(), b"explicit ROM");
    let pipe = tmp.path().join("pipe");
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(read_rom(&pipe).is_err());
}

#[test]
fn managed_saves_require_a_new_directory_and_leave_existing_data_intact() {
    let home = tempfile::tempdir().unwrap();
    let saves = save_directory(home.path(), true).unwrap();
    assert!(saves.is_absolute());
    assert!(saves.read_dir().unwrap().next().is_none());
    let pak = saves.join("controller.mpk");
    std::fs::write(&pak, b"existing pak").unwrap();
    assert!(save_directory(home.path(), true).is_err());
    assert_eq!(save_directory(home.path(), false).unwrap(), saves);
    assert_eq!(std::fs::read(pak).unwrap(), b"existing pak");
}

#[test]
fn save_directory_rejects_paths_the_native_core_would_truncate() {
    let home = tempfile::tempdir().unwrap();
    let long = home.path().join("測".repeat(342));
    assert!(matches!(
        save_directory(&long, false),
        Err(N64Error::BadParams(_))
    ));
}

#[cfg(unix)]
#[test]
fn save_directory_rejects_lossy_native_paths() {
    use std::os::unix::ffi::OsStrExt;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(std::ffi::OsStr::from_bytes(b"\xff"));
    assert!(matches!(
        save_directory(&path, false),
        Err(N64Error::BadParams(_))
    ));
    assert!(!path.exists());
}
