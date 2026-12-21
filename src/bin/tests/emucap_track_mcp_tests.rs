use super::*;
use std::sync::{Mutex as StdMutex, MutexGuard};
use tempfile::TempDir;

/// EMUCAP_TRACK_ROOT를 임시 디렉터리로 둔다. 환경변수는 프로세스 전역이라 직렬화 lock으로
/// 테스트 간 간섭을 막는다(반환한 guard가 살아있는 동안 단독 점유). guard와 TempDir를 함께
/// 돌려줘 .await을 지나도 유효하다.
fn temp_env() -> (TempDir, MutexGuard<'static, ()>) {
    static ENV_LOCK: StdMutex<()> = StdMutex::new(());
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new().unwrap();
    std::env::set_var("EMUCAP_TRACK_ROOT", dir.path());
    (dir, guard)
}

/// CallToolResult의 텍스트 본문을 추출한다(검증용).
fn body_text(r: &CallToolResult) -> String {
    r.content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("")
}

fn contains_hangul(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7af}'
        )
    })
}

#[test]
fn server_info_identifies_the_tracking_binary() {
    let info = EmucapTrack::new().get_info();
    assert_eq!(info.server_info.name, "emucap-track-mcp");
    assert_eq!(info.server_info.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(info.instructions.as_deref(), Some(SERVER_INSTRUCTIONS));
}

#[test]
fn tracking_mcp_consumer_metadata_is_english() {
    let server = EmucapTrack::new();
    let instructions = server.get_info().instructions.unwrap_or_default();
    let tools = serde_json::to_string(&server.tool_router.list_all()).unwrap();
    assert!(!contains_hangul(&instructions), "{instructions}");
    assert!(!contains_hangul(&tools), "{tools}");
}

#[tokio::test]
async fn get_run_classifies_missing_and_unsafe_identifiers() {
    let (_dir, _guard) = temp_env();
    let server = EmucapTrack::new();

    let missing = server
        .get_run(Parameters(GetRunArgs {
            rom_sha1: "rom-safe".into(),
            run_id: "run-missing".into(),
        }))
        .await;
    assert_eq!(missing.is_error, Some(true));
    let body: serde_json::Value = serde_json::from_str(&body_text(&missing)).unwrap();
    assert_eq!(body["error"]["code"], "run_not_found");
    assert!(!body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("os error"));

    let invalid = server
        .get_run(Parameters(GetRunArgs {
            rom_sha1: "rom-safe".into(),
            run_id: "../outside".into(),
        }))
        .await;
    assert_eq!(invalid.is_error, Some(true));
    let body: serde_json::Value = serde_json::from_str(&body_text(&invalid)).unwrap();
    assert_eq!(body["error"]["code"], "invalid_identifier");
}

#[tokio::test]
async fn run_start_binds_active_and_log_metric_round_trips() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    let s = EmucapTrack::new();
    // log_metric before run_start → 활성 run 없음 에러
    let r = s
        .log_metric(Parameters(LogMetricArgs {
            key: "k".into(),
            value: 1.0,
        }))
        .await;
    assert_eq!(r.is_error, Some(true));

    // run_start binds active
    let r = s
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-a".into(),
            connection_ref: Some("port:1".into()),
            goal: Some("font".into()),
            description: None,
            tags: vec!["t".into()],
        }))
        .await;
    assert_ne!(r.is_error, Some(true));
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    let run_id = v["run_id"].as_str().unwrap().to_string();
    assert_eq!(v["rom_sha1"], "sha-a");
    // active 바인딩 확인
    assert_eq!(
        s.active_run.lock().unwrap().as_ref().unwrap().run_id,
        run_id
    );

    // now log_metric succeeds
    let r = s
        .log_metric(Parameters(LogMetricArgs {
            key: "frames".into(),
            value: 42.0,
        }))
        .await;
    assert_ne!(r.is_error, Some(true));

    // 디스크에 기록된 값을 확인
    let run = emucap::track::store::load_run(root, "sha-a", &run_id).unwrap();
    assert_eq!(run.status, emucap::track::model::RunStatus::Running);
    assert!(run
        .metrics
        .iter()
        .any(|m| m.key == "frames" && m.value == 42.0));
}

