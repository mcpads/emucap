use super::*;

#[test]
fn battery_is_placed_under_the_content_stem() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("sav");
    place(&directory, "/roms/My Game.md", "sav", b"save").unwrap();
    assert_eq!(
        std::fs::read(directory.join("My Game.sav")).unwrap(),
        b"save"
    );
    place(&directory, "/roms/My Game.md", "sav", b"next").unwrap();
    assert_eq!(
        std::fs::read(directory.join("My Game.sav")).unwrap(),
        b"next"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_battery_directory_and_non_file_sources_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), root.path().join("sav")).unwrap();
    assert!(place(&root.path().join("sav"), "game.md", "sav", b"save").is_err());
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    assert!(read(root.path()).is_err());
    assert!(read(&root.path().join("absent.sav")).is_err());
}
