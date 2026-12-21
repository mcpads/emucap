use super::{bridge_spec, emu_spec, resolve_binary, resolve_bridge, resolve_gdb_port, Launch};

#[cfg(unix)]
#[test]
fn wait_survives_passes_a_living_process_and_flags_an_exited_one() {
    use std::time::Duration;
    // A bridge (or desmume) still alive after the settle passes; one that already exited fails,
    // so a process that dies during startup surfaces as a launch error, not a false success.
    let mut alive = std::process::Command::new("sleep")
        .arg("5")
        .spawn()
        .unwrap();
    assert!(super::wait_survives(alive.id(), Duration::from_millis(400), "died").is_ok());
    let _ = alive.kill();
    let _ = alive.wait();

    let mut dead = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let dead_pid = dead.id();
    let _ = dead.wait(); // reap so the pid is gone
    assert!(super::wait_survives(dead_pid, Duration::from_secs(1), "died").is_err());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn wait_gdb_ready_requires_both_exact_loopback_listeners_to_belong_to_the_process() {
    use std::net::TcpListener;
    use std::time::Duration;

    let arm9 = TcpListener::bind("127.0.0.1:0").unwrap();
    let arm7 = TcpListener::bind("127.0.0.1:0").unwrap();
    let arm9_port = arm9.local_addr().unwrap().port();
    let arm7_port = arm7.local_addr().unwrap().port();
    assert!(super::wait_gdb_ready(
        std::process::id(),
        arm9_port,
        arm7_port,
        Duration::from_secs(2)
    )
    .is_ok());

    // A live unrelated process cannot borrow either listener's readiness identity.
    let mut unrelated = std::process::Command::new("sleep")
        .arg("5")
        .spawn()
        .unwrap();
    let error = super::wait_gdb_ready(
        unrelated.id(),
        arm9_port,
        arm7_port,
        Duration::from_millis(250),
    )
    .unwrap_err();
    assert!(error.to_string().contains("refusing to release"));
    let _ = unrelated.kill();
    let _ = unrelated.wait();

    // A wildcard listener owned by the expected PID does not satisfy the exact bind contract.
    let wildcard = TcpListener::bind("0.0.0.0:0").unwrap();
    let error = super::wait_gdb_ready(
        std::process::id(),
        arm9_port,
        wildcard.local_addr().unwrap().port(),
        Duration::from_millis(250),
    )
    .unwrap_err();
    assert!(error.to_string().contains("refusing to release"));
}
use crate::test_env::{lock_env, EnvGuard};
use std::path::Path;

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(perms.mode() | 0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

fn launch_for<'a>(binary: &'a Path, bridge: &'a Path, log: &'a Path) -> Launch<'a> {
    Launch {
        binary,
        bridge,
        content: "/roms/game.nds",
        log_path: log,
        port: 47800,
        name: Some("nds_session"),
        session_token: Some("token"),
        runtime: None,
        display: false,
        start_frozen: false,
    }
}

#[test]
fn gdb_port_dynamic_allocates_distinct_free_ports() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["NDS_ARM9_GDB_PORT", "NDS_ARM7_GDB_PORT"]);
    std::env::remove_var("NDS_ARM9_GDB_PORT");
    std::env::remove_var("NDS_ARM7_GDB_PORT");
    // 두 예약을 동시에 쥐면 OS가 서로 다른 미사용 포트를 배정한다(파생 +1000/+1001의 인접-세션 겹침 없음).
    let a = resolve_gdb_port("NDS_ARM9_GDB_PORT").unwrap();
    let b = resolve_gdb_port("NDS_ARM7_GDB_PORT").unwrap();
    assert_ne!(a.port, 0);
    assert_ne!(b.port, 0);
    assert_ne!(a.port, b.port);
}