#[tokio::test]
async fn run_finish_clears_active() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    let s = EmucapTrack::new();
    let r = s
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-b".into(),
            connection_ref: None,
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    let run_id = v["run_id"].as_str().unwrap().to_string();

    let r = s
        .run_finish(Parameters(RunFinishArgs {
            status: Some("done".into()),
            run_id: None,
        }))
        .await;
    assert_ne!(r.is_error, Some(true));
    assert!(s.active_run.lock().unwrap().is_none());
    let run = emucap::track::store::load_run(root, "sha-b", &run_id).unwrap();
    assert_eq!(run.status, emucap::track::model::RunStatus::Done);
}

#[tokio::test]
async fn run_finish_by_id_recovers_orphan() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    // 디스크에 직접 running run을 만들고(고아), 새 서버 인스턴스로 id 종료
    let now = emucap::track::clock::now_rfc3339();
    let run = emucap::track::ops::create_run(
        root,
        &emucap::track::id::UlidGen,
        &now,
        "sha-c",
        None,
        None,
        vec![],
        None,
    )
    .unwrap();
    let s = EmucapTrack::new(); // active 없음
    let r = s
        .run_finish(Parameters(RunFinishArgs {
            status: Some("aborted".into()),
            run_id: Some(run.id.clone()),
        }))
        .await;
    assert_ne!(r.is_error, Some(true));
    let loaded = emucap::track::store::load_run(root, "sha-c", &run.id).unwrap();
    assert_eq!(loaded.status, emucap::track::model::RunStatus::Aborted);
}

#[tokio::test]
async fn log_intervention_records_to_active_run() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    let s = EmucapTrack::new();
    let r = s
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-d".into(),
            connection_ref: None,
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    let run_id = v["run_id"].as_str().unwrap().to_string();

    let r = s
        .log_intervention(Parameters(LogInterventionArgs {
            op: "write_memory".into(),
            args: Some(serde_json::json!({"memory_type": "snesWorkRam", "address": 104})),
            at_frame: Some(7),
            at_event: None,
            frozen_context: true,
        }))
        .await;
    assert_ne!(r.is_error, Some(true));
    let run = emucap::track::store::load_run(root, "sha-d", &run_id).unwrap();
    assert_eq!(run.interventions.len(), 1);
    assert_eq!(run.interventions[0].op, "write_memory");
    assert_eq!(run.interventions[0].at_frame, Some(7));
}

