use super::*;
use crate::args::{LaunchExecutionProfileArgs, Pc98BackendArgs, Pc98SoundBoardArgs};
#[cfg(unix)]
use emucap::live::continuity::{ContinuitySnapshot, RuntimeBinding, RuntimeBindingState};
use emucap::live::link::{Capabilities, LinkError};
#[cfg(unix)]
use emucap::live::runtime::LeaseView;
use sha2::{Digest, Sha256};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn cue_marker_scan_does_not_read_any_indirect_reference() {
    let root = tempfile::tempdir().unwrap();
    let cue_dir = root.path().join("disc");
    std::fs::create_dir(&cue_dir).unwrap();
    std::fs::write(cue_dir.join("track.bin"), b"PLAYSTATION").unwrap();
    let cue = cue_dir.join("disc.cue");
    std::fs::write(&cue, "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2352\n").unwrap();

    let markers = content_markers(cue.to_str());

    assert_eq!(markers["markers"], serde_json::json!([]));
    assert_eq!(markers["scanned_files"], serde_json::json!([]));
}

#[cfg(unix)]
#[test]
fn marker_scan_does_not_follow_a_selected_file_symlink() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target.bin");
    let selected = directory.path().join("selected.bin");
    std::fs::write(&target, b"SEGA SEGASATURN").unwrap();
    symlink(&target, &selected).unwrap();

    let markers = content_markers(selected.to_str());
    assert_eq!(markers["markers"], serde_json::json!([]));
    assert_eq!(markers["scanned_files"], serde_json::json!([]));
}

