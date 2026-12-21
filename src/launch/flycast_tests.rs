use super::set_ini;
use crate::test_env::{lock_env, EnvGuard};
#[cfg(any(target_os = "macos", windows))]
use std::path::PathBuf;

#[cfg(unix)]
fn make_executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(perms.mode() | 0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

#[test]
fn set_ini_replaces_and_inserts_under_config() {
    let mut t = "[config]\naica.Volume = 100\nDynarec.Enabled = yes\n".to_string();
    super::set_ini(&mut t, "Dynarec.Enabled", "no"); // replace
    super::set_ini(&mut t, "Debug.GDBEnabled", "no"); // insert
    assert!(t.contains("Dynarec.Enabled = no"));
    assert!(!t.contains("Dynarec.Enabled = yes"));
    assert!(t.contains("Debug.GDBEnabled = no"));
    assert!(t.contains("aica.Volume = 100")); // preserved
}

#[test]
fn set_ini_adds_config_section_when_absent() {
    let mut t = String::new();
    set_ini(&mut t, "aica.Volume", "0");
    assert!(t.contains("[config]"));
    assert!(t.contains("aica.Volume = 0"));
}

#[test]
fn flycast_config_import_is_explicit_and_bounded() {
    let _guard = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_FLYCAST_CONFIG"]);
    std::env::remove_var("EMUCAP_FLYCAST_CONFIG");
    assert_eq!(super::imported_config().unwrap(), "");

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("emu.cfg");
    std::fs::write(&config, "[config]\nDreamcast.BiosPath = /bios\n").unwrap();
    std::env::set_var("EMUCAP_FLYCAST_CONFIG", &config);
    assert!(super::imported_config()
        .unwrap()
        .contains("Dreamcast.BiosPath"));

    let relative = std::path::PathBuf::from("relative-emu.cfg");
    std::env::set_var("EMUCAP_FLYCAST_CONFIG", relative);
    assert_eq!(
        super::imported_config().unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );

    let oversized = dir.path().join("oversized.cfg");
    std::fs::write(
        &oversized,
        vec![b'x'; super::MAX_IMPORTED_CONFIG_BYTES as usize + 1],
    )
    .unwrap();
    std::env::set_var("EMUCAP_FLYCAST_CONFIG", oversized);
    assert!(super::imported_config().is_err());
}

#[test]
fn runtime_binary_uses_emucap_owned_plain_exe_dir() {
    let src = tempfile::tempdir().unwrap();
    let iso = tempfile::tempdir().unwrap();
    let source_bin = src.path().join("Flycast.exe");
    let source_cfg = src.path().join("emu.cfg");
    std::fs::write(&source_bin, "fake flycast").unwrap();
    std::fs::write(&source_cfg, "[config]\naica.Volume = 100\n").unwrap();
    std::fs::write(src.path().join("SDL2.dll"), b"dependency").unwrap();
    std::fs::write(src.path().join("OPENGL32.DLL"), b"renderer").unwrap();
    std::fs::write(src.path().join("unrelated.txt"), b"private").unwrap();

    let prepared = super::prepare_runtime_binary(&source_bin, iso.path()).unwrap();

    assert_eq!(prepared.portable_dir, iso.path().join("portable"));
    assert_eq!(prepared.binary, iso.path().join("portable/Flycast.exe"));
    assert!(prepared.binary.is_file());
    assert_eq!(
        std::fs::read(prepared.portable_dir.join("SDL2.dll")).unwrap(),
        b"dependency"
    );
    assert_eq!(
        std::fs::read(prepared.portable_dir.join("OPENGL32.DLL")).unwrap(),
        b"renderer"
    );
    assert!(!prepared.portable_dir.join("unrelated.txt").exists());
    assert!(!prepared.portable_dir.join("emu.cfg").exists());
    assert_eq!(
        std::fs::read_to_string(&source_cfg).unwrap(),
        "[config]\naica.Volume = 100\n"
    );
    assert!(prepared.binary.starts_with(iso.path()));
}

#[cfg(unix)]
#[test]
fn runtime_binary_refuses_symlink_inside_portable_dir() {
    let outside = tempfile::tempdir().unwrap();
    let iso = tempfile::tempdir().unwrap();
    let target_bin = outside.path().join("flycast");
    std::fs::write(&target_bin, "user flycast").unwrap();
    make_executable(&target_bin);
    let portable_dir = iso.path().join("portable");
    std::fs::create_dir_all(&portable_dir).unwrap();
    let portable_link = portable_dir.join("flycast");
    std::os::unix::fs::symlink(&target_bin, &portable_link).unwrap();

    let err = super::prepare_runtime_binary(&portable_link, iso.path()).unwrap_err();

    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(std::fs::symlink_metadata(&portable_link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        std::fs::read_to_string(&target_bin).unwrap(),
        "user flycast"
    );
}

#[cfg(unix)]
#[test]
fn runtime_binary_refuses_symlinked_parent_inside_portable_dir() {
    let outside = tempfile::tempdir().unwrap();
    let iso = tempfile::tempdir().unwrap();
    let outside_portable = outside.path().join("portable-target");
    std::fs::create_dir_all(&outside_portable).unwrap();
    let target_bin = outside_portable.join("flycast");
    std::fs::write(&target_bin, "user flycast").unwrap();
    make_executable(&target_bin);
    let portable_link = iso.path().join("portable");
    std::os::unix::fs::symlink(&outside_portable, &portable_link).unwrap();
    let apparent_binary = portable_link.join("flycast");

    let err = super::prepare_runtime_binary(&apparent_binary, iso.path()).unwrap_err();

    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        std::fs::read_to_string(&target_bin).unwrap(),
        "user flycast"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn default_install_candidates_include_macos_app() {
    assert!(super::default_install_candidates().contains(&PathBuf::from(
        "/Applications/Flycast.app/Contents/MacOS/Flycast"
    )));
}

#[test]
fn resolve_binary_accepts_explicit_app_bundle_path() {
    let _guard = lock_env();
    let _env = EnvGuard::new(&["FLYCAST_APP"]);
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("Flycast.app");
    let binary = app.join("Contents/MacOS/Flycast");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, b"fake flycast").unwrap();
    #[cfg(unix)]
    make_executable(&binary);

    std::env::set_var("FLYCAST_APP", &app);
    let resolved = super::resolve_binary();

    assert_eq!(resolved, Some(binary));
}

#[cfg(windows)]
#[test]
fn default_install_candidates_include_windows_user_installs() {
    let _guard = lock_env();
    let _env = EnvGuard::new(&["LOCALAPPDATA"]);
    let base = PathBuf::from(r"C:\Users\alice\AppData\Local");
    std::env::set_var("LOCALAPPDATA", &base);

    let candidates = super::default_install_candidates();

    assert!(candidates.contains(&base.join("Programs/Flycast/Flycast.exe")));
}

#[test]
fn runtime_binary_copies_app_bundle_and_uses_inner_binary() {
    let src = tempfile::tempdir().unwrap();
    let iso = tempfile::tempdir().unwrap();
    let app = src.path().join("Flycast.app");
    let source_bin = app.join("Contents/MacOS/Flycast");
    let source_resource = app.join("Contents/Resources/icon.txt");
    std::fs::create_dir_all(source_bin.parent().unwrap()).unwrap();
    std::fs::create_dir_all(source_resource.parent().unwrap()).unwrap();
    std::fs::write(&source_bin, "fake flycast app").unwrap();
    std::fs::write(&source_resource, "resource").unwrap();

    let prepared = super::prepare_runtime_binary(&source_bin, iso.path()).unwrap();

    assert_eq!(
        prepared.binary,
        iso.path()
            .join("portable/Flycast.app/Contents/MacOS/Flycast")
    );
    assert!(iso
        .path()
        .join("portable/Flycast.app/Contents/Resources/icon.txt")
        .is_file());
    assert_eq!(
        std::fs::read_to_string(&source_bin).unwrap(),
        "fake flycast app"
    );
    assert_eq!(
        std::fs::read_to_string(&source_resource).unwrap(),
        "resource"
    );
}

#[test]
fn recording_stages_only_a_bound_single_file_and_rejects_mismatched_executable() {
    use crate::content_identity::hash_regular_file;
    use serde_json::json;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let exe = root.join("Flycast");
    let elf = root.join("demo.ELF");
    let unsupported = root.join("disc.gdi");
    let home = root.join("private");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(&elf, b"guest").unwrap();
    std::fs::write(&exe, b"host").unwrap();
    assert!(
        super::recording::stage(&exe, &exe, &elf, &home, false, false)
            .unwrap()
            .is_none()
    );
    let lock = include_str!("../../adapters/flycast/upstream.lock");
    let val = |prefix| {
        lock.lines()
            .find_map(|line| line.strip_prefix(prefix))
            .unwrap()
    };
    let sidecar = json!({"upstream":"flycast","commit":val("FLYCAST_COMMIT="),"patchset_sha256":val("FLYCAST_RECORDING_PATCHSET_SHA256="),"binary_sha256":hash_regular_file(&exe,64).unwrap().1});
    std::fs::write(
        exe.with_file_name("emucap-flycast-build.json"),
        sidecar.to_string(),
    )
    .unwrap();
    assert!(
        super::recording::stage(&exe, &exe, &unsupported, &home, false, false)
            .unwrap()
            .is_none()
    );
    let (file, identity) = super::recording::stage(&exe, &exe, &elf, &home, false, false)
        .unwrap()
        .unwrap();
    std::fs::write(&elf, b"new source").unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"guest");
    assert_eq!(
        identity["content"]["sha256"],
        hash_regular_file(&file, 64).unwrap().1
    );
    let selected = root.join("selected");
    std::fs::create_dir(&selected).unwrap();
    let (_, fixed) = super::recording::stage(&exe, &exe, &elf, &selected, true, false)
        .unwrap()
        .unwrap();
    assert_eq!(
        fixed["execution_profile"],
        serde_json::json!(super::instruction_recording_profile())
    );
    assert!(identity["execution_profile"].is_null());
    let has_saved_origin = |value: &serde_json::Value| {
        value["capability"]["origins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o == "external_save_alignment")
    };
    assert!(has_saved_origin(&fixed));
    assert!(!has_saved_origin(&identity));
    assert_eq!(
        fixed["capability"]["poll_replay"],
        "dreamcast_maple_pad0_replay_v1"
    );
    assert!(identity["capability"]["poll_replay"].is_null());
    for key in [
        "FLYCAST_RECORDING_PATCHSET_SHA256=",
        "FLYCAST_RECORDING_BLOCKING_SEND_PATCHSET_SHA256=",
        "FLYCAST_RECORDING_AICA_FIXED_PATCHSET_SHA256=",
        "FLYCAST_RECORDING_AICA_DMA_PATCHSET_SHA256=",
    ] {
        let mut host = sidecar.clone();
        host["patchset_sha256"] = val(key).into();
        std::fs::write(
            exe.with_file_name("emucap-flycast-build.json"),
            host.to_string(),
        )
        .unwrap();
        let run = root.join(key.trim_end_matches('='));
        std::fs::create_dir(&run).unwrap();
        let (_, mut candidate) = super::recording::stage(&exe, &exe, &elf, &run, true, false)
            .unwrap()
            .unwrap();
        let fixed_clock = !key.contains("_DMA_");
        assert_eq!(
            super::recording::select_aica(&mut candidate, true).is_ok(),
            fixed_clock
        );
        if fixed_clock {
            assert_eq!(
                candidate["execution_profile"],
                json!(super::aica_repeatable_profile())
            );
        }
    }
    let package = root.join("relocated");
    let packaged = package.join("Flycast.app/Contents/MacOS/Flycast");
    std::fs::create_dir_all(packaged.parent().unwrap()).unwrap();
    std::fs::copy(&exe, &packaged).unwrap();
    std::fs::write(
        package.join("emucap-flycast-build.json"),
        sidecar.to_string(),
    )
    .unwrap();
    let (_, mut candidate) =
        super::recording::stage(&packaged, &packaged, &elf, &package, true, false)
            .unwrap()
            .unwrap();
    super::recording::select_aica(&mut candidate, true).unwrap();
    let mut saved_host = sidecar.clone();
    saved_host["patchset_sha256"] = val("FLYCAST_RECORDING_SAVED_PATCHSET_SHA256=").into();
    std::fs::write(
        exe.with_file_name("emucap-flycast-build.json"),
        saved_host.to_string(),
    )
    .unwrap();
    let previous = root.join("previous-marked-host");
    std::fs::create_dir(&previous).unwrap();
    let (_, marked_only) = super::recording::stage(&exe, &exe, &elf, &previous, true, false)
        .unwrap()
        .unwrap();
    assert!(has_saved_origin(&marked_only));
    assert!(marked_only["capability"]["poll_replay"].is_null());
    let mut old = sidecar.clone();
    old["patchset_sha256"] = val("FLYCAST_RECORDING_LEGACY_PATCHSET_SHA256=").into();
    std::fs::write(
        exe.with_file_name("emucap-flycast-build.json"),
        old.to_string(),
    )
    .unwrap();
    let legacy = root.join("legacy");
    std::fs::create_dir(&legacy).unwrap();
    assert!(super::recording::stage(&exe, &exe, &elf, &legacy, true, false).is_err());
    let (_, compatible) = super::recording::stage(&exe, &exe, &elf, &legacy, false, false)
        .unwrap()
        .unwrap();
    assert!(!has_saved_origin(&compatible));
    std::fs::write(&exe, b"stale host").unwrap();
    assert!(super::recording::stage(&exe, &exe, &elf, &home, false, false).is_err());
}