#[tokio::test]
async fn bootstrap_reports_ledger_active_and_orphans() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    // 고아 running run 하나
    let now = emucap::track::clock::now_rfc3339();
    emucap::track::ops::create_run(
        root,
        &emucap::track::id::UlidGen,
        &now,
        "sha-e",
        None,
        None,
        vec![],
        None,
    )
    .unwrap();
    let s = EmucapTrack::new();
    let r = s.bootstrap(Parameters(EmptyArgs::default())).await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    assert_eq!(v["server"], "emucap-track-mcp");
    assert_eq!(v["emulator_less"], true);
    assert_eq!(v["ledger_path"], root.display().to_string());
    assert_eq!(v["active_run"], serde_json::Value::Null);
    assert_eq!(v["host_file_authority"]["memory_import"]["enabled"], false);
    // 고아 running이 노출돼야 한다(복구 후보)
    assert_eq!(v["running_runs"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn log_artifact_requires_an_explicit_import_root_without_mutating_the_ledger() {
    let (ledger, _guard) = temp_env();
    let server = EmucapTrack::new();
    let started = server
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "artifact-root-required".into(),
            connection_ref: None,
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let started: serde_json::Value = serde_json::from_str(&body_text(&started)).unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let artifact = ledger.path().join("evidence.bin");
    std::fs::write(&artifact, b"evidence").unwrap();

    let rejected = server
        .log_artifact(Parameters(LogArtifactArgs {
            kind: "evidence".into(),
            path: artifact.display().to_string(),
        }))
        .await;
    assert_eq!(rejected.is_error, Some(true));
    let body: serde_json::Value = serde_json::from_str(&body_text(&rejected)).unwrap();
    assert_eq!(body["error"]["code"], "invalid_request");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains(emucap::mcp_files::EMUCAP_MEMORY_IMPORT_ROOT));
    assert!(
        emucap::track::store::load_run(ledger.path(), "artifact-root-required", run_id,)
            .unwrap()
            .artifacts
            .is_empty()
    );
}

#[tokio::test]
async fn log_artifact_hashes_an_authorized_member_from_the_import_handle() {
    let (ledger, _guard) = temp_env();
    let imports = tempfile::tempdir().unwrap();
    let artifact = imports.path().join("evidence.bin");
    std::fs::write(&artifact, b"evidence").unwrap();
    let import_root = emucap::mcp_files::MemoryImportRoot::open(imports.path()).unwrap();
    let server = EmucapTrack::with_file_roots(Some(import_root), None);
    let started = server
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "authorized-artifact".into(),
            connection_ref: None,
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let started: serde_json::Value = serde_json::from_str(&body_text(&started)).unwrap();
    let run_id = started["run_id"].as_str().unwrap();

    let logged = server
        .log_artifact(Parameters(LogArtifactArgs {
            kind: "evidence".into(),
            path: artifact.display().to_string(),
        }))
        .await;
    assert_ne!(logged.is_error, Some(true));
    let run = emucap::track::store::load_run(ledger.path(), "authorized-artifact", run_id).unwrap();
    assert_eq!(run.artifacts.len(), 1);
    assert_eq!(
        run.artifacts[0].sha256,
        "ee8250fb76e094b34b471f13a73dbbe51d1ae142e9df59d7c0d31ec20f0a0a8e"
    );
    let bootstrap = server.bootstrap(Parameters(EmptyArgs::default())).await;
    let bootstrap: serde_json::Value = serde_json::from_str(&body_text(&bootstrap)).unwrap();
    assert_eq!(
        bootstrap["host_file_authority"]["memory_import"]["enabled"],
        true
    );
}

#[test]
fn artifact_import_keeps_cwd_relative_support_without_a_git_root() {
    let current = std::path::Path::new("/workspace-without-git");
    assert_eq!(
        resolve_artifact_import_path(std::path::Path::new("evidence/shot.png"), None, current),
        current.join("evidence/shot.png")
    );
    assert_eq!(
        resolve_artifact_import_path(
            std::path::Path::new("evidence/shot.png"),
            Some(std::path::Path::new("/repository")),
            current,
        ),
        std::path::Path::new("/repository/evidence/shot.png")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn log_artifact_import_denials_do_not_distinguish_outside_links_or_missing_paths() {
    use std::os::unix::fs::symlink;

    let (_ledger, _guard) = temp_env();
    let parent = tempfile::tempdir().unwrap();
    let imports = parent.path().join("imports");
    std::fs::create_dir(&imports).unwrap();
    let outside = parent.path().join("outside.bin");
    std::fs::write(&outside, b"secret").unwrap();
    let symlink_path = imports.join("link.bin");
    symlink(&outside, &symlink_path).unwrap();
    let hardlink_path = imports.join("hardlink.bin");
    std::fs::hard_link(&outside, &hardlink_path).unwrap();
    let import_root = emucap::mcp_files::MemoryImportRoot::open(&imports).unwrap();
    let server = EmucapTrack::with_file_roots(Some(import_root), None);
    server
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "artifact-denials".into(),
            connection_ref: None,
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;

    let mut messages = Vec::new();
    for path in [
        outside,
        parent.path().join("missing.bin"),
        symlink_path,
        hardlink_path,
    ] {
        let rejected = server
            .log_artifact(Parameters(LogArtifactArgs {
                kind: "evidence".into(),
                path: path.display().to_string(),
            }))
            .await;
        assert_eq!(rejected.is_error, Some(true));
        let body: serde_json::Value = serde_json::from_str(&body_text(&rejected)).unwrap();
        assert_eq!(body["error"]["code"], "invalid_request");
        messages.push(body["error"]["message"].as_str().unwrap().to_string());
    }
    assert!(messages.windows(2).all(|pair| pair[0] == pair[1]));
}

#[tokio::test]
async fn run_start_resumes_same_connection_and_rom_without_new_run() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    // 세션 시작: run R1
    let s1 = EmucapTrack::new();
    let r = s1
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-a".into(),
            connection_ref: Some("port:1".into()),
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    let r1 = v["run_id"].as_str().unwrap().to_string();
    assert!(v.get("resumed").is_none(), "첫 run_start은 resume 아님");

    // /mcp 재연결 흉내: in-memory active가 사라진 새 서버 인스턴스(같은 원장)
    let s2 = EmucapTrack::new();
    let r = s2
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-a".into(),
            connection_ref: Some("port:1".into()),
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    // 같은 run을 resume — 새 run 만들지 않음
    assert_eq!(v["resumed"], true);
    assert_eq!(v["run_id"], r1);
    assert_eq!(s2.active_run.lock().unwrap().as_ref().unwrap().run_id, r1);
    // 디스크: run 1개뿐이고 여전히 running(파편화·supersede 없음)
    let runs = emucap::track::store::walk_runs(root).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, emucap::track::model::RunStatus::Running);

    // 이어쓰기 동작 확인: resume 후 log_metric 성공
    let r = s2
        .log_metric(Parameters(LogMetricArgs {
            key: "frames".into(),
            value: 9.0,
        }))
        .await;
    assert_ne!(r.is_error, Some(true));
}

#[tokio::test]
async fn run_start_supersedes_on_rom_mismatch_same_connection() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    let s1 = EmucapTrack::new();
    let r = s1
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-a".into(),
            connection_ref: Some("port:1".into()),
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    let r1 = v["run_id"].as_str().unwrap().to_string();

    // 같은 connection이지만 다른 rom → resume 아님(기존 supersede 경로 #56)
    let s2 = EmucapTrack::new();
    let r = s2
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-b".into(),
            connection_ref: Some("port:1".into()),
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    let r2 = v["run_id"].as_str().unwrap().to_string();
    assert!(v.get("resumed").is_none(), "rom 다르면 resume 아님");
    assert_ne!(r1, r2);
    // R1은 superseded(aborted), R2는 running
    assert_eq!(
        emucap::track::store::load_run(root, "sha-a", &r1)
            .unwrap()
            .status,
        emucap::track::model::RunStatus::Aborted
    );
    assert_eq!(
        emucap::track::store::load_run(root, "sha-b", &r2)
            .unwrap()
            .status,
        emucap::track::model::RunStatus::Running
    );
}