#[test]
fn gdb_port_env_override_wins() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["NDS_ARM9_GDB_PORT"]);
    std::env::set_var("NDS_ARM9_GDB_PORT", "51000");
    assert_eq!(resolve_gdb_port("NDS_ARM9_GDB_PORT").unwrap().port, 51000);
}

#[test]
fn gdb_port_env_override_rejects_non_numeric() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["NDS_ARM7_GDB_PORT"]);
    std::env::set_var("NDS_ARM7_GDB_PORT", "not-a-port");
    let err = resolve_gdb_port("NDS_ARM7_GDB_PORT").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn emu_spec_mirrors_launch_sh_argv() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("desmume-cli");
    let bridge = dir.path().join("bridge");
    let log = dir.path().join("nds.log");
    let l = launch_for(&binary, &bridge, &log);
    let spec = emu_spec(&l, 48800, 48801, "native-debug-token");
    assert_eq!(
        spec.args,
        vec![
            "--arm9gdb",
            "48800",
            "--arm7gdb",
            "48801",
            "--disable-sound",
            "/roms/game.nds",
        ]
    );
    assert!(spec.env.contains(&(
        "EMUCAP_NATIVE_DEBUG_TOKEN".to_string(),
        "native-debug-token".to_string()
    )));
    assert!(!spec
        .env
        .iter()
        .any(|(key, _)| key == "EMUCAP_SESSION_TOKEN"));
}

#[test]
fn launch_rejects_missing_or_empty_session_token_before_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("missing-desmume-cli");
    let bridge = dir.path().join("missing-bridge");
    let log = dir.path().join("nds.log");
    let mut l = launch_for(&binary, &bridge, &log);

    for token in [None, Some("")] {
        l.session_token = token;
        let err = super::launch(&l).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("EMUCAP_SESSION_TOKEN"));
    }
}

#[test]
fn bridge_spec_mirrors_launch_sh_argv_and_env() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("desmume-cli");
    let bridge = dir.path().join("bridge");
    let log = dir.path().join("nds.log");
    let l = launch_for(&binary, &bridge, &log);
    let spec = bridge_spec(&l, 48800, 48801, "native-debug-token");
    assert_eq!(spec.program, bridge);
    assert_eq!(
        spec.args,
        vec!["47800", "127.0.0.1:48800", "127.0.0.1:48801"]
    );
    assert!(spec
        .env
        .contains(&("EMUCAP_CONTENT".to_string(), "/roms/game.nds".to_string())));
    assert!(spec
        .env
        .contains(&("EMUCAP_NAME".to_string(), "nds_session".to_string())));
    assert!(spec
        .env
        .contains(&("EMUCAP_SESSION_TOKEN".to_string(), "token".to_string())));
    assert!(spec.env.contains(&(
        "EMUCAP_NATIVE_DEBUG_TOKEN".to_string(),
        "native-debug-token".to_string()
    )));
}

#[test]
fn native_debug_tokens_are_fresh_and_distinct_from_the_front_session_token() {
    let first = super::new_native_debug_token();
    let second = super::new_native_debug_token();
    assert!(first.starts_with("native-"));
    assert_ne!(first, second);
    assert_ne!(first, "token");
}

#[test]
fn resolve_binary_uses_repo_local_build_headless() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_DESMUME_BIN"]);
    std::env::remove_var("EMUCAP_DESMUME_BIN");
    let dir = tempfile::tempdir().unwrap();
    let cli = dir
        .path()
        .join("adapters/desmume-nds/work/src/desmume/src/frontend/posix/build-headless/cli")
        .join(if cfg!(windows) {
            "desmume-cli.exe"
        } else {
            "desmume-cli"
        });
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(&cli, b"fake desmume-cli").unwrap();
    #[cfg(unix)]
    make_executable(&cli);
    assert_eq!(resolve_binary(dir.path()), Some(cli));
}