#[cfg(unix)]
fn test_runtime_binding(port: u16) -> RuntimeBinding {
    let current_launch_id = emucap::live::runtime::RuntimeStore::discover()
        .unwrap()
        .read_current(port)
        .ok()
        .flatten()
        .map(|current| current.launch_id);
    RuntimeBinding {
        state: if current_launch_id.is_some() {
            RuntimeBindingState::Bound
        } else {
            RuntimeBindingState::Unobserved
        },
        current_launch_id: current_launch_id.clone(),
        live_launch_id: current_launch_id,
        reason: "test link follows the current runtime generation".into(),
    }
}

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvRestore {
    fn new(keys: &[&'static str]) -> Self {
        Self(
            keys.iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect(),
        )
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(perms.mode() | 0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn write_mesen_sidecar(binary: &Path) {
    let root = find_repo_root().expect("repo root");
    let lock = std::fs::read_to_string(root.join("adapters/mesen2/upstream.lock")).unwrap();
    let value = |key: &str| {
        lock.lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .unwrap()
            .to_string()
    };
    let sidecar = serde_json::json!({
        "upstream": value("MESEN_REPO"),
        "tag": value("MESEN_TAG"),
        "commit": value("MESEN_COMMIT"),
        "host_api": value("MESEN_HOST_API").parse::<u32>().unwrap(),
        "patchset_sha256": value("MESEN_PATCHSET_SHA256"),
        "binary_sha256": hex::encode(Sha256::digest(std::fs::read(binary).unwrap())),
    });
    std::fs::write(
        mesen_launch::build_metadata_path(binary),
        serde_json::to_vec(&sidecar).unwrap(),
    )
    .unwrap();
}

fn write_dolphin_sidecar(binary: &Path) {
    let root = find_repo_root().expect("repo root");
    let lock = std::fs::read_to_string(root.join("adapters/dolphin/upstream.lock")).unwrap();
    let value = |key: &str| {
        lock.lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .unwrap()
            .to_string()
    };
    let sidecar = serde_json::json!({
        "upstream": value("DOLPHIN_REPO"),
        "commit": value("DOLPHIN_COMMIT"),
        "host_api": value("DOLPHIN_HOST_API").parse::<u32>().unwrap(),
        "patchset_sha256": value("DOLPHIN_PATCHSET_SHA256"),
    });
    std::fs::write(
        dolphin_launch::build_metadata_path(binary),
        serde_json::to_vec(&sidecar).unwrap(),
    )
    .unwrap();
}

#[test]
fn adapter_logs_live_under_the_exact_runtime_generation() {
    let _lock = env_lock();
    let _env = EnvRestore::new(&["EMUCAP_EMU_HOME"]);
    let temp = tempfile::tempdir().unwrap();
    std::env::set_var("EMUCAP_EMU_HOME", temp.path());
    let store = emucap::live::runtime::RuntimeStore::new(temp.path().join("sessions"));
    let prepared = store.prepare(47911).unwrap();
    let failure = prepared.adapter_failure_path();
    let runtime = emucap::launch::RuntimeEnv {
        launch_id: prepared.launch_id(),
        adapter_failure_path: &failure,
    };
    let cases = [
        ("mesen2", "mesen.log"),
        ("flycast", "flycast.log"),
        ("mame-pc98", "mame-pc98.log"),
        ("mednafen", "mednafen.log"),
        ("ppsspp", "ppsspp.log"),
        ("dolphin", "dolphin.log"),
    ];
    for (_, file) in cases {
        let path = adapter_log_path(47911, runtime, file).unwrap();
        assert_eq!(path, prepared.generation_dir().join(file));
    }
}

#[test]
fn mednafen_precondition_accepts_platform_native_repo_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("adapters/mednafen/work/mednafen/src");
    std::fs::create_dir_all(&src).unwrap();
    let binary_name = if cfg!(windows) {
        "mednafen.exe"
    } else {
        "mednafen"
    };
    let binary = src.join(binary_name);
    std::fs::write(&binary, b"fake mednafen").unwrap();

    let precondition = mednafen_binary_precondition_from(tmp.path(), Some((binary, false)));

    assert_eq!(precondition["available"], true);
    assert_eq!(precondition["source"], "repo_build");
    assert!(precondition["path"]
        .as_str()
        .is_some_and(|p| Path::new(p).ends_with(Path::new("src").join(binary_name))));
}

#[test]
fn mednafen_build_required_respects_resolved_binary() {
    let paths = serde_json::json!({
        "adapters": {
            "mednafen": {
                "build": "/repo/adapters/mednafen/build.sh"
            },
            "flycast": {
                "build": "/repo/adapters/flycast/build.sh"
            },
            "mame_pc98": {
                "build": "/repo/adapters/mame-pc98/build.sh"
            }
        }
    });

    let available =
        build_required_precondition("mednafen", &paths, &serde_json::json!({"available": true}));
    let missing =
        build_required_precondition("mednafen", &paths, &serde_json::json!({"available": false}));

    assert!(available.is_null());
    assert!(missing.as_str().is_some_and(|s| s.contains("MEDNAFEN_BIN")
        && s.contains("default install")
        && s.contains("PATH")));
}

#[test]
fn build_required_respects_existing_flycast_and_mame_binaries() {
    let paths = serde_json::json!({
        "adapters": {
            "mesen2": {
                "build": "/repo/adapters/mesen2/build.sh"
            },
            "flycast": {
                "build": "/repo/adapters/flycast/build.sh"
            },
            "mame_pc98": {
                "build": "/repo/adapters/mame-pc98/build.sh"
            }
        }
    });

    for adapter in ["mesen2", "flycast", "mame_pc98"] {
        let available =
            build_required_precondition(adapter, &paths, &serde_json::json!({"available": true}));
        assert!(available.is_null(), "{adapter}");
    }

    let mesen_missing =
        build_required_precondition("mesen2", &paths, &serde_json::json!({"available": false}));
    assert!(mesen_missing
        .as_str()
        .is_some_and(|s| s.contains("pinned compatible Mesen")));

    let flycast_missing =
        build_required_precondition("flycast", &paths, &serde_json::json!({"available": false}));
    assert!(flycast_missing
        .as_str()
        .is_some_and(|s| s.contains("FLYCAST_APP")
            && s.contains("default install")
            && s.contains("PATH")));

    let mame_missing = build_required_precondition(
        "mame_pc98",
        &paths,
        &serde_json::json!({"available": false}),
    );
    assert!(mame_missing.as_str().is_some_and(|s| s.contains("MAME_BIN")
        && s.contains("default install")
        && s.contains("PATH")));
}

#[test]
fn default_install_preconditions_report_default_source() {
    if let Some(path) = mesen_launch::default_install_candidates()
        .into_iter()
        .next()
    {
        let precondition = mesen_binary_precondition_from(Path::new("/repo"), Some(path));
        assert_eq!(precondition["source"], "default_install");
    }

    if let Some(path) = flycast_launch::default_install_candidates()
        .into_iter()
        .next()
    {
        let precondition = flycast_binary_precondition_from(Some(path));
        assert_eq!(precondition["source"], "default_install");
    }

    if let Some(path) = mame_launch::default_install_candidates().into_iter().next() {
        let precondition = mame_binary_precondition_from(Path::new("/repo"), Some(path));
        assert_eq!(precondition["source"], "default_install");
    }
}

#[test]
fn app_bundle_env_preconditions_report_env_source() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let mesen_app = dir.path().join("Mesen.app");
    let mesen_bin = mesen_app.join("Contents/MacOS/Mesen");
    let flycast_app = dir.path().join("Flycast.app");
    let flycast_bin = flycast_app.join("Contents/MacOS/Flycast");
    std::fs::create_dir_all(mesen_bin.parent().unwrap()).unwrap();
    std::fs::create_dir_all(flycast_bin.parent().unwrap()).unwrap();

    let old_mesen = std::env::var_os("MESEN_BIN");
    let old_flycast = std::env::var_os("FLYCAST_APP");
    std::env::set_var("MESEN_BIN", &mesen_app);
    std::env::set_var("FLYCAST_APP", &flycast_app);

    let mesen = mesen_binary_precondition_from(dir.path(), Some(mesen_bin));
    let flycast = flycast_binary_precondition_from(Some(flycast_bin));

    match old_mesen {
        Some(v) => std::env::set_var("MESEN_BIN", v),
        None => std::env::remove_var("MESEN_BIN"),
    }
    match old_flycast {
        Some(v) => std::env::set_var("FLYCAST_APP", v),
        None => std::env::remove_var("FLYCAST_APP"),
    }

    assert_eq!(mesen["source"], "MESEN_BIN");
    assert_eq!(flycast["source"], "FLYCAST_APP");
}

#[test]
fn launch_plan_exposes_only_the_mcp_launcher() {
    let plan = make_launch_plan(
        Some(47805),
        &LaunchPlanArgs {
            content_path: Some("/tmp/game.iso".into()),
            system: Some("ps2".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["adapter"], "pcsx2");
    assert_eq!(plan["preferred_launcher"]["tool"], "launch");
    assert!(plan.get("legacy_fallback").is_none());
    assert!(plan.get("legacy_fallback_launcher").is_none());
    assert!(plan.get("legacy_fallback_argv").is_none());
    assert!(plan.get("legacy_fallback_command").is_none());
    assert!(plan.get("runtime_paths").is_none());
}

#[test]
fn mame_bridge_precondition_reports_selected_bridge_errors() {
    let _guard = env_lock();
    let old = std::env::var_os("EMUCAP_PC98_BRIDGE");
    std::env::set_var("EMUCAP_PC98_BRIDGE", "bogus");

    let precondition = mame_bridge_precondition(Path::new("/repo"));

    match old {
        Some(v) => std::env::set_var("EMUCAP_PC98_BRIDGE", v),
        None => std::env::remove_var("EMUCAP_PC98_BRIDGE"),
    }

    assert_eq!(precondition["available"], false);
    assert!(precondition["error"]
        .as_str()
        .is_some_and(|s| s.contains("EMUCAP_PC98_BRIDGE")));
}

#[test]
fn unavailable_bridge_becomes_launch_blocker() {
    let mut blockers = launch_blockers(true, &serde_json::json!({"available": true}));
    push_unavailable_precondition(
        &mut blockers,
        "mame_pc98 bridge",
        &serde_json::json!({"available": false}),
    );

    assert_eq!(blockers, vec!["mame_pc98 bridge is unavailable"]);
}

#[test]
fn infer_system_does_not_guess_ambiguous_disc_media() {
    let tmp = tempfile::tempdir().unwrap();
    let cue = tmp.path().join("game.cue");
    std::fs::write(&cue, "FILE \"track01.bin\" BINARY\n  TRACK 01 MODE1/2352\n").unwrap();
    let inferred = infer_system(cue.to_str(), None);
    assert_eq!(inferred["system"], serde_json::Value::Null);
    assert_eq!(inferred["confidence"], "ambiguous_media");
    assert_eq!(inferred["needs_user_input"], true);
    assert!(inferred["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("pce")));
    assert!(inferred["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("pcfx")));
    // PSP also boots from .iso — registering it must not silently drop it from the ambiguous set
    // (guessing it without header evidence would be just as wrong as guessing saturn/psx/pce/md).
    assert!(inferred["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("psp")));
    assert!(inferred["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("ps2")));
    assert!(inferred["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("gamecube")));
    assert!(inferred["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("wii")));
    assert!(inferred["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("xbox")));
}

#[test]
fn infer_system_maps_xiso_but_keeps_iso_explicit_for_original_xbox() {
    let xiso = infer_system(Some("/tmp/game.xiso"), None);
    assert_eq!(xiso["system"], "xbox");
    assert_eq!(xiso["confidence"], "extension");
    for alias in ["xbox", "original-xbox", "ogxbox"] {
        let explicit = infer_system(None, Some(alias));
        assert_eq!(explicit["system"], "xbox", "alias {alias}");
        assert_eq!(explicit["confidence"], "explicit");
    }
    assert_eq!(adapter_for_system("xbox"), ("xemu", None));

    let iso = infer_system(Some("/tmp/game.iso"), None);
    assert_eq!(iso["system"], serde_json::Value::Null);
    assert_eq!(iso["confidence"], "ambiguous_media");
}

#[test]
fn launch_plan_for_xbox_makes_hidden_audio_an_explicit_choice() {
    let plan = make_launch_plan(
        Some(47800),
        &LaunchPlanArgs {
            content_path: Some("/tmp/game.iso".into()),
            system: Some("xbox".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["adapter"], "xemu");
    assert_eq!(plan["preferred_launcher"]["args"]["display"], false);
    assert_eq!(plan["preferred_launcher"]["args"]["sound"], false);
    assert_eq!(plan["sound_contract"]["supported"], true);
    assert_eq!(plan["sound_contract"]["default"], false);
    assert_eq!(plan["sound_contract"]["independent_of_display"], true);
    assert_eq!(
        plan["sound_contract"]["enable_with"],
        "launch(..., sound:true)"
    );
}

#[test]
fn pcfx_requires_explicit_system_and_routes_to_mednafen() {
    for alias in ["pcfx", "pc-fx"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "pcfx", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit");
    }
    assert_eq!(adapter_for_system("pcfx"), ("mednafen", Some("pcfx")));
}

#[test]
fn infer_system_and_aliases_map_neo_geo_pocket_roms() {
    for extension in ["ngp", "ngpc", "ngc", "npc"] {
        let inferred = infer_system(Some(&format!("/tmp/game.{extension}")), None);
        assert_eq!(inferred["system"], "ngp", "extension .{extension}");
        assert_eq!(inferred["confidence"], "extension");
        assert_eq!(inferred["needs_user_input"], false);
    }
    for alias in [
        "ngp",
        "ngpc",
        "neo-geo-pocket",
        "neo-geo-pocket-color",
        "neogeo_pocket_color",
    ] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "ngp", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit");
    }
    assert_eq!(adapter_for_system("ngp"), ("mednafen", Some("ngp")));
}

#[test]
fn infer_system_maps_dolphin_specific_extensions() {
    for (ext, expected) in [("gcm", "gamecube"), ("wbfs", "wii")] {
        let inferred = infer_system(Some(&format!("/tmp/game.{ext}")), None);
        assert_eq!(inferred["system"], expected, "extension .{ext}");
        assert_eq!(inferred["confidence"], "extension", "extension .{ext}");
        assert_eq!(inferred["needs_user_input"], false, "extension .{ext}");
    }
}

#[test]
fn infer_system_uses_gamecube_and_wii_disc_magic() {
    for (offset, magic, expected) in [
        (0x1c, [0xc2, 0x33, 0x9f, 0x3d], "gamecube"),
        (0x18, [0x5d, 0x1c, 0x9e, 0xa3], "wii"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("game.iso");
        let mut data = vec![0u8; 0x40];
        data[offset..offset + magic.len()].copy_from_slice(&magic);
        std::fs::write(&image, data).unwrap();

        let inferred = infer_system(image.to_str(), None);
        assert_eq!(inferred["system"], expected);
        assert_eq!(inferred["confidence"], "header");
        assert_eq!(inferred["needs_user_input"], false);
    }
}

#[test]
fn normalize_system_accepts_dolphin_aliases() {
    for (alias, expected) in [
        ("gc", "gamecube"),
        ("ngc", "gamecube"),
        ("game-cube", "gamecube"),
        ("nintendo-wii", "wii"),
    ] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], expected, "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit", "alias {alias}");
    }
}

#[test]
fn infer_system_and_aliases_map_n64_cartridges() {
    for extension in ["z64", "n64", "v64"] {
        let inferred = infer_system(Some(&format!("/tmp/game.{extension}")), None);
        assert_eq!(inferred["system"], "n64", "extension .{extension}");
        assert_eq!(inferred["confidence"], "extension");
        assert_eq!(inferred["needs_user_input"], false);
    }
    for alias in ["n64", "nintendo64", "nintendo-64"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "n64", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit");
    }
}

#[test]
fn infer_system_maps_msx_specific_cartridges_but_not_generic_rom() {
    for extension in ["mx1", "mx2"] {
        let inferred = infer_system(Some(&format!("/tmp/game.{extension}")), None);
        assert_eq!(inferred["system"], "msx", "extension .{extension}");
        assert_eq!(inferred["confidence"], "extension");
        assert_eq!(inferred["needs_user_input"], false);
    }
    for alias in ["msx", "msx2+", "msx2plus", "openmsx"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "msx", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit");
    }
    for machine in ["msx1", "msx2", "msx2p"] {
        let inferred = infer_system(None, Some(machine));
        assert_eq!(inferred["system"], machine);
        assert_eq!(inferred["confidence"], "explicit");
        assert_eq!(adapter_for_system(machine), ("openmsx", None));
    }
    let turbo_r = infer_system(None, Some("msxtr"));
    assert_eq!(turbo_r["system"], serde_json::Value::Null);
    assert_eq!(turbo_r["needs_user_input"], true);
    let generic = infer_system(Some("/tmp/game.rom"), None);
    assert_eq!(generic["system"], serde_json::Value::Null);
    assert_eq!(generic["needs_user_input"], true);
    assert_eq!(adapter_for_system("msx"), ("openmsx", None));
}

#[test]
fn normalize_system_requires_an_explicit_neogeo_family() {
    for alias in ["neogeo_mvs", "neo-geo-mvs", "neogeo-mvs", "mvs"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "neogeo_mvs", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit", "alias {alias}");
    }
    for alias in ["neogeo_aes", "neo-geo-aes", "neogeo-aes", "aes"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "neogeo_aes", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit", "alias {alias}");
    }
    for alias in ["neogeo_cd", "neo-geo-cd", "neogeo-cd", "ngcd"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "neogeo_cd", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit", "alias {alias}");
    }
    let ambiguous = infer_system(None, Some("neogeo"));
    assert_eq!(ambiguous["system"], serde_json::Value::Null);
    assert_eq!(ambiguous["needs_user_input"], true);
}

#[test]
fn launch_plan_for_neogeo_aes_requires_software_list_media_and_aes_bios() {
    let plan = make_launch_plan(
        Some(47805),
        &LaunchPlanArgs {
            content_path: Some("/tmp/mslug2.zip".into()),
            system: Some("neogeo_aes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "neogeo_aes");
    assert_eq!(plan["adapter"], "mame_neogeo");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "neogeo_aes");
    assert!(plan["preconditions"]["bios_required"]
        .as_str()
        .unwrap()
        .contains("aes.zip"));

    let inferred = infer_system(Some("/tmp/mslug2.zip"), None);
    assert_eq!(inferred["system"], serde_json::Value::Null);
    assert_eq!(inferred["needs_user_input"], true);
}

#[test]
fn launch_plan_for_neogeo_cd_requires_explicit_cue_and_cdz_bios() {
    let plan = make_launch_plan(
        Some(47805),
        &LaunchPlanArgs {
            content_path: Some("/tmp/disc.cue".into()),
            system: Some("neogeo_cd".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "neogeo_cd");
    assert_eq!(plan["adapter"], "mame_neogeo");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "neogeo_cd");
    assert!(plan["preconditions"]["bios_required"]
        .as_str()
        .unwrap()
        .contains("neocdz.zip"));

    let inferred = infer_system(Some("/tmp/disc.cue"), None);
    assert_eq!(inferred["system"], serde_json::Value::Null);
    assert_eq!(inferred["needs_user_input"], true);
}

#[test]
fn dolphin_precondition_requires_matching_build_sidecar() {
    let tmp = tempfile::tempdir().unwrap();
    let binary = tmp.path().join(if cfg!(windows) {
        "Dolphin.exe"
    } else {
        "dolphin-emu-nogui"
    });
    std::fs::write(&binary, b"fake dolphin").unwrap();
    make_executable(&binary);

    let missing = dolphin_binary_precondition_from(tmp.path(), false, Some(binary.clone()));
    assert_eq!(missing["available"], false);
    assert_eq!(missing["kind"], "dolphin-patch-required");

    write_dolphin_sidecar(&binary);
    let compatible = dolphin_binary_precondition_from(
        &find_repo_root().expect("repo root"),
        false,
        Some(binary),
    );
    assert_eq!(compatible["available"], true);
    assert_eq!(
        compatible["host_api"],
        serde_json::json!(dolphin_launch::REQUIRED_HOST_API)
    );
}

#[test]
fn infer_system_uses_psp_game_header_in_iso() {
    // PSP UMD ISOs are ISO9660 with a "PSP GAME" System Identifier at the Primary Volume
    // Descriptor (LBA 16 = byte offset 0x8000, field offset 8). A plain .iso extension alone is ambiguous
    // (shared with Saturn/PSX/PCE/MD/Dreamcast), so this header disambiguates it like the existing
    // Saturn/PSX/PCE/MD marker checks.
    let tmp = tempfile::tempdir().unwrap();
    let iso = tmp.path().join("game.iso");
    let mut data = vec![0u8; 0x8100];
    data[0x8008..0x8008 + 8].copy_from_slice(b"PSP GAME");
    std::fs::write(&iso, data).unwrap();

    let inferred = infer_system(iso.to_str(), None);
    assert_eq!(inferred["system"], "psp");
    assert_eq!(inferred["confidence"], "header");
    assert_eq!(inferred["needs_user_input"], false);
}

#[test]
fn infer_system_maps_psp_cso_and_pbp_extensions() {
    for ext in ["cso", "pbp"] {
        let inferred = infer_system(Some(&format!("/tmp/game.{ext}")), None);
        assert_eq!(inferred["system"], "psp", "extension .{ext}");
        assert_eq!(inferred["confidence"], "extension", "extension .{ext}");
        assert_eq!(inferred["needs_user_input"], false, "extension .{ext}");
    }
}

#[test]
fn normalize_system_accepts_psp_aliases() {
    for alias in ["psp", "ppsspp", "playstation-portable"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "psp", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit", "alias {alias}");
    }
}

#[test]
fn infer_system_uses_ps2_boot2_from_iso9660_system_cnf() {
    const SECTOR: usize = 2048;
    let tmp = tempfile::tempdir().unwrap();
    let iso = tmp.path().join("game.iso");
    let mut image = vec![0u8; 24 * SECTOR];
    let descriptor = &mut image[16 * SECTOR..17 * SECTOR];
    descriptor[0] = 1;
    descriptor[1..6].copy_from_slice(b"CD001");
    let root = &mut descriptor[156..190];
    root[0] = 34;
    root[2..6].copy_from_slice(&20u32.to_le_bytes());
    root[10..14].copy_from_slice(&(SECTOR as u32).to_le_bytes());
    root[32] = 1;

    let name = b"SYSTEM.CNF;1";
    let record = &mut image[20 * SECTOR..20 * SECTOR + 46];
    record[0] = 46;
    record[2..6].copy_from_slice(&21u32.to_le_bytes());
    let system_cnf = b"BOOT2 = cdrom0:\\SLPM_000.00;1\r\nVER = 1.00\r\n";
    record[10..14].copy_from_slice(&(system_cnf.len() as u32).to_le_bytes());
    record[32] = name.len() as u8;
    record[33..33 + name.len()].copy_from_slice(name);
    image[21 * SECTOR..21 * SECTOR + system_cnf.len()].copy_from_slice(system_cnf);
    std::fs::write(&iso, image).unwrap();

    assert_eq!(
        read_iso9660_system_cnf(&iso).as_deref(),
        Some(system_cnf.as_slice())
    );
    let inferred = infer_system(iso.to_str(), None);
    assert_eq!(inferred["system"], "ps2");
    assert_eq!(inferred["confidence"], "filesystem");
    assert_eq!(inferred["needs_user_input"], false);
}

#[test]
fn normalize_system_accepts_ps2_aliases() {
    for alias in ["ps2", "pcsx2", "playstation2", "playstation-2"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "ps2", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit", "alias {alias}");
    }
}

#[test]
fn infer_system_does_not_read_cue_tracks_before_system_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let cue = tmp.path().join("game.cue");
    let bin = tmp.path().join("track01.bin");
    let mut data = vec![0; 0x40];
    data[0x10..0x1f].copy_from_slice(b"SEGA SEGASATURN");
    std::fs::write(&bin, data).unwrap();
    std::fs::write(&cue, "FILE \"track01.bin\" BINARY\n  TRACK 01 MODE1/2352\n").unwrap();

    let inferred = infer_system(cue.to_str(), None);
    assert_eq!(inferred["system"], serde_json::Value::Null);
    assert_eq!(inferred["confidence"], "ambiguous_media");
    assert_eq!(inferred["needs_user_input"], true);
    assert_eq!(inferred["markers"]["scanned_files"], serde_json::json!([]));
}

#[test]
fn infer_system_uses_megadrive_header_in_bin() {
    let tmp = tempfile::tempdir().unwrap();
    let rom = tmp.path().join("game.bin");
    let mut data = vec![0; 0x140];
    data[0x100..0x10f].copy_from_slice(b"SEGA MEGA DRIVE");
    std::fs::write(&rom, data).unwrap();

    let inferred = infer_system(rom.to_str(), None);
    assert_eq!(inferred["system"], "md");
    assert_eq!(inferred["confidence"], "header");
    assert_eq!(inferred["needs_user_input"], false);
}

#[test]
fn infer_system_maps_gameboy_family_extensions() {
    for (ext, expected) in [("gb", "gb"), ("gbc", "gbc"), ("gba", "gba")] {
        let inferred = infer_system(Some(&format!("/tmp/game.{ext}")), None);
        assert_eq!(inferred["system"], expected, "extension .{ext}");
        assert_eq!(inferred["confidence"], "extension", "extension .{ext}");
        assert_eq!(inferred["needs_user_input"], false, "extension .{ext}");
    }
}

#[test]
fn infer_system_maps_nes_extension() {
    let inferred = infer_system(Some("/tmp/game.nes"), None);
    assert_eq!(inferred["system"], "nes");
    assert_eq!(inferred["confidence"], "extension");
    assert_eq!(inferred["needs_user_input"], false);
}

#[test]
fn normalize_system_accepts_nes_aliases() {
    for alias in ["nes", "nintendo", "famicom", "fc"] {
        let inferred = infer_system(None, Some(alias));
        assert_eq!(inferred["system"], "nes", "alias {alias}");
        assert_eq!(inferred["confidence"], "explicit", "alias {alias}");
    }
}

#[test]
fn launch_plan_without_content_requests_only_the_content_path() {
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: None,
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );

    assert_eq!(plan["ready_to_launch"], false);
    assert_eq!(plan["next_action"]["kind"], "resolve_input");
    assert_eq!(
        plan["next_action"]["required_input"],
        serde_json::json!(["content_path"])
    );
    assert_eq!(
        plan["next_action"]["then_call"]["arguments_from"],
        serde_json::json!(["content_path", "system?"])
    );
}

#[test]
fn launch_plan_with_ambiguous_media_preserves_content_and_requests_system() {
    let content_path = "/tmp/game.cue";
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some(content_path.into()),
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );

    assert_eq!(plan["ready_to_launch"], false);
    assert_eq!(plan["next_action"]["kind"], "resolve_input");
    assert_eq!(
        plan["next_action"]["required_input"],
        serde_json::json!(["system"])
    );
    assert_eq!(
        plan["next_action"]["then_call"]["arguments"]["content_path"],
        content_path
    );
    assert_eq!(
        plan["next_action"]["then_call"]["arguments_from"],
        serde_json::json!(["system"])
    );
}

#[test]
fn launch_plan_blocks_a_cue_graph_that_escapes_its_directory() {
    let root = tempfile::tempdir().unwrap();
    let disc = root.path().join("disc");
    std::fs::create_dir(&disc).unwrap();
    std::fs::write(root.path().join("outside.bin"), b"track").unwrap();
    let cue = disc.join("disc.cue");
    std::fs::write(&cue, "FILE \"../outside.bin\" BINARY\n").unwrap();
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some(cue.display().to_string()),
            system: Some("saturn".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ready_to_launch"], false);
    assert!(!plan["launch_blockers"].as_array().unwrap().is_empty());
}

#[test]
fn launch_plan_blocks_a_gdi_graph_that_escapes_its_directory() {
    let root = tempfile::tempdir().unwrap();
    let disc = root.path().join("disc");
    std::fs::create_dir(&disc).unwrap();
    for name in ["track02.raw", "track03.bin"] {
        std::fs::write(disc.join(name), vec![0_u8; 4704]).unwrap();
    }
    let gdi = disc.join("disc.gdi");
    std::fs::write(
        &gdi,
        "3\n1 0 4 2352 ../../etc/passwd 0\n2 450 0 2352 track02.raw 0\n3 45000 4 2352 track03.bin 0\n",
    )
    .unwrap();
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some(gdi.display().to_string()),
            system: Some("dc".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ready_to_launch"], false);
    assert!(!plan["launch_blockers"].as_array().unwrap().is_empty());
}

#[test]
fn launch_plan_reviews_indirect_members_before_checking_their_files() {
    let directory = tempfile::tempdir().unwrap();
    let cue = directory.path().join("disc.cue");
    std::fs::write(&cue, "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2352\n").unwrap();
    let first = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some(cue.display().to_string()),
            system: Some("saturn".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );

    assert_eq!(first["indirect_media"]["state"], "review_required");
    assert_eq!(first["next_action"]["kind"], "review_input");
    assert_eq!(
        first["next_action"]["review"]["newly_declared"],
        serde_json::json!(["disc.sbi", "track.bin"])
    );
    assert!(!directory.path().join("track.bin").exists());

    let approval = serde_json::from_value(
        first["next_action"]["then_call"]["arguments"]["indirect_media_approval"].clone(),
    )
    .unwrap();
    std::fs::write(directory.path().join("track.bin"), b"track").unwrap();
    let second = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some(cue.display().to_string()),
            system: Some("saturn".into()),
            pc98_backend: None,
            indirect_media_approval: Some(approval),
        },
    );
    assert_eq!(second["indirect_media"]["state"], "approved");
    assert!(second["preferred_launcher"]["args"]
        .get("indirect_media_approval")
        .is_some());
    assert_ne!(second["next_action"]["kind"], "review_input");
}

#[test]
fn launch_plan_with_explicit_system_and_no_content_preserves_system() {
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: None,
            system: Some("nes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );

    assert_eq!(plan["ready_to_launch"], false);
    assert_eq!(plan["next_action"]["kind"], "resolve_input");
    assert_eq!(
        plan["next_action"]["required_input"],
        serde_json::json!(["content_path"])
    );
    assert_eq!(
        plan["next_action"]["then_call"]["arguments"]["system"],
        "nes"
    );
}

#[test]
fn launch_plan_for_nes_uses_mesen2_and_nes_entry() {
    // NES routes to emucap-nes.lua (6502/2A03) on the mesen2 adapter with no force_module.
    // Extension inference needs no binary/header evidence.
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some("/tmp/game.nes".into()),
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "nes");
    assert_eq!(plan["adapter"], "mesen2");
    assert_eq!(plan["force_module"], serde_json::Value::Null);
    assert_eq!(plan["preferred_launcher"]["tool"], "launch");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "nes");
    assert_eq!(plan["button_hint"]["system"], "nes");
}

#[test]
fn launch_plan_for_gameboy_family_uses_mesen2_and_gb_entry() {
    // GB/GBC route to the shared emucap-gb.lua (SM83); GBA to emucap-gba.lua (ARM7). All three ride
    // the mesen2 adapter with no force_module. Extension inference needs no binary/header evidence.
    for (ext, expected) in [("gb", "gb"), ("gbc", "gbc"), ("gba", "gba")] {
        let plan = make_launch_plan(
            Some(47804),
            &LaunchPlanArgs {
                content_path: Some(format!("/tmp/game.{ext}")),
                system: None,
                pc98_backend: None,
                indirect_media_approval: None,
            },
        );
        assert_eq!(plan["ok"], true, ".{ext}");
        assert_eq!(plan["system"], expected, ".{ext}");
        assert_eq!(plan["adapter"], "mesen2", ".{ext}");
        assert_eq!(
            plan["start_frozen_contract"]["repeatable_initial_conditions"],
            ext != "gba",
            ".{ext}"
        );
        assert_eq!(plan["force_module"], serde_json::Value::Null, ".{ext}");
        assert_eq!(
            plan["preferred_launcher"]["args"]["system"], expected,
            ".{ext}"
        );
        assert_eq!(
            plan["button_hint"]["system"],
            expected_button_system(expected),
            ".{ext}"
        );
        assert!(plan["environment_defaults"]
            .get("EMUCAP_MESEN_LUA")
            .is_none());
    }
}

#[test]
fn mesen_plans_offer_headless_across_all_entries() {
    for ext in ["sfc", "nes", "gb", "gbc", "gba", "gg", "sms"] {
        let plan = make_launch_plan(
            Some(47804),
            &LaunchPlanArgs {
                content_path: Some(format!("/fixtures/game.{ext}")),
                system: None,
                pc98_backend: None,
                indirect_media_approval: None,
            },
        );
        assert_eq!(plan["adapter"], "mesen2", ".{ext}");
        assert_eq!(plan["preferred_launcher"]["args"]["display"], false);
        assert_eq!(plan["sound_contract"]["independent_of_display"], true);
        let contract = plan["headless_contract"].as_str().unwrap();
        assert!(contract.contains("display:false") && contract.contains("display:true"));
    }
}

#[test]
fn mesen_admits_only_the_native_mode_requested_and_defaults_to_visible() {
    for display in [None, Some(true), Some(false)] {
        let headless = display == Some(false);
        let status = |value| serde_json::json!({"launch_start":{"headless":value}});
        assert_eq!(mesen_display_ready(&status(headless), display), Ok(true));
        assert!(mesen_display_ready(&status(!headless), display).is_err());
        assert!(mesen_display_ready(&serde_json::json!({}), display).is_err());
        assert!(mesen_display_ready(
            &serde_json::json!({"launch_start":{"headless":"false"}}),
            display
        )
        .is_err());
    }
}

fn expected_button_system(system: &str) -> &'static str {
    match system {
        "gba" => "gba",
        _ => "gb", // gb and gbc share the gb button hint
    }
}

#[test]
fn launch_plan_for_md_uses_mednafen_force_module() {
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some("/tmp/game.md".into()),
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "md");
    assert_eq!(plan["adapter"], "mednafen");
    assert_eq!(plan["force_module"], "md");
    assert_eq!(plan["preferred_launcher"]["tool"], "launch");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "md");
    assert_eq!(plan["button_hint"]["system"], "md");
    assert_eq!(
        plan["start_frozen_contract"]["repeatable_initial_conditions"],
        true
    );
}

#[test]
fn launch_plan_blocks_missing_content_even_with_binary() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake_mesen = tmp
        .path()
        .join(if cfg!(windows) { "Mesen.exe" } else { "Mesen" });
    std::fs::write(&fake_mesen, b"fake").unwrap();
    make_executable(&fake_mesen);
    write_mesen_sidecar(&fake_mesen);
    let old = std::env::var_os("MESEN_BIN");
    std::env::set_var("MESEN_BIN", &fake_mesen);

    let missing = tmp.path().join("missing.sfc");
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some(missing.display().to_string()),
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );

    match old {
        Some(v) => std::env::set_var("MESEN_BIN", v),
        None => std::env::remove_var("MESEN_BIN"),
    }

    assert_eq!(plan["ok"], true);
    assert_eq!(plan["content_exists"], false);
    assert_eq!(plan["ready_to_launch"], false);
    assert_eq!(plan["next_action"]["kind"], "resolve_preconditions");
    assert_eq!(
        plan["next_action"]["blockers"], plan["launch_blockers"],
        "the agent action must preserve the exact blockers it has to resolve"
    );
    assert_eq!(
        plan["next_action"]["then_call"]["arguments"]["content_path"],
        missing.display().to_string()
    );
    assert!(plan["launch_blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("content_path does not exist")));
}

#[test]
fn launch_plan_ready_when_content_and_binary_exist() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake_mesen = tmp
        .path()
        .join(if cfg!(windows) { "Mesen.exe" } else { "Mesen" });
    let rom = tmp.path().join("game.sfc");
    std::fs::write(&fake_mesen, b"fake").unwrap();
    make_executable(&fake_mesen);
    write_mesen_sidecar(&fake_mesen);
    std::fs::write(&rom, b"fake snes rom").unwrap();
    let old = std::env::var_os("MESEN_BIN");
    std::env::set_var("MESEN_BIN", &fake_mesen);

    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some(rom.display().to_string()),
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );

    match old {
        Some(v) => std::env::set_var("MESEN_BIN", v),
        None => std::env::remove_var("MESEN_BIN"),
    }

    assert_eq!(plan["ok"], true);
    assert_eq!(plan["content_exists"], true);
    assert_eq!(
        plan["preconditions"]["adapter_binary"]["available"], true,
        "{plan}"
    );
    assert_eq!(plan["ready_to_launch"], true);
    assert!(plan["launch_blockers"].as_array().unwrap().is_empty());
    assert_eq!(plan["next_action"]["kind"], "call_tool");
    assert_eq!(plan["next_action"]["tool"], "status");
    assert_eq!(
        plan["next_action"]["require"]["path"],
        "/task_entry/accepts_new_content"
    );
    assert_eq!(plan["next_action"]["require"]["equals"], true);
    assert_eq!(plan["next_action"]["then_call"]["tool"], "launch");
    assert_eq!(
        plan["next_action"]["then_call"]["arguments_from"],
        "/preferred_launcher/args"
    );
    assert_eq!(plan["next_action"]["after_call"]["tool"], "status");
}

#[test]
fn launch_plan_task_entry_blocker_overrides_local_readiness_and_preserves_replan_input() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake_mesen = tmp
        .path()
        .join(if cfg!(windows) { "Mesen.exe" } else { "Mesen" });
    let rom = tmp.path().join("game.sfc");
    std::fs::write(&fake_mesen, b"fake").unwrap();
    make_executable(&fake_mesen);
    write_mesen_sidecar(&fake_mesen);
    std::fs::write(&rom, b"fake snes rom").unwrap();
    let old = std::env::var_os("MESEN_BIN");
    std::env::set_var("MESEN_BIN", &fake_mesen);
    let args = LaunchPlanArgs {
        content_path: Some(rom.display().to_string()),
        system: None,
        pc98_backend: None,
        indirect_media_approval: None,
    };
    let mut plan = make_launch_plan(Some(47804), &args);
    match old {
        Some(value) => std::env::set_var("MESEN_BIN", value),
        None => std::env::remove_var("MESEN_BIN"),
    }
    assert_eq!(plan["ready_to_launch"], true);

    apply_task_entry_transition(
        &mut plan,
        &args,
        &serde_json::json!({
            "entry": {
                "state": "transition_blocked",
                "reason": "lease_unknown",
                "primary_action": {
                    "kind": "call_tool",
                    "tool": "status",
                    "arguments": {}
                }
            }
        }),
    );

    assert_eq!(plan["local_preconditions_ready"], true);
    assert_eq!(plan["ready_to_launch"], false);
    assert_eq!(plan["transition"]["state"], "transition_blocked");
    assert_eq!(plan["transition"]["reason"], "lease_unknown");
    assert_eq!(plan["next_action"]["kind"], "call_tool");
    assert_eq!(plan["next_action"]["tool"], "status");
    assert_eq!(plan["transition"]["then_call"]["tool"], "launch_plan");
    assert_eq!(
        plan["transition"]["then_call"]["arguments"]["content_path"],
        rom.display().to_string()
    );
    assert!(
        plan["transition"]["then_call"]["arguments"]
            .get("system")
            .is_none(),
        "an unresolved optional system must not become a required or guessed argument"
    );
}

#[test]
fn launch_plan_preserved_failure_action_overrides_local_planning() {
    let args = LaunchPlanArgs {
        content_path: Some("/tmp/game.sfc".into()),
        system: Some("snes".into()),
        pc98_backend: None,
        indirect_media_approval: None,
    };
    let mut plan = serde_json::json!({
        "ready_to_launch": true,
        "next_action": {
            "kind": "call_tool",
            "tool": "status"
        }
    });
    apply_task_entry_transition(
        &mut plan,
        &args,
        &serde_json::json!({
            "entry": {
                "state": "inspect_failure",
                "reason": "preserved_failure",
                "primary_action": {
                    "kind": "call_tool",
                    "tool": "get_failure_context",
                    "arguments": {}
                }
            }
        }),
    );

    assert_eq!(plan["ready_to_launch"], false);
    assert_eq!(plan["next_action"]["tool"], "get_failure_context");
    assert_eq!(
        plan["transition"]["then_call"]["arguments"],
        serde_json::json!({
            "content_path": "/tmp/game.sfc",
            "system": "snes"
        })
    );
}

#[test]
fn launch_plan_for_explicit_md_accepts_ambiguous_bin() {
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some("/tmp/game.bin".into()),
            system: Some("genesis".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "md");
    assert_eq!(plan["force_module"], "md");
    assert_eq!(plan["inference"]["confidence"], "explicit");
    assert_eq!(plan["preferred_launcher"]["args"]["sound"], false);
    assert_eq!(plan["sound_contract"]["supported"], true);
    assert_eq!(plan["sound_contract"]["default"], false);
    assert_eq!(plan["sound_contract"]["independent_of_display"], true);
    assert_eq!(
        plan["sound_contract"]["enable_with"],
        "launch(..., sound:true)"
    );
}

#[test]
fn launch_plan_for_pc98_uses_repo_launcher_and_headless_contract() {
    let plan = make_launch_plan(
        Some(47803),
        &LaunchPlanArgs {
            content_path: Some("/tmp/game.hdi".into()),
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "pc98");
    assert_eq!(plan["adapter"], "mame_pc98");
    assert_eq!(plan["preferred_launcher"]["tool"], "launch");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "pc98");
    assert_eq!(plan["preferred_launcher"]["args"]["sound"], false);
    assert_eq!(
        plan["preferred_launcher"]["args"]["pc98_sound_board"],
        serde_json::Value::Null
    );
    assert_eq!(plan["sound_contract"]["supported"], true);
    assert_eq!(plan["sound_contract"]["default"], false);
    assert_eq!(plan["sound_contract"]["independent_of_display"], true);
    assert_eq!(
        plan["sound_contract"]["hardware_requirement"]["argument"],
        "pc98_sound_board"
    );
    assert_eq!(
        plan["sound_contract"]["hardware_requirement"]["choices"],
        serde_json::json!(["pc9801_26", "pc9801_86"])
    );
    assert_eq!(
        plan["sound_contract"]["hardware_requirement"]["independent_of_host_output"],
        true
    );
    assert_eq!(plan["environment_defaults"]["MAME_CBUS0"]["default"], "");
    assert!(plan["headless_contract"]
        .as_str()
        .unwrap()
        .contains("headless by default"));
    assert!(plan["headless_contract"]
        .as_str()
        .unwrap()
        .contains("display:true"));
    assert!(plan["headless_contract"]
        .as_str()
        .unwrap()
        .contains("cbus:0"));
}

#[test]
fn launch_plan_for_neogeo_mvs_uses_dedicated_adapter_without_zip_inference() {
    let plan = make_launch_plan(
        Some(47803),
        &LaunchPlanArgs {
            content_path: Some("/tmp/mslug.zip".into()),
            system: Some("neogeo_mvs".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "neogeo_mvs");
    assert_eq!(plan["adapter"], "mame_neogeo");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "neogeo_mvs");
    assert!(plan["preconditions"]["bios_required"]
        .as_str()
        .unwrap()
        .contains("neogeo.zip"));

    let inferred = infer_system(Some("/tmp/mslug.zip"), None);
    assert_eq!(inferred["system"], serde_json::Value::Null);
}

#[test]
fn launch_plan_for_n64_uses_native_mupen64plus_adapter() {
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some("/tmp/test.v64".into()),
            system: Some("n64".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "n64");
    assert_eq!(plan["adapter"], "mupen64plus");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "n64");
    assert_eq!(
        plan["preconditions"]["bios_required"],
        serde_json::Value::Null
    );
    assert!(plan["headless_contract"]
        .as_str()
        .unwrap()
        .contains("headless by default"));
    assert!(plan["headless_contract"]
        .as_str()
        .unwrap()
        .contains("Both modes load the pinned Rice renderer"));
}

#[test]
fn launch_plan_for_saturn_declares_isolated_firmware_and_controlled_start() {
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some("/tmp/test.cue".into()),
            system: Some("saturn".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );

    assert_eq!(plan["adapter"], "mednafen");
    assert!(plan["preconditions"]["bios_required"]
        .as_str()
        .unwrap()
        .contains("EMUCAP_MEDNAFEN_FIRMWARE"));
    assert!(
        plan["environment_defaults"]["EMUCAP_MEDNAFEN_FIRMWARE"]["default"]
            .as_str()
            .unwrap()
            .contains("firmware")
    );
    assert!(plan["headless_contract"]
        .as_str()
        .unwrap()
        .contains("does not read or change ~/.mednafen"));
    assert_eq!(plan["start_frozen_contract"]["supported"], true);
    assert_eq!(
        plan["start_frozen_contract"]["boundary"],
        "pre_first_instruction"
    );
    assert_eq!(
        plan["start_frozen_contract"]["repeatable_initial_conditions"],
        false
    );
}

#[test]
fn launch_plan_for_msx_uses_stock_openmsx_bridge() {
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some("/tmp/test.rom".into()),
            system: Some("msx".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "msx");
    assert_eq!(plan["adapter"], "openmsx");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "msx");
    assert_eq!(
        plan["preconditions"]["bios_required"],
        serde_json::Value::Null
    );
}

#[test]
fn launch_plan_for_real_msx_machine_requires_operator_firmware() {
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some("/tmp/test.dsk".into()),
            system: Some("msx2".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["system"], "msx2");
    assert_eq!(plan["adapter"], "openmsx");
    assert!(plan["preconditions"]["bios_required"]
        .as_str()
        .unwrap()
        .contains("EMUCAP_OPENMSX_FIRMWARE"));
}

#[test]
fn pc98_display_selects_visible_mame_launch() {
    let args = LaunchArgs {
        content_path: "/tmp/game.hdi".into(),
        content_path2: None,
        xbox_snapshot_hdd: None,
        system: Some("pc98".into()),
        pc98_backend: None,
        indirect_media_approval: None,
        name: None,
        display: Some(true),
        sound: None,
        pc98_sound_board: None,
        start_frozen: false,
        execution_profile: None,
        battery_path: None,
        replace: false,
    };
    assert!(!pc98_headless(&args));

    let default_args = LaunchArgs {
        display: None,
        ..args
    };
    assert!(pc98_headless(&default_args));
}

#[test]
fn declared_battery_requires_and_reads_the_retained_import_root() {
    let temporary = tempfile::tempdir().unwrap();
    let imports = temporary.path().join("imports");
    std::fs::create_dir(&imports).unwrap();
    let admitted = imports.join("battery.srm");
    let outside = temporary.path().join("outside.srm");
    std::fs::write(&admitted, b"battery-bytes").unwrap();
    std::fs::write(&outside, b"outside-secret").unwrap();
    let root = emucap::mcp_files::MemoryImportRoot::open(&imports).unwrap();
    let mut args = LaunchArgs {
        content_path: "/tmp/game.sfc".into(),
        content_path2: None,
        xbox_snapshot_hdd: None,
        system: Some("snes".into()),
        pc98_backend: None,
        indirect_media_approval: None,
        name: None,
        display: None,
        sound: None,
        pc98_sound_board: None,
        start_frozen: false,
        execution_profile: None,
        battery_path: Some(admitted.display().to_string()),
        replace: false,
    };

    assert!(super::battery::declared(&args, None).is_err());
    let selected = super::battery::declared(&args, Some(&root)).unwrap();
    assert_eq!(selected.bytes.as_deref(), Some(b"battery-bytes".as_slice()));
    assert_eq!(selected.identity.as_ref().unwrap().bytes, 13);

    args.battery_path = Some(outside.display().to_string());
    let outside_error = super::battery::declared(&args, Some(&root)).unwrap_err();
    assert_eq!(outside_error.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
fn launch_plan_for_nds_uses_desmume_adapter_and_mcp_launcher() {
    // .nds routes to the desmume_nds adapter (headless desmume-cli + NDS GDB bridge) with no
    // force_module; extension inference needs no header evidence. Preferred launcher is the MCP
    // launch tool; the legacy fallback points at adapters/desmume-nds/launch.sh.
    let plan = make_launch_plan(
        Some(47804),
        &LaunchPlanArgs {
            content_path: Some("/tmp/game.nds".into()),
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "nds");
    assert_eq!(plan["adapter"], "desmume_nds");
    assert_eq!(plan["force_module"], serde_json::Value::Null);
    assert_eq!(plan["preferred_launcher"]["tool"], "launch");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "nds");
    assert_eq!(plan["button_hint"]["system"], "nds");
}

#[test]
fn desmume_nds_precondition_reports_missing_binaries() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let old_desmume = std::env::var_os("EMUCAP_DESMUME_BIN");
    let old_bridge = std::env::var_os("EMUCAP_NDS_BRIDGE_BIN");
    // Point both overrides at nonexistent files so neither binary resolves regardless of the host.
    std::env::set_var("EMUCAP_DESMUME_BIN", tmp.path().join("missing-desmume"));
    std::env::set_var("EMUCAP_NDS_BRIDGE_BIN", tmp.path().join("missing-bridge"));

    let precondition = desmume_nds_binary_precondition(tmp.path());

    match old_desmume {
        Some(v) => std::env::set_var("EMUCAP_DESMUME_BIN", v),
        None => std::env::remove_var("EMUCAP_DESMUME_BIN"),
    }
    match old_bridge {
        Some(v) => std::env::set_var("EMUCAP_NDS_BRIDGE_BIN", v),
        None => std::env::remove_var("EMUCAP_NDS_BRIDGE_BIN"),
    }

    assert_eq!(precondition["available"], serde_json::json!(false));
    assert_eq!(
        precondition["desmume_cli_available"],
        serde_json::json!(false)
    );
    assert_eq!(precondition["bridge_available"], serde_json::json!(false));

    let paths = serde_json::json!({
        "adapters": { "desmume_nds": { "build": "/repo/adapters/desmume-nds/build.sh" } }
    });
    let build_required = build_required_precondition("desmume_nds", &paths, &precondition);
    assert!(build_required
        .as_str()
        .is_some_and(|s| s.contains("emucap-desmume-nds-bridge")));
}

#[test]
fn launch_plan_for_psp_uses_ppsspp_adapter_and_mcp_launcher() {
    // .cso is unambiguously PSP (extension inference, no header evidence needed — mirrors the .nds
    // case), routing to the ppsspp adapter with no force_module. Preferred launcher is the MCP
    // launch tool; the legacy fallback points at adapters/ppsspp/launch.sh.
    let plan = make_launch_plan(
        Some(47805),
        &LaunchPlanArgs {
            content_path: Some("/tmp/game.cso".into()),
            system: None,
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["system"], "psp");
    assert_eq!(plan["adapter"], "ppsspp");
    assert_eq!(plan["force_module"], serde_json::Value::Null);
    assert_eq!(plan["preferred_launcher"]["tool"], "launch");
    assert_eq!(plan["preferred_launcher"]["args"]["system"], "psp");
}

#[test]
fn ppsspp_precondition_reports_missing_binaries() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let old_headless = std::env::var_os("EMUCAP_PPSSPP_BIN");
    let old_bridge = std::env::var_os("EMUCAP_PSP_BRIDGE_BIN");
    // Point both overrides at nonexistent files so neither binary resolves regardless of the host.
    std::env::set_var("EMUCAP_PPSSPP_BIN", tmp.path().join("missing-ppsspp"));
    std::env::set_var("EMUCAP_PSP_BRIDGE_BIN", tmp.path().join("missing-bridge"));

    let precondition = ppsspp_binary_precondition(tmp.path());

    match old_headless {
        Some(v) => std::env::set_var("EMUCAP_PPSSPP_BIN", v),
        None => std::env::remove_var("EMUCAP_PPSSPP_BIN"),
    }
    match old_bridge {
        Some(v) => std::env::set_var("EMUCAP_PSP_BRIDGE_BIN", v),
        None => std::env::remove_var("EMUCAP_PSP_BRIDGE_BIN"),
    }

    assert_eq!(precondition["available"], serde_json::json!(false));
    assert_eq!(
        precondition["ppsspp_headless_available"],
        serde_json::json!(false)
    );
    assert_eq!(precondition["bridge_available"], serde_json::json!(false));

    let paths = serde_json::json!({
        "adapters": { "ppsspp": { "build": "/repo/adapters/ppsspp/build.sh" } }
    });
    let build_required = build_required_precondition("ppsspp", &paths, &precondition);
    assert!(build_required
        .as_str()
        .is_some_and(|s| s.contains("emucap-ppsspp-bridge")));
}

#[test]
fn occupied_graceful_returns_diagnostic_not_error() {
    let occupant = EmulatorIdentity {
        system: Some("md".into()),
        adapter: Some("mednafen".into()),
        name: Some("md_session".into()),
        session_token: Some("37a5cd55-x-y".into()),
        content: Some("/x/game_poc.md".into()),
        ..Default::default()
    };
    let v = occupied_graceful(&occupant, Some(47801), None);
    // Entry-point contract: diagnostic JSON, not an ownership-changing error.
    assert_eq!(v["connected"], serde_json::json!(false));
    assert_eq!(v["occupied_by_foreign"], serde_json::json!(true));
    assert_eq!(v["stale_own_token"], serde_json::json!(false));
    assert_eq!(v["listening_port"], serde_json::json!(47801));
    assert_eq!(v["occupant"]["system"], serde_json::json!("md"));
    assert_eq!(
        v["occupant"]["content"],
        serde_json::json!("/x/game_poc.md")
    );
    assert!(v.get("runtime_paths").is_none());
    assert!(v.get("recovery").is_some(), "복구 절차 안내가 있어야");
    // 비밀 누출 없음: occupant에 session_token 미포함
    assert!(
        v["occupant"].get("session_token").is_none(),
        "occupant는 session_token을 노출하면 안 됨"
    );
}

#[test]
fn occupied_graceful_own_stale_token_labeled_not_foreign() {
    let _guard = env_lock();
    let _restore = EnvRestore::new(&["EMUCAP_SESSION_ID"]);
    std::env::set_var("EMUCAP_SESSION_ID", "launch-owned-token-test");
    // 토큰파일 유실로 자기 에뮬이 mismatch난 경우: foreign 오라벨 금지(무한 재연결 루프 방지).
    let occupant = EmulatorIdentity {
        system: Some("ss".into()),
        session_token: Some(emucap::live::tcp::new_session_token()), // 현재 cwd = own
        ..Default::default()
    };
    let v = occupied_graceful(&occupant, Some(47801), None);
    assert_eq!(
        v["occupied_by_foreign"],
        serde_json::json!(false),
        "own stale 토큰은 foreign 아님"
    );
    assert_eq!(v["stale_own_token"], serde_json::json!(true));
    assert!(
        v["recovery"].as_str().unwrap_or("").contains("relaunch"),
        "own stale이면 relaunch 복구를 안내해야(재연결 reclaim 아님)"
    );
}

struct MismatchLink {
    caps: Capabilities,
    token: String,
    calls: usize,
}

impl MismatchLink {
    fn new() -> Self {
        Self {
            caps: Capabilities::empty(),
            token: "expected-token".into(),
            calls: 0,
        }
    }
}

impl EmulatorLink for MismatchLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.calls += 1;
        Err(LinkError::IdentityMismatch {
            expected: self.token.clone(),
            actual: Some("foreign-token".into()),
            identity: Box::new(EmulatorIdentity {
                system: Some("md".into()),
                adapter: Some("mednafen".into()),
                name: Some("foreign".into()),
                session_token: Some("foreign-token".into()),
                content: Some("/foreign/game.md".into()),
                ..Default::default()
            }),
        })
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(47809)
    }

    fn session_token(&self) -> Option<&str> {
        Some(&self.token)
    }
}

struct NotConnectedPortLink {
    caps: Capabilities,
    calls: usize,
}

impl NotConnectedPortLink {
    fn new() -> Self {
        Self {
            caps: Capabilities::empty(),
            calls: 0,
        }
    }
}

impl EmulatorLink for NotConnectedPortLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.calls += 1;
        Err(LinkError::NotConnected)
    }

    fn endpoint_port(&self) -> Option<u16> {
        // Keep pure launch-policy tests outside the managed listener range used by local MCP
        // sessions. A real session capsule must never change an otherwise deterministic test.
        Some(60000)
    }

    fn session_token(&self) -> Option<&str> {
        Some("test-token")
    }
}

#[cfg(unix)]
struct RuntimeLaunchLink {
    caps: Capabilities,
    port: u16,
    token: String,
    staged_token: Option<String>,
    calls: usize,
    available: bool,
    lease_state: LeaseState,
    ready_state: &'static str,
    controlled_start: bool,
    mesen_headless: Option<bool>,
    audio_output: Option<serde_json::Value>,
}

#[cfg(unix)]
impl RuntimeLaunchLink {
    fn new(port: u16) -> Self {
        Self {
            caps: Capabilities::empty(),
            port,
            token: "legacy-control-token".into(),
            staged_token: None,
            calls: 0,
            available: true,
            lease_state: LeaseState::Held,
            ready_state: "running",
            controlled_start: false,
            mesen_headless: None,
            audio_output: None,
        }
    }

    fn controlled(mut self, feature: &str, state: &'static str) -> Self {
        self.caps.identity.host_features.push(feature.into());
        self.ready_state = state;
        self.controlled_start = true;
        self
    }

    fn disconnect(&mut self) {
        self.available = false;
    }
}

#[cfg(unix)]
impl EmulatorLink for RuntimeLaunchLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.calls += 1;
        if self.calls == 1 || !self.available {
            Err(LinkError::NotConnected)
        } else {
            let mut status = serde_json::json!({
                "connected": true,
                "state": self.ready_state
            });
            if self.controlled_start {
                status["launch_start"] = serde_json::json!({
                    "requested_frozen": true,
                    "controlled": true,
                    "boundary": "pre_first_instruction"
                });
            }
            if let Some(headless) = self.mesen_headless {
                status["launch_start"]["headless"] = headless.into();
            }
            if let Some(output) = &self.audio_output {
                status["audio_output"] = output.clone();
            }
            Ok(status)
        }
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(self.port)
    }

    fn session_token(&self) -> Option<&str> {
        Some(&self.token)
    }

    fn stage_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        self.staged_token = Some(token.to_string());
        Ok(true)
    }

    fn commit_staged_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        if self.staged_token.as_deref() != Some(token) {
            return Err(LinkError::Protocol("staged token mismatch".into()));
        }
        self.token = token.to_string();
        self.staged_token = None;
        Ok(true)
    }

    fn abort_staged_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        if self.staged_token.as_deref() == Some(token) {
            self.staged_token = None;
        }
        Ok(true)
    }

    fn replace_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        self.token = token.to_string();
        self.staged_token = None;
        Ok(true)
    }

    fn acquire_control_lease(&mut self, _expected_launch_id: &str) -> Result<LeaseView, LinkError> {
        if self.lease_state == LeaseState::Available {
            self.lease_state = LeaseState::Held;
        }
        Ok(LeaseView {
            state: self.lease_state,
            holder_pid: Some(std::process::id()),
        })
    }

    fn continuity(&self) -> ContinuitySnapshot {
        ContinuitySnapshot {
            runtime_binding: test_runtime_binding(self.port),
            lease: LeaseView {
                state: self.lease_state,
                holder_pid: Some(std::process::id()),
            },
            lease_record_present: true,
            ..ContinuitySnapshot::default()
        }
    }
}