#[tokio::test]
async fn run_resume_rebinds_running_run_and_rejects_finished() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    let s1 = EmucapTrack::new();
    let r = s1
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-a".into(),
            connection_ref: Some("port:1".into()),
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    let r1 = v["run_id"].as_str().unwrap().to_string();

    // 재연결: 새 서버, active 없음 → log_metric 에러
    let s2 = EmucapTrack::new();
    let r = s2
        .log_metric(Parameters(LogMetricArgs {
            key: "k".into(),
            value: 1.0,
        }))
        .await;
    assert_eq!(r.is_error, Some(true));

    // run_resume로 명시 재바인딩
    let r = s2
        .run_resume(Parameters(RunResumeArgs { run_id: r1.clone() }))
        .await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    assert_eq!(v["resumed"], true);
    assert_eq!(v["run_id"], r1);
    // 이제 log_metric 성공(이어쓰기)
    let r = s2
        .log_metric(Parameters(LogMetricArgs {
            key: "frames".into(),
            value: 5.0,
        }))
        .await;
    assert_ne!(r.is_error, Some(true));
    let run = emucap::track::store::load_run(root, "sha-a", &r1).unwrap();
    assert!(run
        .metrics
        .iter()
        .any(|m| m.key == "frames" && m.value == 5.0));

    // 종료된 run은 resume 거부
    s2.run_finish(Parameters(RunFinishArgs {
        status: Some("done".into()),
        run_id: None,
    }))
    .await;
    let r = s2
        .run_resume(Parameters(RunResumeArgs { run_id: r1.clone() }))
        .await;
    assert_eq!(r.is_error, Some(true));
}

#[tokio::test]
async fn bootstrap_reports_ledger_path_source() {
    // temp_env는 EMUCAP_TRACK_ROOT를 설정하므로 source=env, 경고 없음
    let (_dir, _g) = temp_env();
    let s = EmucapTrack::new();
    let r = s.bootstrap(Parameters(EmptyArgs::default())).await;
    let v: serde_json::Value = serde_json::from_str(&body_text(&r)).unwrap();
    assert_eq!(v["ledger_path_source"], "env");
    assert!(v.get("ledger_path_warning").is_none());
}

