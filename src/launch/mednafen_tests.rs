use super::*;
use crate::test_env::{lock_env, EnvGuard};
use serde_json::Value;

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(perms.mode() | 0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

#[test]
fn copy_run_binary_replaces_existing_copy() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("mednafen.exe");
    let runtime = dir.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let dst = runtime.join("mednafen.exe");
    std::fs::write(dir.path().join("SDL2.dll"), b"dependency").unwrap();
    std::fs::write(&src, b"new").unwrap();
    std::fs::write(&dst, b"old").unwrap();

    copy_run_binary(&src, &dst).unwrap();

    assert_eq!(std::fs::read(&dst).unwrap(), b"new");
    assert_eq!(std::fs::read(&src).unwrap(), b"new");
    assert_eq!(
        std::fs::read(runtime.join("SDL2.dll")).unwrap(),
        b"dependency"
    );
}

#[test]
fn repo_local_candidate_is_platform_native() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("adapters/mednafen/work/mednafen/src");
    std::fs::create_dir_all(&src).unwrap();
    let expected = src.join(default_binary_name());
    std::fs::write(&expected, b"fake mednafen").unwrap();
    #[cfg(unix)]
    make_executable(&expected);

    assert_eq!(repo_local_binary(dir.path()).unwrap(), expected);
}

#[cfg(windows)]
#[test]
fn default_install_candidates_include_windows_user_installs() {
    let _guard = lock_env();
    let _env = EnvGuard::new(&["LOCALAPPDATA"]);
    let base = PathBuf::from(r"C:\Users\alice\AppData\Local");
    std::env::set_var("LOCALAPPDATA", &base);

    let candidates = default_install_candidates();

    assert!(candidates.contains(&base.join("Programs/Mednafen/mednafen.exe")));
}

#[test]
fn run_copy_preserves_source_binary_name() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join(if cfg!(windows) {
        "mednafen.exe"
    } else {
        "mednafen"
    });
    let run_dir = dir.path().join("run");

    assert_eq!(
        run_binary_path(&src, &run_dir),
        run_dir.join(default_binary_name())
    );
}

#[test]
fn build_sidecar_binds_the_exact_mednafen_binary() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join(default_binary_name());
    std::fs::write(&binary, b"maintained mednafen").unwrap();
    let binary_sha256 = hex::encode(Sha256::digest(b"maintained mednafen"));
    let metadata = BuildMetadata {
        upstream: "https://example.invalid/mednafen.tar.xz".into(),
        upstream_revision: "1.2.3@sha256:archive".into(),
        patchset_sha256: "a".repeat(64),
        md_repeatable_conditions_sha256: None,
        binary_sha256,
    };
    std::fs::write(
        metadata_path(&binary),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();

    assert_eq!(read_build_metadata(&binary).unwrap(), Some(metadata));
}

#[test]
fn build_sidecar_rejects_a_replaced_binary() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join(default_binary_name());
    std::fs::write(&binary, b"first").unwrap();
    let metadata = BuildMetadata {
        upstream: "https://example.invalid/mednafen.tar.xz".into(),
        upstream_revision: "1.2.3@sha256:archive".into(),
        patchset_sha256: "a".repeat(64),
        md_repeatable_conditions_sha256: None,
        binary_sha256: hex::encode(Sha256::digest(b"first")),
    };
    std::fs::write(
        metadata_path(&binary),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();
    std::fs::write(&binary, b"replacement").unwrap();

    let error = read_build_metadata(&binary).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error.to_string().contains("binary_sha256 does not match"));
}

#[test]
fn pcfx_bios_resolution_rejects_wrong_hash_after_size_check() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_PCFX_BIOS", "EMUCAP_EMU_HOME"]);
    let dir = tempfile::tempdir().unwrap();
    let bios = dir.path().join("pcfx.rom");
    // The hash check is tested independently below; this fixture first proves the size gate.
    std::fs::write(&bios, vec![0u8; PCFX_BIOS_SIZE as usize]).unwrap();
    std::env::set_var("EMUCAP_PCFX_BIOS", &bios);

    let error = resolve_pcfx_bios().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error.to_string().contains("sha256="));
}

