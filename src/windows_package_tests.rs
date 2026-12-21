use super::*;
use serde_json::{json, Value};

fn member(path: &Path) -> Value {
    let (_, sha256, bytes) = hash_regular_file(path, 128).unwrap();
    json!({ "sha256": sha256, "bytes": bytes })
}

fn manifest(root: &Path, adapter: &str, executable: &str, files: Value) {
    fs::write(
        root.join("NATIVE-PACKAGE.json"),
        json!({
            "adapter": adapter,
            "target": "windows-x86_64",
            "executable": executable,
            "files": files
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn private_np2kai_core_brings_only_the_declared_pthread() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let core = root.join("np2kai_libretro.dll");
    let pthread = root.join("libwinpthread-1.dll");
    let out = root.join("runtime");
    fs::create_dir(&out).unwrap();
    fs::write(&core, b"core").unwrap();
    fs::write(&pthread, b"threads").unwrap();
    let staged = out.join(core.file_name().unwrap());
    let library = out.join(pthread.file_name().unwrap());
    fs::copy(&core, &staged).unwrap();
    stage_np2kai(&core, &staged).unwrap();
    assert!(!library.exists());
    let mut files = json!({"np2kai_libretro.dll": member(&core), "other.dll": member(&pthread)});
    manifest(root, "np2kai", "np2kai_libretro.dll", files.clone());
    stage_np2kai(&core, &staged).unwrap();
    assert!(!library.exists());
    files["libwinpthread-1.dll"] = member(&pthread);
    manifest(root, "np2kai", "np2kai_libretro.dll", files);
    fs::write(&staged, b"bad!").unwrap();
    assert!(stage_np2kai(&core, &staged).is_err());
    fs::copy(&core, &staged).unwrap();
    fs::write(&pthread, b"changed").unwrap();
    assert!(stage_np2kai(&core, &staged).is_err());
    assert!(!library.exists());
    fs::write(&pthread, b"threads").unwrap();
    stage_np2kai(&core, &staged).unwrap();
    assert_eq!(fs::read(&library).unwrap(), b"threads");
    assert!(stage_np2kai(&core, &staged).is_err());
    assert!(fs::metadata(&library).unwrap().permissions().readonly());
    assert!(!out.join("other.dll").exists());
}

#[test]
fn mupen_selects_the_declared_sdl_from_its_own_package() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join("SDL3.dll");
    let core = root.join("mupen64plus.dll");
    fs::write(&core, b"core").unwrap();
    fs::write(&path, b"library").unwrap();
    assert!(mupen_sdl3(root, &core).unwrap().is_none());
    let mut files = json!({"mupen64plus.dll":member(&core)});
    manifest(root, "mupen64plus", "mupen64plus.dll", files.clone());
    assert!(mupen_sdl3(root, &core).unwrap().is_none());
    files["SDL3.dll"] = member(&path);
    manifest(root, "other", "mupen64plus.dll", files.clone());
    assert!(mupen_sdl3(root, &core).is_err());
    manifest(root, "mupen64plus", "mupen64plus.dll", files);
    assert_eq!(mupen_sdl3(root, &core).unwrap().unwrap(), path);
    fs::write(&path, b"changed").unwrap();
    assert!(mupen_sdl3(root, &core).is_err());
    fs::remove_file(&path).unwrap();
    assert!(mupen_sdl3(root, &core).is_err());
}

#[cfg(unix)]
#[test]
fn packaged_dependency_does_not_follow_a_file_link() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let library = root.join("actual.dll");
    let core = root.join("mupen64plus.dll");
    fs::write(&library, b"lib").unwrap();
    fs::write(&core, b"core").unwrap();
    manifest(
        root,
        "mupen64plus",
        "mupen64plus.dll",
        json!({"mupen64plus.dll":member(&core),"SDL3.dll":member(&library)}),
    );
    std::os::unix::fs::symlink("actual.dll", root.join("SDL3.dll")).unwrap();
    assert!(mupen_sdl3(root, &core).is_err());
}
