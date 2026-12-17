use super::*;
use std::path::Path;

fn portable(root: &Path) -> PreparedPortable {
    PreparedPortable {
        binary: root.join("Mesen"),
        settings: root.join("settings.json"),
        home: root.to_path_buf(),
    }
}

#[test]
fn battery_is_placed_under_the_content_stem() {
    let root = tempfile::tempdir().unwrap();
    place(&portable(root.path()), "/roms/My Game.sfc", b"save").unwrap();
    assert_eq!(
        std::fs::read(root.path().join("Saves/My Game.srm")).unwrap(),
        b"save"
    );
    place(&portable(root.path()), "/roms/My Game.sfc", b"next").unwrap();
    assert_eq!(
        std::fs::read(root.path().join("Saves/My Game.srm")).unwrap(),
        b"next"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_battery_directory_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), root.path().join("Saves")).unwrap();
    assert!(place(&portable(root.path()), "game.sfc", b"save").is_err());
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}