#[tokio::test]
async fn log_finding_requires_rom_or_active() {
    let (_dir, _g) = temp_env();
    let s = EmucapTrack::new();
    // active도 rom_sha1도 없으면 에러
    let r = s
        .log_finding(Parameters(LogFindingArgs {
            rom_sha1: None,
            claim: "x".into(),
            evidence_refs: vec![],
            promoted: false,
        }))
        .await;
    assert_eq!(r.is_error, Some(true));
    // 명시 rom_sha1이면 active 없어도 기록
    let r = s
        .log_finding(Parameters(LogFindingArgs {
            rom_sha1: Some("sha-f".into()),
            claim: "promoted claim".into(),
            evidence_refs: vec![],
            promoted: true,
        }))
        .await;
    assert_ne!(r.is_error, Some(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_tracking_writes_preserve_every_entry() {
    let (dir, _env) = temp_env();
    let server = Arc::new(EmucapTrack::new());
    let started = server
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "concurrent".into(),
            connection_ref: None,
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    assert_ne!(started.is_error, Some(true));
    let run_id = server
        .active_run
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .run_id
        .clone();
    let mut workers = Vec::new();
    for index in 0..32 {
        let server = server.clone();
        workers.push(tokio::spawn(async move {
            server
                .log_metric(Parameters(LogMetricArgs {
                    key: format!("metric-{index}"),
                    value: index as f64,
                }))
                .await
        }));
    }
    for worker in workers {
        assert_ne!(worker.await.unwrap().is_error, Some(true));
    }
    let run = emucap::track::store::load_run(dir.path(), "concurrent", &run_id).unwrap();
    assert_eq!(run.metrics.len(), 32);
    let unique: std::collections::BTreeSet<_> = run.metrics.iter().map(|entry| &entry.id).collect();
    assert_eq!(unique.len(), 32);
}

#[test]
fn cancelled_artifact_request_keeps_ledger_owned_until_worker_finishes() {
    let (dir, _env) = temp_env();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let import_root = emucap::mcp_files::MemoryImportRoot::open(dir.path()).unwrap();
        let server = Arc::new(EmucapTrack::with_file_roots(Some(import_root), None));
        server
            .run_start(Parameters(TrackRunStartArgs {
                rom_sha1: "artifact-race".into(),
                connection_ref: None,
                goal: None,
                description: None,
                tags: vec![],
            }))
            .await;
        let run_id = server
            .active_run
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .run_id
            .clone();
        let path = dir.path().join("evidence.bin");
        std::fs::write(&path, b"evidence").unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            entered.send(()).unwrap();
            wait.recv().unwrap();
        });
        ready.await.unwrap();
        let artifact_server = server.clone();
        let artifact = tokio::spawn(async move {
            artifact_server
                .log_artifact(Parameters(LogArtifactArgs {
                    kind: "evidence".into(),
                    path: path.to_string_lossy().into_owned(),
                }))
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while server.transaction_gate.try_lock().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        artifact.abort();
        assert!(artifact.await.unwrap_err().is_cancelled());
        let finish_server = server.clone();
        let mut finish = tokio::spawn(async move {
            finish_server
                .run_finish(Parameters(RunFinishArgs {
                    status: Some("done".into()),
                    run_id: None,
                }))
                .await
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut finish)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        blocker.await.unwrap();
        assert_ne!(finish.await.unwrap().is_error, Some(true));
        let run = emucap::track::store::load_run(dir.path(), "artifact-race", &run_id).unwrap();
        assert_eq!(run.status, emucap::track::model::RunStatus::Done);
        assert_eq!(run.artifacts.len(), 1);
        assert!(server.active_run.lock().unwrap().is_none());
    });
}

#[tokio::test]
async fn aggregate_admission_failure_preserves_active_run_and_reports_bootstrap_lookup() {
    let (dir, _g) = temp_env();
    let root = dir.path();
    let server = EmucapTrack::new();
    let started = server
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-a".into(),
            connection_ref: Some("conn".into()),
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let started: serde_json::Value = serde_json::from_str(&body_text(&started)).unwrap();
    let id = started["run_id"].as_str().unwrap();
    let mut run = emucap::track::store::load_run(root, "sha-a", id).unwrap();
    run.tags = vec![String::new(); 262_145];
    emucap::track::store::save_run(root, &run).unwrap();
    let path = emucap::track::store::run_dir(root, "sha-a", id)
        .unwrap()
        .join("run.json");
    let before = std::fs::read(&path).unwrap();
    let refused = server
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "sha-b".into(),
            connection_ref: Some("conn".into()),
            goal: None,
            description: None,
            tags: vec![],
        }))
        .await;
    let refused: serde_json::Value = serde_json::from_str(&body_text(&refused)).unwrap();
    assert_eq!(refused["error"]["code"], "resource_limit");
    assert_eq!(
        server.active_run.lock().unwrap().as_ref().unwrap().run_id,
        id
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!root.join("roms/sha-b").exists());
    let direct = server
        .get_run(Parameters(GetRunArgs {
            rom_sha1: "sha-a".into(),
            run_id: id.into(),
        }))
        .await;
    assert_ne!(direct.is_error, Some(true));
    let bootstrap = server.bootstrap(Parameters(EmptyArgs::default())).await;
    let bootstrap: serde_json::Value = serde_json::from_str(&body_text(&bootstrap)).unwrap();
    assert_eq!(bootstrap["ok"], true);
    assert_eq!(bootstrap["running_runs_error"]["code"], "resource_limit");
    assert_eq!(bootstrap["active_run"]["run_id"], id);
    // output_path is not a bypass and cannot overwrite an existing result on refusal.
    let output = root.join("query.json");
    std::fs::write(&output, b"previous").unwrap();
    let result = server
        .query_runs(Parameters(QueryRunsArgs {
            rom_sha1: None,
            goal: None,
            status: None,
            output_path: Some(output.display().to_string()),
        }))
        .await;
    assert_eq!(result.is_error, Some(true));
    assert_eq!(std::fs::read(output).unwrap(), b"previous");
}

