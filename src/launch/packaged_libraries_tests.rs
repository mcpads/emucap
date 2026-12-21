use super::*;
use serde_json::{json, Value};
use std::os::unix::fs::symlink;

fn put(root: &Path, name: &str, bytes: &[u8]) -> Value {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    let (_, sha256, bytes) = hash_regular_file(&path, u64::MAX).unwrap();
    json!({"sha256": sha256, "bytes": bytes})
}

fn manifest(root: &Path, adapter: &str, files: Value) {
    fs::write(
        root.join("NATIVE-PACKAGE.json"),
        json!({"adapter":adapter, "files":files}).to_string(),
    )
    .unwrap();
}

#[test]
fn isolated_flycast_preserves_packaged_loader_paths_and_ignores_unlisted_files() {
    let package = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let root = package.path();
    let app = "Flycast.app/Contents/MacOS/Flycast";
    let lib = "lib/libpng16.16.dylib";
    manifest(
        root,
        "flycast",
        json!({
            (app): put(root, app, b"binary"),
            (lib): put(root, lib, b"png"),
        }),
    );
    put(root, "lib/unlisted.dylib", b"foreign");
    let runtime =
        crate::launch::flycast::prepare_runtime_binary(&root.join(app), home.path()).unwrap();
    let loader = runtime.binary.parent().unwrap();
    assert_eq!(
        fs::read(loader.join("../../../lib/libpng16.16.dylib")).unwrap(),
        b"png"
    );
    assert!(!runtime.portable_dir.join("lib/unlisted.dylib").exists());
    fs::write(runtime.portable_dir.join(lib), b"changed").unwrap();
    assert_eq!(fs::read(root.join(lib)).unwrap(), b"png");
}

#[test]
fn runtime_and_gui_directories_share_the_package_library_level() {
    for (adapter, name, staged) in [
        ("mesen2", "runtime/Mesen", "portable/Mesen"),
        (
            "dolphin",
            "runtime/dolphin-emu-nogui",
            "runtime/dolphin-emu-nogui",
        ),
        (
            "dolphin",
            "gui/DolphinQt.app/Contents/MacOS/DolphinQt",
            "runtime/DolphinQt.app/Contents/MacOS/DolphinQt",
        ),
        ("flycast", "flycast", "flycast"),
        ("mednafen", "mednafen", "mednafen"),
        ("np2kai", "np2kai_libretro.so", "np2kai_libretro.so"),
    ] {
        let package = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let (root, dst) = (package.path(), home.path());
        let file = "lib/Qt.framework/Versions/A/Qt";
        let link = "lib/Qt.framework/Qt";
        let target = "Versions/A/Qt";
        manifest(
            root,
            adapter,
            json!({
                (name): put(root, name, b"bin"),
                (file): put(root, file, b"lib"),
                (link): {"symlink":target}
            }),
        );
        symlink(target, root.join(link)).unwrap();
        put(dst, staged, b"bin");
        stage(adapter, &root.join(name), &dst.join(staged), dst).unwrap();
        assert_eq!(fs::read(dst.join(link)).unwrap(), b"lib");
        assert_eq!(fs::read_link(dst.join(link)).unwrap(), Path::new(target));
    }
}

#[test]
fn ordinary_build_does_not_import_neighboring_libraries() {
    let tree = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    put(tree.path(), "flycast", b"bin");
    put(tree.path(), "lib/unrelated.so", b"unrelated");
    let runtime =
        crate::launch::flycast::prepare_runtime_binary(&tree.path().join("flycast"), home.path())
            .unwrap();
    assert!(!runtime.portable_dir.join("lib").exists());
}

#[test]
fn mismatched_or_escaping_payload_does_not_replace_existing_libraries() {
    let package = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (root, dst) = (package.path(), home.path());
    let src = root.join("flycast");
    let bin = dst.join("flycast");
    let identity = put(root, "flycast", b"bin");
    put(dst, "flycast", b"bin");
    put(dst, "lib/old", b"keep");
    let library = put(root, "lib/main", b"data");
    let verify = || stage("flycast", &src, &bin, dst);
    manifest(root, "other", json!({"flycast":identity}));
    assert!(verify().is_err());
    manifest(root, "flycast", json!({"flycast":library}));
    assert!(verify().is_err());
    manifest(
        root,
        "flycast",
        json!({"flycast":identity,"lib/main":library}),
    );
    fs::write(root.join("lib/main"), b"oops").unwrap();
    assert!(verify().is_err());
    fs::remove_file(root.join("lib/main")).unwrap();
    assert!(verify().is_err());
    put(root, "outside", b"data");
    symlink("../outside", root.join("lib/main")).unwrap();
    assert!(verify().is_err());
    manifest(
        root,
        "flycast",
        json!({"flycast":identity,"lib/main":{"symlink":"../outside"}}),
    );
    assert!(verify().is_err());
    manifest(
        root,
        "flycast",
        json!({"flycast":identity,"lib/../outside":library}),
    );
    assert!(verify().is_err());
    assert!(!dst.join("outside").exists());
    assert_eq!(fs::read(dst.join("lib/old")).unwrap(), b"keep");
    assert_eq!(fs::read_dir(dst).unwrap().count(), 2);
}