#[cfg(unix)]
struct ConnectedRuntimeLaunchLink {
    caps: Capabilities,
    port: u16,
    token: String,
    staged_token: Option<String>,
    lease_state: LeaseState,
}

#[cfg(unix)]
impl ConnectedRuntimeLaunchLink {
    fn new(port: u16) -> Self {
        Self {
            caps: Capabilities::empty(),
            port,
            token: "orphan-control-token".into(),
            staged_token: None,
            lease_state: LeaseState::Held,
        }
    }
}

#[cfg(unix)]
impl EmulatorLink for ConnectedRuntimeLaunchLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        Ok(serde_json::json!({
            "connected": true,
            "state": "running",
            "launch_start": { "headless": false }
        }))
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(self.port)
    }

    fn session_token(&self) -> Option<&str> {
        Some(&self.token)
    }

    fn stage_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        self.staged_token = Some(token.to_string());
        Ok(true)
    }

    fn commit_staged_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        if self.staged_token.as_deref() != Some(token) {
            return Err(LinkError::Protocol("staged token mismatch".into()));
        }
        self.token = token.to_string();
        self.staged_token = None;
        Ok(true)
    }

    fn abort_staged_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        if self.staged_token.as_deref() == Some(token) {
            self.staged_token = None;
        }
        Ok(true)
    }

    fn replace_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        self.token = token.to_string();
        self.staged_token = None;
        Ok(true)
    }

    fn acquire_control_lease(&mut self, _expected_launch_id: &str) -> Result<LeaseView, LinkError> {
        if self.lease_state == LeaseState::Available {
            self.lease_state = LeaseState::Held;
        }
        Ok(LeaseView {
            state: self.lease_state,
            holder_pid: Some(std::process::id()),
        })
    }

    fn continuity(&self) -> ContinuitySnapshot {
        ContinuitySnapshot {
            runtime_binding: test_runtime_binding(self.port),
            lease: LeaseView {
                state: self.lease_state,
                holder_pid: Some(std::process::id()),
            },
            lease_record_present: true,
            ..ContinuitySnapshot::default()
        }
    }
}