#[tokio::test]
async fn direct_run_lifecycle_remains_available_above_scan_element_budget() {
    let (dir, _g) = temp_env();
    let server = EmucapTrack::new();
    let started = server
        .run_start(Parameters(TrackRunStartArgs {
            rom_sha1: "large-direct-run".into(),
            connection_ref: None,
            goal: None,
            description: None,
            tags: vec![String::new(); 262_144],
        }))
        .await;
    assert_ne!(started.is_error, Some(true));
    let started: serde_json::Value = serde_json::from_str(&body_text(&started)).unwrap();
    let id = started["run_id"].as_str().unwrap();
    let logged = server
        .log_metric(Parameters(LogMetricArgs {
            key: "frames".into(),
            value: 1.0,
        }))
        .await;
    assert_ne!(logged.is_error, Some(true));
    let finished = server
        .run_finish(Parameters(RunFinishArgs {
            status: Some("done".into()),
            run_id: None,
        }))
        .await;
    assert_ne!(finished.is_error, Some(true));
    let run = emucap::track::store::load_run(dir.path(), "large-direct-run", id).unwrap();
    assert_eq!(run.status, emucap::track::model::RunStatus::Done);
    assert_eq!(run.metrics.len(), 1);
    assert!(server.active_run.lock().unwrap().is_none());
}

#[tokio::test]
async fn tracking_offload_requires_a_fresh_destination_under_the_export_root() {
    let (_ledger, _guard) = temp_env();
    let export = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let export_root = emucap::mcp_files::McpExportRoot::open(export.path()).unwrap();
    let server = EmucapTrack::with_export_root(Some(export_root));

    let output = export.path().join("runs.json");
    let written = server
        .query_runs(Parameters(QueryRunsArgs {
            rom_sha1: None,
            goal: None,
            status: None,
            output_path: Some(output.display().to_string()),
        }))
        .await;
    assert_ne!(written.is_error, Some(true));
    assert!(output.is_file());

    let protected = outside.path().join("protected.json");
    std::fs::write(&protected, b"previous").unwrap();
    let rejected = server
        .summarize_runs(Parameters(SummarizeRunsArgs {
            goal: None,
            tag: None,
            rom_sha1: None,
            output_path: Some(protected.display().to_string()),
        }))
        .await;
    assert_eq!(rejected.is_error, Some(true));
    assert_eq!(std::fs::read(protected).unwrap(), b"previous");
}

#[tokio::test]
async fn heavy_queries_share_the_tracking_transaction_gate() {
    let (_dir, _g) = temp_env();
    let server = EmucapTrack::new();
    let guard = server.transaction_gate.lock().await;
    assert!(tokio::time::timeout(
        std::time::Duration::from_millis(20),
        server.bootstrap(Parameters(EmptyArgs::default()))
    )
    .await
    .is_err());
    drop(guard);
    let response = server.bootstrap(Parameters(EmptyArgs::default())).await;
    assert_ne!(response.is_error, Some(true));
}