#[test]
fn resolve_binary_honors_explicit_env() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_DESMUME_BIN"]);
    let dir = tempfile::tempdir().unwrap();
    let explicit = dir.path().join("my-desmume");
    std::fs::write(&explicit, b"fake").unwrap();
    #[cfg(unix)]
    make_executable(&explicit);
    std::env::set_var("EMUCAP_DESMUME_BIN", &explicit);
    assert_eq!(resolve_binary(dir.path()), Some(explicit));
}

#[test]
fn resolve_binary_missing_returns_none() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_DESMUME_BIN"]);
    std::env::remove_var("EMUCAP_DESMUME_BIN");
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(resolve_binary(dir.path()), None);
}

#[test]
fn resolve_bridge_prefers_release_then_debug() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_NDS_BRIDGE_BIN"]);
    std::env::remove_var("EMUCAP_NDS_BRIDGE_BIN");
    let dir = tempfile::tempdir().unwrap();
    let name = super::bridge_binary_name();
    let debug = dir.path().join("target/debug").join(name);
    std::fs::create_dir_all(debug.parent().unwrap()).unwrap();
    std::fs::write(&debug, b"fake bridge").unwrap();
    #[cfg(unix)]
    make_executable(&debug);
    // Only debug exists → picked.
    assert_eq!(resolve_bridge(dir.path()), Some(debug.clone()));

    let release = dir.path().join("target/release").join(name);
    std::fs::create_dir_all(release.parent().unwrap()).unwrap();
    std::fs::write(&release, b"fake bridge").unwrap();
    #[cfg(unix)]
    make_executable(&release);
    // Release now exists → preferred over debug.
    assert_eq!(resolve_bridge(dir.path()), Some(release));
}

#[test]
fn resolve_bridge_honors_explicit_env() {
    let _lock = lock_env();
    let _env = EnvGuard::new(&["EMUCAP_NDS_BRIDGE_BIN"]);
    let dir = tempfile::tempdir().unwrap();
    let explicit = dir.path().join("my-bridge");
    std::fs::write(&explicit, b"fake").unwrap();
    #[cfg(unix)]
    make_executable(&explicit);
    std::env::set_var("EMUCAP_NDS_BRIDGE_BIN", &explicit);
    assert_eq!(resolve_bridge(dir.path()), Some(explicit));
}