#[test]
fn pcfx_bios_resolution_rejects_relative_override_before_io() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_PCFX_BIOS"]);
    std::env::set_var("EMUCAP_PCFX_BIOS", "pcfx.rom");

    let error = resolve_pcfx_bios().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
}

#[test]
fn runtime_home_stages_known_firmware_without_reading_user_profile() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_EMU_HOME", "EMUCAP_MEDNAFEN_FIRMWARE", "HOME"]);
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("operator-firmware");
    let fake_user = dir.path().join("user");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(fake_user.join(".mednafen/firmware")).unwrap();
    std::fs::write(shared.join("sega_101.bin"), b"managed Saturn BIOS").unwrap();
    std::fs::write(
        fake_user.join(".mednafen/firmware/sega_101.bin"),
        b"user Saturn BIOS",
    )
    .unwrap();
    std::env::set_var("EMUCAP_EMU_HOME", dir.path().join("emucap"));
    std::env::set_var("EMUCAP_MEDNAFEN_FIRMWARE", &shared);
    std::env::set_var("HOME", &fake_user);

    let home = prepare_runtime_home(47800).unwrap();

    assert!(home.starts_with(dir.path().join("emucap/mednafen/47800/manual")));
    assert_eq!(
        std::fs::read(home.join("firmware/sega_101.bin")).unwrap(),
        b"managed Saturn BIOS"
    );
    assert_eq!(
        std::fs::read(fake_user.join(".mednafen/firmware/sega_101.bin")).unwrap(),
        b"user Saturn BIOS"
    );
}

#[test]
fn runtime_home_allows_an_absent_default_firmware_inventory() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_EMU_HOME", "EMUCAP_MEDNAFEN_FIRMWARE"]);
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("EMUCAP_EMU_HOME", dir.path().join("emucap"));
    std::env::remove_var("EMUCAP_MEDNAFEN_FIRMWARE");

    let home = prepare_runtime_home(47801).unwrap();

    assert!(home.join("firmware").is_dir());
}

#[test]
fn managed_runtime_home_stays_inside_its_prepared_generation() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_EMU_HOME"]);
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("EMUCAP_EMU_HOME", dir.path());
    let store = crate::live::runtime::RuntimeStore::discover().unwrap();
    let prepared = store.prepare(47802).unwrap();
    let failure = prepared.adapter_failure_path();
    let runtime = crate::launch::RuntimeEnv {
        launch_id: prepared.launch_id(),
        adapter_failure_path: &failure,
    };

    let home = managed_runtime_home(47802, runtime).unwrap();

    assert_eq!(home, prepared.generation_dir().join("emulators/mednafen"));
    assert!(!dir.path().join("mednafen").exists());
    prepared.abort().unwrap();
}

#[test]
fn successive_mednafen_homes_are_disjoint_without_deleting_prior_state() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_EMU_HOME", "EMUCAP_MEDNAFEN_FIRMWARE"]);
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("EMUCAP_EMU_HOME", dir.path().join("emucap"));
    std::env::remove_var("EMUCAP_MEDNAFEN_FIRMWARE");

    let ordinary = prepare_runtime_home(47804).unwrap();
    std::fs::create_dir_all(ordinary.join("sav")).unwrap();
    std::fs::write(ordinary.join("sav/ordinary.sav"), b"user progress").unwrap();
    let repeatable = prepare_runtime_home_for(47804, None).unwrap();
    std::fs::create_dir_all(repeatable.join("sav")).unwrap();
    std::fs::write(repeatable.join("sav/prior.sav"), b"discardable").unwrap();

    let refreshed = prepare_runtime_home_for(47804, None).unwrap();

    assert_ne!(ordinary, repeatable);
    assert_ne!(repeatable, refreshed);
    assert!(!refreshed.join("sav/prior.sav").exists());
    assert_eq!(
        std::fs::read(ordinary.join("sav/ordinary.sav")).unwrap(),
        b"user progress"
    );
}