#[cfg(unix)]
#[test]
fn launch_recovers_retired_generation_and_cleans_exact_bridge_orphan() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let publish = tmp.path().join("publish");
    std::fs::create_dir_all(&publish).unwrap();
    let binary = publish.join("fake-mesen");
    let content = tmp.path().join("game.sfc");
    std::fs::write(&binary, b"#!/bin/sh\nexec sleep 30\n").unwrap();
    make_executable(&binary);
    write_mesen_sidecar(&binary);
    std::fs::write(&content, b"rom").unwrap();

    let _env = EnvRestore::new(&["MESEN_BIN", "EMUCAP_EMU_HOME"]);
    std::env::set_var("MESEN_BIN", &binary);
    std::env::set_var("EMUCAP_EMU_HOME", tmp.path().join("emu-home"));

    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let store = emucap::live::runtime::RuntimeStore::discover().unwrap();
    let old = store.prepare(port).unwrap();

    let mut exited_emulator = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let emulator_pid = exited_emulator.id();
    exited_emulator.kill().unwrap();
    exited_emulator.wait().unwrap();
    let mut orphan_bridge = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let orphan_bridge_pid = orphan_bridge.id();
    let orphan_bridge_reaper = std::thread::spawn(move || orphan_bridge.wait());
    let old_manifest = old.manifest(ManifestSpec {
        adapter: "mame_pc98".into(),
        system: "pc98".into(),
        content: "/games/old.hdi".into(),
        emulator_pid,
        bridge_pid: Some(orphan_bridge_pid),
        backend_endpoint: Some("127.0.0.1:48800".into()),
        build: Some("old-build".into()),
    });
    assert_eq!(old_manifest.process_state(), ProcessState::Exited);
    assert_eq!(
        old_manifest.bridge_process_state(),
        Some(ProcessState::Alive)
    );
    old.commit(&old_manifest).unwrap();

    let mut link = ConnectedRuntimeLaunchLink::new(port);
    let outcome = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("snes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: Some("after-orphan".into()),
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );
    assert_eq!(outcome["launched"], true, "{outcome}");
    orphan_bridge_reaper.join().unwrap().unwrap();
    assert_eq!(
        old_manifest.bridge_process_state(),
        Some(ProcessState::Exited)
    );

    let current = store.read_current(port).unwrap().unwrap();
    assert_ne!(current.launch_id, old_manifest.launch_id);
    current.terminate_owned_processes().unwrap();
    assert_eq!(current.process_state(), ProcessState::Exited);
    assert_eq!(current.bridge_process_state(), None);

    let retired_launch_id = current.launch_id.clone();
    let mut unverifiable_link = RuntimeLaunchLink::new(port);
    unverifiable_link.lease_state = LeaseState::Unknown;
    let refused = make_launch(
        &mut unverifiable_link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("snes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: Some("after-unverifiable-lease".into()),
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );
    assert_eq!(refused["launched"], false, "{refused}");
    assert_eq!(
        store.read_current(port).unwrap().unwrap().launch_id,
        retired_launch_id,
        "an unverifiable holder identity must still block the generation transition"
    );

    let mut recovered_link = RuntimeLaunchLink::new(port);
    recovered_link.mesen_headless = Some(false);
    recovered_link.lease_state = LeaseState::Available;
    let recovered = make_launch(
        &mut recovered_link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("snes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: Some("after-retired-generation".into()),
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );
    assert_eq!(recovered["launched"], true, "{recovered}");
    let recovered_current = store.read_current(port).unwrap().unwrap();
    assert_ne!(recovered_current.launch_id, retired_launch_id);
    assert!(
        !store.generation_dir(port, &retired_launch_id).exists(),
        "a fully exited generation must not require manual link.json lease edits"
    );
    recovered_current.terminate_owned_processes().unwrap();
}

#[cfg(unix)]
#[test]
fn successful_launch_publishes_generation_and_refuses_duplicate() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let publish = tmp.path().join("publish");
    std::fs::create_dir_all(&publish).unwrap();
    let binary = publish.join("fake-mesen");
    let content = tmp.path().join("game.sfc");
    let capture = PathBuf::from(format!("{}.token", content.display()));
    let runtime_capture = PathBuf::from(format!("{}.runtime", content.display()));
    std::fs::write(
        &binary,
        b"#!/bin/sh\nprintf '%s' \"$EMUCAP_SESSION_TOKEN\" > \"${EMUCAP_CONTENT}.token\"\nprintf '%s\\n%s' \"$EMUCAP_LAUNCH_ID\" \"$EMUCAP_FAILURE_FILE\" > \"${EMUCAP_CONTENT}.runtime\"\nexec sleep 30\n",
    )
    .unwrap();
    make_executable(&binary);
    write_mesen_sidecar(&binary);
    std::fs::write(&content, b"rom").unwrap();

    let _env = EnvRestore::new(&["MESEN_BIN", "EMUCAP_EMU_HOME"]);
    std::env::set_var("MESEN_BIN", &binary);
    std::env::set_var("EMUCAP_EMU_HOME", tmp.path().join("emu-home"));

    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let mut link = RuntimeLaunchLink::new(port);
    link.mesen_headless = Some(false);
    let mut args = LaunchArgs {
        content_path: content.display().to_string(),
        content_path2: None,
        xbox_snapshot_hdd: None,
        system: Some("snes".into()),
        pc98_backend: None,
        indirect_media_approval: None,
        name: Some("capsule-test".into()),
        display: None,
        sound: None,
        pc98_sound_board: None,
        start_frozen: false,
        execution_profile: None,
        battery_path: None,
        replace: false,
    };

    let first = make_launch(&mut link, &args);
    assert_eq!(first["launched"], true, "{first}");
    assert_eq!(first["ready"], true, "{first}");
    assert_eq!(first["connected"], true, "{first}");
    let launch_id = first["launch_id"].as_str().unwrap();
    let store = emucap::live::runtime::RuntimeStore::discover().unwrap();
    let current = store.read_current(port).unwrap().unwrap();
    assert_eq!(current.launch_id, launch_id);
    assert_eq!(current.process_state(), ProcessState::Alive);
    let auth = store.read_auth(port, launch_id).unwrap().unwrap();
    assert_eq!(auth, link.token);
    let front_key = emucap::live::producer_auth::derive_front_key(
        &auth,
        emucap::live::producer_auth::Boundary::Direct,
        port,
        launch_id,
    )
    .unwrap();

    // The detached child can be scheduled late while all-target test binaries are starting.
    // Keep the common path immediate, but allow enough wall time for it to publish both files.
    for _ in 0..200 {
        if capture.exists() && runtime_capture.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(std::fs::read_to_string(&capture).unwrap(), front_key);
    let runtime_lines = std::fs::read_to_string(&runtime_capture).unwrap();
    let mut runtime_lines = runtime_lines.lines();
    assert_eq!(runtime_lines.next(), Some(launch_id));
    assert_eq!(
        runtime_lines.next(),
        Some(
            store
                .adapter_failure_path(port, launch_id)
                .to_str()
                .unwrap()
        )
    );
    assert_eq!(runtime_lines.next(), None);

    let mut offline_observer = RuntimeLaunchLink::new(port);
    offline_observer.lease_state = LeaseState::Available;
    let offline_duplicate = make_launch(&mut offline_observer, &args);
    assert_eq!(offline_duplicate["launched"], false, "{offline_duplicate}");
    assert_eq!(
        offline_observer.lease_state,
        LeaseState::Available,
        "a non-replacing duplicate request must not acquire a returned lease"
    );

    let duplicate = make_launch(&mut link, &args);
    assert_eq!(duplicate["launched"], false, "{duplicate}");
    assert!(duplicate["reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("already connected")));
    assert_eq!(
        store.read_current(port).unwrap().unwrap().launch_id,
        launch_id
    );

    args.replace = true;
    link.lease_state = LeaseState::Occupied;
    let occupied = make_launch(&mut link, &args);
    assert_eq!(occupied["launched"], false, "{occupied}");
    assert!(occupied["reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("lease")));
    assert_eq!(
        store.read_current(port).unwrap().unwrap().launch_id,
        launch_id,
        "a foreign live lease must prevent replacement"
    );

    link.lease_state = LeaseState::Held;
    let replacement = make_launch(&mut link, &args);
    assert_eq!(replacement["launched"], true, "{replacement}");
    let replacement_id = replacement["launch_id"].as_str().unwrap();
    assert_ne!(replacement_id, launch_id);
    let replacement_current = store.read_current(port).unwrap().unwrap();
    assert_eq!(replacement_current.launch_id, replacement_id);
    assert!(!store.generation_dir(port, launch_id).exists());

    std::fs::write(&binary, b"#!/bin/sh\nexit 7\n").unwrap();
    make_executable(&binary);
    write_mesen_sidecar(&binary);
    link.disconnect();
    let token_before_failed_launch = link.token.clone();
    let failed = make_launch(&mut link, &args);
    assert_eq!(failed["launched"], false, "{failed}");
    let details = &failed["launcher_outcome"];
    let exit = &details["startup_exits"]["emulator"];
    assert_eq!(exit["pid"], details["pid"], "{failed}");
    assert_eq!(exit["code"], 7, "{failed}");
    assert_eq!(
        link.token, token_before_failed_launch,
        "a failed replacement must preserve the active listener token"
    );
    assert_eq!(
        link.staged_token, None,
        "a failed replacement must discard its staged listener token"
    );
    assert_eq!(
        store.read_current(port).unwrap().unwrap().launch_id,
        replacement_id,
        "failed replacement must not publish its prepared generation"
    );
}

#[cfg(unix)]
#[test]
fn controlled_launch_publishes_only_after_a_frozen_ready_boundary() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let publish = tmp.path().join("publish");
    std::fs::create_dir_all(&publish).unwrap();
    let binary = publish.join("fake-mesen");
    let content = tmp.path().join("game.sfc");
    std::fs::write(&binary, b"#!/bin/sh\nexec sleep 30\n").unwrap();
    make_executable(&binary);
    write_mesen_sidecar(&binary);
    std::fs::write(&content, b"rom").unwrap();

    let _env = EnvRestore::new(&["MESEN_BIN", "EMUCAP_EMU_HOME"]);
    std::env::set_var("MESEN_BIN", &binary);
    std::env::set_var("EMUCAP_EMU_HOME", tmp.path().join("emu-home"));

    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let mut link = RuntimeLaunchLink::new(port).controlled("controlled_start", "frozen");
    link.mesen_headless = Some(true);
    let outcome = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("snes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: Some("controlled-launch-test".into()),
            display: Some(false),
            sound: None,
            pc98_sound_board: None,
            start_frozen: true,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(outcome["launched"], true, "{outcome}");
    assert_eq!(outcome["ready"], true, "{outcome}");
    assert_eq!(outcome["state"], "frozen", "{outcome}");
    let store = emucap::live::runtime::RuntimeStore::discover().unwrap();
    let current = store.read_current(port).unwrap().unwrap();
    assert_eq!(current.process_state(), ProcessState::Alive);
    assert_eq!(current.execution_profile, None);
    assert!(current.start_frozen);
    current.terminate_owned_processes().unwrap();
}

#[cfg(unix)]
#[test]
fn controlled_launch_fails_closed_and_terminates_a_running_entry() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let publish = tmp.path().join("publish");
    std::fs::create_dir_all(&publish).unwrap();
    let binary = publish.join("fake-mesen");
    let content = tmp.path().join("game.sfc");
    std::fs::write(&binary, b"#!/bin/sh\nexec sleep 30\n").unwrap();
    make_executable(&binary);
    write_mesen_sidecar(&binary);
    std::fs::write(&content, b"rom").unwrap();

    let _env = EnvRestore::new(&["MESEN_BIN", "EMUCAP_EMU_HOME"]);
    std::env::set_var("MESEN_BIN", &binary);
    std::env::set_var("EMUCAP_EMU_HOME", tmp.path().join("emu-home"));

    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let mut link = RuntimeLaunchLink::new(port).controlled("controlled_start", "running");
    link.mesen_headless = Some(false);
    let outcome = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("snes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: Some("controlled-launch-failure-test".into()),
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: true,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(outcome["launched"], false, "{outcome}");
    assert_eq!(
        outcome["reason"],
        "controlled launch connected without a frozen guest entry boundary"
    );
    assert!(
        emucap::live::runtime::RuntimeStore::discover()
            .unwrap()
            .read_current(port)
            .unwrap()
            .is_none(),
        "a weakened controlled launch must not become current"
    );
    let pid = outcome["launcher_outcome"]["pid"].as_u64().unwrap() as u32;
    let process = emucap::live::runtime::capture_process(pid);
    for _ in 0..100 {
        if emucap::live::runtime::process_state(&process) == ProcessState::Exited {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("controlled launch process {pid} survived fail-closed cleanup");
}

#[test]
fn adapter_readiness_wait_is_bounded() {
    let mut link = NotConnectedPortLink::new();
    let started = std::time::Instant::now();
    let error = wait_for_adapter_ready(
        &mut link,
        std::time::Duration::from_millis(20),
        || Ok(()),
        |_| Ok(true),
    )
    .unwrap_err();
    assert!(error.contains("within 20 ms"), "{error}");
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
#[cfg(unix)]
fn adapter_readiness_checks_pending_and_failed_native_output() {
    let mut link = RuntimeLaunchLink::new(0);
    link.calls = 1;
    let observations = std::cell::Cell::new(0);
    let ready = wait_for_adapter_ready(
        &mut link,
        std::time::Duration::from_secs(1),
        || Ok(()),
        |_| {
            observations.set(observations.get() + 1);
            Ok(observations.get() == 2)
        },
    )
    .unwrap();
    assert_eq!(ready["connected"], true);
    assert_eq!(observations.get(), 2);
    let error = wait_for_adapter_ready(
        &mut link,
        std::time::Duration::from_millis(20),
        || Ok(()),
        |_| Ok(false),
    )
    .unwrap_err();
    assert!(error.contains("within 20 ms"), "{error}");
    let before = link.calls;
    let error = wait_for_adapter_ready(
        &mut link,
        std::time::Duration::from_secs(1),
        || Ok(()),
        |_| Err("start_failed".into()),
    )
    .unwrap_err();
    assert!(error.contains("start_failed") && error.contains("ready_status"));
    assert_eq!(link.calls, before + 1);
}

#[test]
#[cfg(unix)]
fn dolphin_audio_failure_terminates_only_the_owned_launch_and_aborts_admission() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let binary = tmp.path().join("dolphin-emu-nogui");
    std::fs::write(&binary, b"#!/bin/sh\nexec sleep 30\n").unwrap();
    make_executable(&binary);
    write_dolphin_sidecar(&binary);
    let content = tmp.path().join("game.gcm");
    std::fs::write(&content, b"fixture").unwrap();
    let _env = EnvRestore::new(&["EMUCAP_DOLPHIN_HEADLESS_BIN", "EMUCAP_EMU_HOME"]);
    std::env::set_var("EMUCAP_DOLPHIN_HEADLESS_BIN", &binary);
    std::env::set_var("EMUCAP_EMU_HOME", tmp.path().join("home"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut link = RuntimeLaunchLink::new(port);
    link.audio_output = Some(serde_json::json!({
        "stream_generation": "1", "backend": "native", "initialized": true,
        "phase": "ready", "last_run_result": "failed", "start_verified": false,
        "failure": "start_failed"
    }));
    let original_token = link.token.clone();
    let outcome = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("gamecube".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: Some("audio-failure-test".into()),
            display: Some(false),
            sound: Some(true),
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );
    assert_eq!(outcome["launched"], false, "{outcome}");
    assert!(
        outcome["error"].as_str().unwrap().contains("start_failed"),
        "{outcome}"
    );
    assert_eq!(link.token, original_token);
    assert!(link.staged_token.is_none());
    assert!(emucap::live::runtime::RuntimeStore::discover()
        .unwrap()
        .read_current(port)
        .unwrap()
        .is_none());
    let pid = outcome["launcher_outcome"]["pid"].as_u64().unwrap() as u32;
    let process = emucap::live::runtime::capture_process(pid);
    for _ in 0..100 {
        if emucap::live::runtime::process_state(&process) == ProcessState::Exited {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("failed audio launch {pid} survived cleanup");
}

#[test]
fn mesen_readiness_budget_covers_gui_cold_start_without_weakening_other_adapters() {
    assert_eq!(
        adapter_ready_timeout("mesen2"),
        std::time::Duration::from_secs(30)
    );
    assert_eq!(
        adapter_ready_timeout("mednafen"),
        std::time::Duration::from_secs(15)
    );
}

#[test]
fn controlled_launch_contract_distinguishes_time_closure_from_repeatability() {
    let running = serde_json::json!({ "connected": true, "state": "running" });
    let frozen = serde_json::json!({
        "connected": true,
        "state": "frozen",
        "launch_start": {
            "requested_frozen": true,
            "controlled": true,
            "boundary": "pre_first_instruction"
        }
    });
    let mut capabilities = Capabilities::empty();

    assert_eq!(
        controlled_launch_contract_error(false, false, &running, None, &capabilities),
        None,
        "ordinary launch retains its running terminal"
    );
    assert!(
        controlled_launch_contract_error(true, false, &running, None, &capabilities)
            .unwrap()
            .contains("frozen guest entry")
    );

    capabilities
        .identity
        .host_features
        .push("controlled_start".into());
    assert_eq!(
        controlled_launch_contract_error(true, false, &frozen, None, &capabilities),
        None,
        "guest-time closure does not require a repeatable initial-state profile"
    );

    capabilities
        .identity
        .host_features
        .push("repeatable_recording".into());
    let profile = emucap::live::runtime::ExecutionProfileIdentity {
        id: mesen_launch::REPEATABLE_PROFILE_ID.into(),
        conditions_sha256: mesen_launch::REPEATABLE_CONDITIONS_SHA256.into(),
    };
    assert!(
        controlled_launch_contract_error(true, true, &frozen, Some(&profile), &capabilities)
            .unwrap()
            .contains("exact selected recording conditions"),
        "a label and frozen state cannot replace the live recording capability"
    );

    let md_profile = emucap::live::runtime::ExecutionProfileIdentity {
        id: emucap::launch::mednafen::MD_REPEATABLE_PROFILE_ID.into(),
        conditions_sha256: emucap::launch::mednafen::MD_REPEATABLE_CONDITIONS_SHA256.into(),
    };
    capabilities.recording = Some(
        serde_json::from_value(serde_json::json!({
            "revision": "test",
            "origins": ["next_frame_boundary", "reset_release"],
            "units": ["frames"],
            "default_event_classes": ["frame_boundary"],
            "event_classes": [],
            "input_movie": {
                "format": "frame-full-state-1",
                "port": 0,
                "max_frames": 300,
                "max_bytes": 1048576,
                "max_buttons_per_frame": 32
            },
            "repeatability": {
                "profile": md_profile.id,
                "conditions_sha256": md_profile.conditions_sha256,
                "origins": ["reset_release"],
                "requires_input_movie": true
            },
            "limits": {
                "max_frames": 300,
                "max_events": 100000,
                "max_bytes": 67108864,
                "max_line_bytes": 65536,
                "max_host_ms": 30000,
                "progress_interval_ms": 250
            }
        }))
        .unwrap(),
    );
    assert_eq!(
        controlled_launch_contract_error(
            true,
            true,
            &frozen,
            Some(&md_profile),
            &capabilities
        ),
        None,
        "the controlled contract compares producer-advertised identity instead of a platform constant"
    );
    let pc98_profile = emucap::live::runtime::ExecutionProfileIdentity {
        id: emucap::launch::np2kai::REPEATABLE_PROFILE_ID.into(),
        conditions_sha256: emucap::launch::np2kai::REPEATABLE_CONDITIONS_SHA256.into(),
    };
    let repeatability = capabilities
        .recording
        .as_mut()
        .unwrap()
        .repeatability
        .as_mut()
        .unwrap();
    repeatability.profile.clone_from(&pc98_profile.id);
    repeatability
        .conditions_sha256
        .clone_from(&pc98_profile.conditions_sha256);
    assert!(controlled_launch_contract_error(
        true,
        true,
        &frozen,
        Some(&pc98_profile),
        &capabilities
    )
    .is_some());
    let repeatability = capabilities
        .recording
        .as_mut()
        .unwrap()
        .repeatability
        .as_mut()
        .unwrap();
    repeatability.origins =
        vec![emucap::live::recording_capability::RecordingCapabilityOrigin::NextFrameBoundary];
    repeatability.requires_input_movie = false;
    assert_eq!(
        controlled_launch_contract_error(true, true, &frozen, Some(&pc98_profile), &capabilities),
        None
    );
    let psp_profile = emucap::live::runtime::ExecutionProfileIdentity {
        id: ppsspp_launch::REPEATABLE_PROFILE_ID.into(),
        conditions_sha256: ppsspp_launch::REPEATABLE_CONDITIONS_SHA256.into(),
    };
    assert!(controlled_launch_contract_error(
        true,
        true,
        &frozen,
        Some(&psp_profile),
        &capabilities
    )
    .is_some());
    let cap = capabilities
        .recording
        .as_mut()
        .unwrap()
        .repeatability
        .as_mut()
        .unwrap();
    cap.profile.clone_from(&psp_profile.id);
    cap.conditions_sha256
        .clone_from(&psp_profile.conditions_sha256);
    assert!(controlled_launch_contract_error(
        true,
        true,
        &frozen,
        Some(&psp_profile),
        &capabilities
    )
    .is_some());
    capabilities
        .recording
        .as_mut()
        .unwrap()
        .repeatability
        .as_mut()
        .unwrap()
        .origins
        .push(
            emucap::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction,
        );
    assert!(controlled_launch_contract_error(
        true,
        true,
        &frozen,
        Some(&psp_profile),
        &capabilities
    )
    .is_none());

    let gb_profile = emucap::live::runtime::ExecutionProfileIdentity {
        id: mesen_launch::GB_REPEATABLE_PROFILE_ID.into(),
        conditions_sha256: mesen_launch::GB_REPEATABLE_CONDITIONS_SHA256.into(),
    };
    let mut gb_start = frozen.clone();
    gb_start["launch_start"]["execution_profile"] = serde_json::json!("repeatable");
    gb_start["launch_start"]["conditions_sha256"] = serde_json::json!(gb_profile.conditions_sha256);
    gb_start["processor_observation"] = serde_json::json!({
        "pc": 0, "instruction_ordinal": 1, "clock": {"domain":"gb.sm83_cycle", "value":10}
    });
    let check_gb = |start: &serde_json::Value, caps: &Capabilities| {
        controlled_launch_contract_error(true, true, start, Some(&gb_profile), caps).is_none()
    };
    let cold = "launch_first_instruction";
    let frame = "next_frame_boundary";
    for (origins, accepted) in [
        (vec![cold], false),
        (vec![frame], false),
        (vec![cold, frame, "external_save_alignment"], false),
        (vec![cold, frame], true),
    ] {
        let recording = capabilities.recording.as_mut().unwrap();
        recording.repeatability = Some(
            serde_json::from_value(serde_json::json!({
                "profile": gb_profile.id, "conditions_sha256": gb_profile.conditions_sha256,
                "origins": origins, "requires_input_movie": false
            }))
            .unwrap(),
        );
        assert_eq!(check_gb(&gb_start, &capabilities), accepted, "{origins:?}");
    }
    for pointer in [
        "/launch_start/execution_profile",
        "/launch_start/conditions_sha256",
        "/processor_observation/pc",
        "/processor_observation/instruction_ordinal",
        "/processor_observation/clock/domain",
        "/processor_observation/clock/value",
    ] {
        let mut mismatch = gb_start.clone();
        *mismatch.pointer_mut(pointer).unwrap() = serde_json::json!(99);
        assert!(!check_gb(&mismatch, &capabilities), "{pointer}");
    }
}

#[test]
fn launch_refuses_missing_content_before_binary_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing.sfc");
    let mut link = NotConnectedPortLink::new();

    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: missing.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("snes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(out["launched"], serde_json::json!(false));
    assert_eq!(
        out["reason"],
        serde_json::json!("content_path does not exist")
    );
    assert_eq!(link.calls, 1);
}

#[test]
fn launch_refuses_descriptor_members_without_plan_approval() {
    let _guard = env_lock();
    let _env = EnvRestore::new(&["MEDNAFEN_BIN", "EMUCAP_EMU_HOME"]);
    let directory = tempfile::tempdir().unwrap();
    let cue = directory.path().join("disc.cue");
    std::fs::write(&cue, "FILE \"unrelated.bin\" BINARY\nTRACK 01 MODE1/2352\n").unwrap();
    std::env::set_var("MEDNAFEN_BIN", std::env::current_exe().unwrap());
    std::env::set_var("EMUCAP_EMU_HOME", directory.path().join("emu-home"));
    let mut link = NotConnectedPortLink::new();

    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: cue.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("saturn".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(out["launched"], false, "{out}");
    assert!(out["error"]
        .as_str()
        .is_some_and(|error| error.contains("require review")));
    assert!(!directory.path().join("unrelated.bin").exists());
    assert_eq!(link.calls, 1, "only the preflight observation is allowed");
}

#[test]
fn launch_rejects_sound_for_unsupported_adapter_before_binary_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let content = tmp.path().join("game.iso");
    std::fs::write(&content, b"rom").unwrap();
    let mut link = NotConnectedPortLink::new();

    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("psp".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: None,
            sound: Some(true),
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(out["launched"], false);
    assert_eq!(
        out["reason"],
        "sound:true is not supported by the selected adapter"
    );
    assert_eq!(out["adapter"], "ppsspp");
    assert_eq!(link.calls, 1);
}

#[test]
fn launch_rejects_pc98_sound_board_for_other_systems_before_binary_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let content = tmp.path().join("game.sfc");
    std::fs::write(&content, b"rom").unwrap();
    let mut link = NotConnectedPortLink::new();

    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("snes".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: None,
            sound: None,
            pc98_sound_board: Some(Pc98SoundBoardArgs::Pc9801_86),
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(out["launched"], false);
    assert_eq!(
        out["reason"],
        "pc98_sound_board is supported only by the PC-98 MAME backend"
    );
    assert_eq!(out["adapter"], "mesen2");
    assert_eq!(link.calls, 1);
}

#[test]
fn launch_sound_admission_matches_the_documented_adapters() {
    assert!(adapter_supports_sound("mednafen"));
    assert!(adapter_supports_sound("mesen2"));
    assert!(adapter_supports_sound("mame_pc98"));
    assert!(adapter_supports_sound("xemu"));
    assert!(adapter_supports_sound("flycast"));
    assert!(adapter_supports_sound("openmsx"));
    assert!(adapter_supports_sound("dolphin"));
    for adapter in [
        "mame_neogeo",
        "mupen64plus",
        "np2kai",
        "desmume_nds",
        "ppsspp",
        "pcsx2",
    ] {
        assert!(!adapter_supports_sound(adapter), "{adapter}");
    }
}

#[test]
fn controlled_n64_launch_refuses_a_display_before_spawn() {
    let tmp = tempfile::tempdir().unwrap();
    let content = tmp.path().join("game.v64");
    std::fs::write(&content, b"rom").unwrap();
    let mut link = NotConnectedPortLink::new();

    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("n64".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: Some(true),
            sound: None,
            pc98_sound_board: None,
            start_frozen: true,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(out["launched"], false, "{out}");
    assert_eq!(
        out["reason"],
        "start_frozen is not supported by the selected adapter"
    );
    assert_eq!(out["adapter"], "mupen64plus");
    assert_eq!(link.calls, 1, "only the preflight status call is allowed");
}

#[test]
fn fixed_timing_profiles_require_the_matching_hidden_controlled_launch() {
    let tmp = tempfile::tempdir().unwrap();
    for (profile, system, display, start_frozen) in [
        ("instruction_recording", "n64", true, true),
        ("instruction_recording", "n64", false, false),
        ("instruction_recording", "gba", false, true),
        ("nds_fixed_rtc", "nds", true, true),
        ("nds_fixed_rtc", "nds", false, false),
        ("nds_fixed_rtc", "gba", false, true),
    ] {
        let content = tmp.path().join(format!("fixture.{system}"));
        std::fs::write(&content, b"rom").unwrap();
        let args: LaunchArgs = serde_json::from_value(serde_json::json!({
            "content_path":content, "system":system, "display":display, "start_frozen":start_frozen,
            "execution_profile":profile
        }))
        .unwrap();
        let mut link = NotConnectedPortLink::new();
        let out = make_launch(&mut link, &args);
        assert_eq!(out["launched"], false, "{out}");
        assert!(out["reason"].as_str().unwrap().contains(profile), "{out}");
        assert_eq!(link.calls, 1);
    }
}

#[test]
fn fixed_timing_profiles_require_the_pinned_conditions_on_the_live_entry() {
    let mut caps = Capabilities::empty();
    caps.identity.host_features.push("controlled_start".into());
    for (clock, boot) in [
        (
            emucap::launch::desmume_nds::fixed_rtc_profile(),
            "direct_cartridge",
        ),
        (
            emucap::launch::mupen64plus::RspProfile::HleRecording.identity(),
            "pif_hle_cartridge_ipl3_in_sp_dmem",
        ),
    ] {
        let status = serde_json::json!({"state":"frozen","launch_start":{
            "controlled":true,"boundary":"pre_first_instruction","boot":boot,
            "execution_profile":clock.id,"conditions_sha256":clock.conditions_sha256
        }});
        let verify = |s: &serde_json::Value| {
            controlled_launch_contract_error(true, false, s, Some(&clock), &caps)
        };
        assert_eq!(verify(&status), None);
        for field in [
            "boot",
            "execution_profile",
            "conditions_sha256",
            "controlled",
            "boundary",
        ] {
            let mut invalid = status.clone();
            invalid["launch_start"][field] = serde_json::Value::Null;
            assert!(verify(&invalid).is_some(), "{field}");
        }
        assert!(
            controlled_launch_contract_error(false, false, &status, Some(&clock), &caps).is_some()
        );
        let mut spoofed = clock;
        spoofed.conditions_sha256 = "11".repeat(32);
        let mut invalid = status;
        invalid["launch_start"]["conditions_sha256"] = serde_json::json!(spoofed.conditions_sha256);
        assert!(
            controlled_launch_contract_error(true, false, &invalid, Some(&spoofed), &caps)
                .is_some()
        );
    }
}

#[test]
fn repeatable_profile_refuses_an_unadvertised_system_before_spawn() {
    let tmp = tempfile::tempdir().unwrap();
    let content = tmp.path().join("game.gba");
    std::fs::write(&content, b"rom").unwrap();
    let mut link = NotConnectedPortLink::new();

    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: content.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("gba".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: Some(LaunchExecutionProfileArgs::Repeatable),
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(out["launched"], false, "{out}");
    assert_eq!(
        out["reason"],
        "execution_profile=repeatable requires NES, SNES, GB/GBC, Game Gear/Master System, Mega Drive, headless PSP, or PC-98 with the NP2kai backend"
    );
    assert_eq!(out["adapter"], "mesen2");
    assert_eq!(link.calls, 1, "only the preflight status call is allowed");
}

#[test]
fn launch_refuses_missing_adapter_binary_with_precondition() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let disc = tmp.path().join("disc.gdi");
    std::fs::write(&disc, b"fake gdi").unwrap();
    let empty_path = tmp.path().join("empty-path");
    let home = tmp.path().join("home");
    let build_home = tmp.path().join("flycast-build");
    std::fs::create_dir_all(&empty_path).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&build_home).unwrap();

    let old_flycast_app = std::env::var_os("FLYCAST_APP");
    let old_emu_home = std::env::var_os("EMUCAP_EMU_HOME");
    let old_build_home = std::env::var_os("EMUCAP_FLYCAST_BUILD_HOME");
    let old_home = std::env::var_os("HOME");
    let old_path = std::env::var_os("PATH");

    std::env::set_var("FLYCAST_APP", tmp.path().join("missing-flycast"));
    std::env::set_var("EMUCAP_EMU_HOME", tmp.path().join("emu-home"));
    std::env::set_var("EMUCAP_FLYCAST_BUILD_HOME", &build_home);
    std::env::set_var("HOME", &home);
    std::env::set_var("PATH", &empty_path);

    let mut link = NotConnectedPortLink::new();
    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: disc.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("dc".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    match old_flycast_app {
        Some(v) => std::env::set_var("FLYCAST_APP", v),
        None => std::env::remove_var("FLYCAST_APP"),
    }
    match old_emu_home {
        Some(v) => std::env::set_var("EMUCAP_EMU_HOME", v),
        None => std::env::remove_var("EMUCAP_EMU_HOME"),
    }
    match old_build_home {
        Some(v) => std::env::set_var("EMUCAP_FLYCAST_BUILD_HOME", v),
        None => std::env::remove_var("EMUCAP_FLYCAST_BUILD_HOME"),
    }
    match old_home {
        Some(v) => std::env::set_var("HOME", v),
        None => std::env::remove_var("HOME"),
    }
    match old_path {
        Some(v) => std::env::set_var("PATH", v),
        None => std::env::remove_var("PATH"),
    }

    assert_eq!(out["launched"], serde_json::json!(false));
    assert_eq!(
        out["reason"],
        serde_json::json!("adapter binary is unavailable")
    );
    assert_eq!(out["adapter"], serde_json::json!("flycast"));
    assert_eq!(
        out["preconditions"]["adapter_binary"]["available"],
        serde_json::json!(false)
    );
    assert!(out["preconditions"]["build_required"]
        .as_str()
        .is_some_and(|s| s.contains("FLYCAST_APP")
            && s.contains("default install")
            && s.contains("PATH")));
    assert_eq!(link.calls, 1);
}

#[test]
fn launch_refuses_missing_pc98_bridge_with_precondition() {
    let _guard = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let disk = tmp.path().join("game.hdi");
    let fake_mame = tmp
        .path()
        .join(if cfg!(windows) { "mame.exe" } else { "mame" });
    std::fs::write(&disk, b"fake hdi").unwrap();
    std::fs::write(&fake_mame, b"fake mame").unwrap();
    make_executable(&fake_mame);

    let old_mame_bin = std::env::var_os("MAME_BIN");
    let old_bridge_bin = std::env::var_os("EMUCAP_PC98_BRIDGE_BIN");
    let old_bridge = std::env::var_os("EMUCAP_PC98_BRIDGE");
    std::env::set_var("MAME_BIN", &fake_mame);
    std::env::set_var("EMUCAP_PC98_BRIDGE", "rust");
    std::env::set_var("EMUCAP_PC98_BRIDGE_BIN", tmp.path().join("missing-bridge"));

    let mut link = NotConnectedPortLink::new();
    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: disk.display().to_string(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("pc98".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    match old_mame_bin {
        Some(v) => std::env::set_var("MAME_BIN", v),
        None => std::env::remove_var("MAME_BIN"),
    }
    match old_bridge_bin {
        Some(v) => std::env::set_var("EMUCAP_PC98_BRIDGE_BIN", v),
        None => std::env::remove_var("EMUCAP_PC98_BRIDGE_BIN"),
    }
    match old_bridge {
        Some(v) => std::env::set_var("EMUCAP_PC98_BRIDGE", v),
        None => std::env::remove_var("EMUCAP_PC98_BRIDGE"),
    }

    assert_eq!(out["launched"], serde_json::json!(false));
    assert_eq!(
        out["reason"],
        serde_json::json!("mame_pc98 bridge is unavailable")
    );
    assert_eq!(
        out["preconditions"]["adapter_binary"]["available"],
        serde_json::json!(true)
    );
    assert_eq!(
        out["preconditions"]["bridge"]["available"],
        serde_json::json!(false)
    );
    assert!(out["preconditions"]["bridge"]["error"]
        .as_str()
        .is_some_and(|s| s.contains("EMUCAP_PC98_BRIDGE_BIN")));
    assert_eq!(link.calls, 1);
}

#[test]
fn launch_refuses_occupied_port_before_spawn() {
    let mut link = MismatchLink::new();
    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: "/tmp/game.md".into(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("md".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: None,
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    assert_eq!(out["launched"], serde_json::json!(false));
    assert_eq!(
        out["status"]["occupied_by_foreign"],
        serde_json::json!(true)
    );
    assert_eq!(
        out["status"]["occupant"]["name"],
        serde_json::json!("foreign")
    );
    assert_eq!(link.calls, 1);
}

/// This session already has a live, connected emulator on its listening port.
struct ConnectedLink {
    caps: Capabilities,
    calls: usize,
}

impl ConnectedLink {
    fn new() -> Self {
        let mut caps = Capabilities::empty();
        // emulator_identity is injected from the link's advertised identity, not the status body.
        caps.identity = EmulatorIdentity {
            system: Some("pc98".into()),
            adapter: Some("mame-pc98-rust-gdb".into()),
            name: Some("existing-A".into()),
            content: Some("/tmp/existing.hdm".into()),
            ..Default::default()
        };
        Self { caps, calls: 0 }
    }
}

impl EmulatorLink for ConnectedLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.calls += 1;
        Ok(serde_json::json!({ "connected": true, "system": "pc98" }))
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(47811)
    }

    fn session_token(&self) -> Option<&str> {
        Some("test-token")
    }
}

#[test]
fn launch_refuses_when_this_session_already_connected() {
    let mut link = ConnectedLink::new();
    let out = make_launch(
        &mut link,
        &LaunchArgs {
            content_path: "/tmp/second.hdm".into(),
            content_path2: None,
            xbox_snapshot_hdd: None,
            system: Some("pc98".into()),
            pc98_backend: None,
            indirect_media_approval: None,
            name: Some("dup-B".into()),
            display: None,
            sound: None,
            pc98_sound_board: None,
            start_frozen: false,
            execution_profile: None,
            battery_path: None,
            replace: false,
        },
    );

    // Refused before any spawn: only the pre-launch status probe ran.
    assert_eq!(out["launched"], serde_json::json!(false));
    assert!(out["reason"]
        .as_str()
        .is_some_and(|s| s.contains("already connected")));
    // The agent is shown what is already attached so it can decide to tear it down.
    assert_eq!(
        out["connected_emulator"]["name"],
        serde_json::json!("existing-A")
    );
    assert_eq!(link.calls, 1);
}

fn write_consistent_hdi(path: &Path, sector_size: u32) {
    let disk_size = sector_size * 2 * 2 * 2;
    let mut bytes = vec![0_u8; 32 + disk_size as usize];
    for (offset, value) in [
        (8, 32_u32),
        (12, disk_size),
        (16, sector_size),
        (20, 2),
        (24, 2),
        (28, 2),
    ] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn pc98_backend_defaults_to_mame_even_when_hdi_geometry_recommends_np2kai() {
    let dir = tempfile::tempdir().unwrap();
    let hdi = dir.path().join("disk.hdi");
    write_consistent_hdi(&hdi, 256);
    let plan = make_launch_plan(
        Some(47821),
        &LaunchPlanArgs {
            content_path: Some(hdi.display().to_string()),
            system: Some("pc98".into()),
            pc98_backend: None,
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["adapter"], "mame_pc98");
    assert_eq!(plan["pc98_backend"]["selected"], "mame");
    assert_eq!(plan["pc98_backend"]["recommendation"]["backend"], "np2kai");
    assert_eq!(
        plan["pc98_backend"]["recommendation"]["selection_is_automatic"],
        false
    );
}

#[test]
fn explicit_np2kai_selection_changes_only_the_pc98_backend() {
    let dir = tempfile::tempdir().unwrap();
    let hdi = dir.path().join("disk.hdi");
    write_consistent_hdi(&hdi, 256);
    let plan = make_launch_plan(
        Some(47822),
        &LaunchPlanArgs {
            content_path: Some(hdi.display().to_string()),
            system: Some("pc98".into()),
            pc98_backend: Some(Pc98BackendArgs::Np2kai),
            indirect_media_approval: None,
        },
    );
    assert_eq!(plan["start_frozen_contract"]["supported"], true);
    assert_eq!(
        plan["start_frozen_contract"]["repeatable_initial_conditions"],
        true
    );
    assert_eq!(plan["adapter"], "np2kai");
    assert_eq!(plan["preferred_launcher"]["args"]["pc98_backend"], "np2kai");
    assert_eq!(
        plan["start_frozen_contract"]["boundary"],
        "pre_first_instruction"
    );

    let rejected = make_launch_plan(
        Some(47822),
        &LaunchPlanArgs {
            content_path: Some(hdi.display().to_string()),
            system: Some("snes".into()),
            pc98_backend: Some(Pc98BackendArgs::Np2kai),
            indirect_media_approval: None,
        },
    );
    assert_eq!(rejected["ready_to_launch"], false);
    assert_eq!(
        rejected["reason"],
        "pc98_backend is supported only for PC-98"
    );
}

#[test]
fn explicit_np2kai_selection_rejects_non_hdi_media_during_planning() {
    let dir = tempfile::tempdir().unwrap();
    let hdm = dir.path().join("disk.hdm");
    std::fs::write(&hdm, b"PC-98 floppy image").unwrap();
    let plan = make_launch_plan(
        Some(47823),
        &LaunchPlanArgs {
            content_path: Some(hdm.display().to_string()),
            system: Some("pc98".into()),
            pc98_backend: Some(Pc98BackendArgs::Np2kai),
            indirect_media_approval: None,
        },
    );

    assert_eq!(plan["ready_to_launch"], false);
    assert!(plan["launch_blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|blocker| blocker
            .as_str()
            .is_some_and(|message| message.contains(".hdi"))));
}