#[test]
fn managed_recording_binds_the_staged_cartridge_and_rejects_a_changed_host() {
    use sha2::{Digest, Sha256};
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("desmume-cli");
    let cart = dir.path().join("Mixed.nds");
    let log = dir.path().join("launch.log");
    let failure = dir.path().join("adapter-failure.json");
    fs::write(&binary, b"native").unwrap();
    fs::write(&cart, b"cartridge").unwrap();
    let lock = include_str!("../../adapters/desmume-nds/upstream.lock");
    let value = |key| {
        lock.lines()
            .filter_map(|l| l.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
            .unwrap()
    };
    let meta = serde_json::json!({"upstream":value("DESMUME_REPO"),
        "commit":value("DESMUME_COMMIT"),"patchset_sha256":value("DESMUME_PATCHSET_SHA256"),
        "binary_sha256":hex::encode(Sha256::digest(b"native"))});
    fs::write(
        dir.path().join("emucap-desmume-build.json"),
        meta.to_string(),
    )
    .unwrap();
    let launch = Launch {
        content: cart.to_str().unwrap(),
        runtime: Some(super::super::RuntimeEnv {
            launch_id: "nds-test",
            adapter_failure_path: &failure,
        }),
        ..launch_for(&binary, &binary, &log)
    };
    let bind = || {
        super::recording::bind(
            &launch,
            emu_spec(&launch, 1, 2, "test"),
            bridge_spec(&launch, 1, 2, "test"),
            false,
        )
    };
    let (native, bridge) = bind().unwrap();
    let staged = dir.path().join("recording-rom").join("Mixed.nds");
    assert_eq!(native.args.last().unwrap(), staged.to_str().unwrap());
    fs::write(&cart, b"replaced source").unwrap();
    assert_eq!(fs::read(&staged).unwrap(), b"cartridge");
    let env = |key| {
        bridge
            .env
            .iter()
            .find(|(k, _)| k == key)
            .unwrap()
            .1
            .as_str()
    };
    let content: serde_json::Value =
        serde_json::from_str(env("EMUCAP_NDS_CONTENT_IDENTITY")).unwrap();
    let host: serde_json::Value = serde_json::from_str(env("EMUCAP_NDS_HOST_BUILD")).unwrap();
    assert_eq!(content["sha256"], hex::encode(Sha256::digest(b"cartridge")));
    assert_eq!(
        host["firmware_manifest_sha256"],
        hex::encode(Sha256::digest(
            serde_json::to_vec(&host["firmware_manifest"]).unwrap()
        ))
    );
    assert!(host["firmware_manifest"].get("rtc").is_none());
    let clock_dir = dir.path().join("fixed");
    fs::create_dir(&clock_dir).unwrap();
    let log = clock_dir.join("launch.log");
    let mut fixed = Launch {
        log_path: &log,
        start_frozen: true,
        content: cart.to_str().unwrap(),
        runtime: Some(super::super::RuntimeEnv {
            launch_id: "nds-test-clock",
            adapter_failure_path: &failure,
        }),
        ..launch_for(&binary, &binary, &log)
    };
    let select = |l: &Launch| {
        super::recording::bind(
            l,
            emu_spec(l, 1, 2, "test"),
            bridge_spec(l, 1, 2, "test"),
            true,
        )
    };
    fixed.display = true;
    assert!(select(&fixed).is_err());
    fixed.display = false;
    fixed.start_frozen = false;
    assert!(select(&fixed).is_err());
    fixed.start_frozen = true;
    let (native, bridge) = select(&fixed).unwrap();
    assert!(native
        .env
        .iter()
        .any(|(k, v)| k == "EMUCAP_NDS_RTC" && v == "NRTC1"));
    let encoded = &bridge
        .env
        .iter()
        .find(|(k, _)| k == "EMUCAP_NDS_HOST_BUILD")
        .unwrap()
        .1;
    let attested: serde_json::Value = serde_json::from_str(encoded).unwrap();
    assert_eq!(attested["firmware_manifest"]["rtc"], "NRTC1");
    assert_eq!(
        attested["firmware_manifest_sha256"],
        hex::encode(Sha256::digest(
            serde_json::to_vec(&attested["firmware_manifest"]).unwrap()
        ))
    );
    assert_ne!(
        attested["firmware_manifest_sha256"],
        host["firmware_manifest_sha256"]
    );
    fs::write(&binary, b"different executable").unwrap();
    assert!(bind().unwrap_err().to_string().contains("pinned build"));
}

#[test]
fn legacy_nds_host_suppresses_inherited_recording_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("desmume-cli");
    let log = dir.path().join("launch.log");
    let failure = dir.path().join("adapter-failure.json");
    let launch = Launch {
        runtime: Some(super::super::RuntimeEnv {
            launch_id: "no-sidecar",
            adapter_failure_path: &failure,
        }),
        ..launch_for(&binary, &binary, &log)
    };
    let (native, bridge) = super::recording::bind(
        &launch,
        emu_spec(&launch, 1, 2, "test"),
        bridge_spec(&launch, 1, 2, "test"),
        false,
    )
    .unwrap();
    assert!(native
        .env
        .iter()
        .any(|(k, v)| k == "EMUCAP_NDS_RTC" && v.is_empty()));
    assert_eq!(native.args.last().unwrap(), launch.content);
    for key in ["EMUCAP_NDS_HOST_BUILD", "EMUCAP_NDS_CONTENT_IDENTITY"] {
        assert!(bridge.env.iter().any(|(k, v)| k == key && v.is_empty()));
    }
}