#[test]
fn repeatable_md_profile_identity_matches_its_condition_record() {
    let bytes = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/adapters/mednafen/md-repeatable-profile.json"
    ));
    assert_eq!(
        hex::encode(Sha256::digest(bytes)),
        MD_SAVE_CONDITIONS_SHA256
    );
    assert_eq!(
        hex::encode(Sha256::digest(include_bytes!(
            "../../adapters/mednafen/md-repeatable-reset-profile.json"
        ))),
        md_repeatable_conditions(None)
    );
    let profile: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(profile["profile"], MD_REPEATABLE_PROFILE_ID);
    assert_eq!(profile["system"], "md");
    assert_eq!(
        profile["recording"]["origins"],
        serde_json::json!(["reset_release", "external_save_alignment"])
    );
    assert_eq!(profile["recording"]["requires_input_movie"], true);
}

#[test]
fn explicit_firmware_inventory_must_be_absolute_and_exist() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_EMU_HOME", "EMUCAP_MEDNAFEN_FIRMWARE"]);
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("EMUCAP_EMU_HOME", dir.path().join("emucap"));
    std::env::set_var("EMUCAP_MEDNAFEN_FIRMWARE", "relative-firmware");
    assert_eq!(
        prepare_runtime_home(47802).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );

    std::env::set_var(
        "EMUCAP_MEDNAFEN_FIRMWARE",
        dir.path().join("missing-firmware"),
    );
    assert_eq!(
        prepare_runtime_home(47802).unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[cfg(unix)]
#[test]
fn runtime_home_refuses_an_unsafe_managed_root() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_EMU_HOME", "EMUCAP_MEDNAFEN_FIRMWARE"]);
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("emucap");
    std::fs::create_dir(&base).unwrap();
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("EMUCAP_EMU_HOME", &base);
    std::env::remove_var("EMUCAP_MEDNAFEN_FIRMWARE");

    let error = prepare_runtime_home(47803).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
}

#[test]
fn saved_cue_binds_staged_track_bytes_and_implicit_sidecar() {
    use crate::content_identity::{
        identify_composite_content_for_adapter, stage_verified_composite_content,
    };
    let dir = tempfile::tempdir().unwrap();
    let cue = dir.path().join("disc.cue");
    std::fs::write(&cue, "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2352\n").unwrap();
    std::fs::write(dir.path().join("track.bin"), [1; 2352]).unwrap();
    let graph = identify_composite_content_for_adapter(&cue, Some("mednafen"))
        .unwrap()
        .unwrap();
    let stage = dir.path().join("generation");
    let staged = stage_verified_composite_content(&cue, "mednafen", &graph, &stage).unwrap();
    for module in ["ss", "pcfx"] {
        assert_eq!(
            saved_cue_digest(Some(module), &staged, Some(&graph)).unwrap(),
            graph.digest
        );
        assert_eq!(saved_cue_digest(Some(module), &staged, None).unwrap(), "");
    }
    assert_eq!(
        saved_cue_digest(Some("psx"), &staged, Some(&graph)).unwrap(),
        ""
    );
    // Generation copies are read-only. Present a second loader-visible graph with
    // the same CUE and track lengths but different bytes to the admission check.
    std::fs::write(dir.path().join("track.bin"), [2; 2352]).unwrap();
    assert!(saved_cue_digest(Some("ss"), &cue, Some(&graph)).is_err());
    assert_eq!(
        saved_cue_digest(Some("ss"), &staged, Some(&graph)).unwrap(),
        graph.digest
    );
    std::fs::write(dir.path().join("track.bin"), [1; 2352]).unwrap();
    std::fs::write(dir.path().join("disc.sbi"), b"SBI\0").unwrap();
    assert!(saved_cue_digest(Some("pcfx"), &cue, Some(&graph)).is_err());
}

#[test]
fn selected_saturn_bios_keeps_its_source_name_and_stages_an_independent_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("generation");
    let source = tmp.path().join("jp-test-rom.bin");
    std::fs::write(&source, [0; 8]).unwrap();
    assert!(stage_saturn_jp_bios(&source, &home).is_err());
    let image = vec![0x5a; 512 * 1024];
    std::fs::write(&source, &image).unwrap();
    let staged = stage_saturn_jp_bios(&source, &home).unwrap();
    assert_eq!(staged, home.join("firmware/selected-jp/jp-test-rom.bin"));
    std::fs::write(source, []).unwrap();
    assert_eq!(std::fs::read(staged).unwrap(), image);
}
