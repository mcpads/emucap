//! Contract tests for the live regression and determinism executor.
use super::*;
use crate::track::observe::ObserveSpec;

/// 결정론 재현 판정 구동기 테스트용 목. read_memory/screenshot 응답을 큐에서 순서대로
/// 돌려줘 "재생마다 다른 관측치"를 흉내낼 수 있다. probe도 큐로.
pub(crate) struct DetReplayLink {
    caps: crate::live::link::Capabilities,
    obs_queue: std::collections::VecDeque<&'static str>, // read_memory hex
    probe_failure: Option<LinkError>,
    probe_queue: std::collections::VecDeque<&'static str>,
    poll_events: std::collections::VecDeque<serde_json::Value>,
    state_restore: Option<serde_json::Value>,
    read_memory_calls: usize,
    read_memory_fail_on: Option<usize>,
}
impl DetReplayLink {
    pub(crate) fn new(methods: &[&str]) -> Self {
        Self {
            caps: crate::live::link::Capabilities {
                protocol_version: 1,
                methods: methods.iter().map(|m| (*m).to_string()).collect(),
                memory_types: vec![],
                memory_regions: vec![],
                breakpoint_kinds: vec![],
                contracts: crate::contracts::ContractAdvertisement::Unreported,
                recording: None,
                features: Default::default(),
                identity: crate::live::link::EmulatorIdentity::default(),
            },
            obs_queue: std::collections::VecDeque::new(),
            probe_failure: None,
            probe_queue: std::collections::VecDeque::new(),
            poll_events: std::collections::VecDeque::new(),
            state_restore: None,
            read_memory_calls: 0,
            read_memory_fail_on: None,
        }
    }
    pub(crate) fn obs(mut self, hexes: &[&'static str]) -> Self {
        self.obs_queue = hexes.iter().copied().collect();
        self
    }
    fn probes(mut self, hexes: &[&'static str]) -> Self {
        self.probe_queue = hexes.iter().copied().collect();
        self
    }
    fn fail_read_memory_on(mut self, n: usize) -> Self {
        self.read_memory_fail_on = Some(n);
        self
    }
}
impl EmulatorLink for DetReplayLink {
    fn capabilities(&self) -> &crate::live::link::Capabilities {
        &self.caps
    }
    fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        match method {
            "reset"
            | "load_state"
            | "pause"
            | "set_input"
            | "step"
            | "set_breakpoint"
            | "clear_all_breakpoints"
            | "resume" => Ok(serde_json::json!({})),
            "status" => {
                let mut s = serde_json::json!({"connected": true, "state": "frozen"});
                if let Some(sr) = &self.state_restore {
                    s["state_restore"] = sr.clone();
                }
                Ok(s)
            }
            "poll_events" => Ok(self
                .poll_events
                .pop_front()
                .unwrap_or_else(|| serde_json::json!({"events": []}))),
            "read_memory" => {
                self.read_memory_calls += 1;
                if self.read_memory_fail_on == Some(self.read_memory_calls) {
                    return Err(LinkError::Protocol("injected read_memory failure".into()));
                }
                let hex = self.obs_queue.pop_front().unwrap_or("00");
                Ok(serde_json::json!({ "hex": hex }))
            }
            "probe" => {
                if let Some(error) = self.probe_failure.take() {
                    return Err(error);
                }
                let hex = self.probe_queue.pop_front().unwrap_or("00");
                Ok(serde_json::json!({
                    "status":"completed",
                    "state":"frozen",
                    "requested_frames":params["frame"],
                    "completed_frames":params["frame"],
                    "hex":hex
                }))
            }
            other => Err(LinkError::Protocol(format!("unexpected: {other}"))),
        }
    }
}

/// reset 시작 + 빈 movie인 InputReplay 케이스 디렉토리(case.json 포함).
pub(crate) fn det_input_case(
    anchor: Option<Predicate>,
) -> (tempfile::TempDir, std::path::PathBuf, regression::Case) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("c");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("inputs.movie"), "0:enter\n").unwrap();
    let case = regression::Case {
        format_version: regression::CASE_FORMAT_VERSION,
        id: "c".into(),
        description: "det".into(),
        rom: regression::RomRef {
            sha1: "unused".into(),
            path_hint: "x".into(),
        },
        repro: regression::Repro::InputReplay {
            start: "reset".into(),
            movie: "inputs.movie".into(),
            anchor,
        },
        predicate: Predicate {
            memory_type: "w".into(),
            address: 0,
            length: 2,
            op: CmpOp::Eq,
            value: 0,
        },
        expect: regression::Expect::Absent,
    };
    regression::save_case(&dir, &case).unwrap();
    (tmp, dir, case)
}

#[test]
fn determinism_equal_hashes_is_reproducible() {
    let (_t, dir, case) = det_input_case(None);
    let mut link = DetReplayLink::new(&[
        "reset",
        "pause",
        "set_input",
        "step",
        "read_memory",
        "clear_all_breakpoints",
    ])
    .obs(&["aa", "aa"]); // 두 재생 동일
    let r = verify_determinism_core(
        &mut link,
        &dir,
        &case,
        &ObserveSpec::Memory {
            memory_type: "w".into(),
            address: 0,
            length: 1,
        },
        2,
    );
    assert_eq!(r.outcome, DetOutcome::Reproducible);
    assert_eq!(r.hashes.len(), 2);
}

#[test]
fn rom_identity_hash_comparison_is_case_insensitive() {
    let sha1 = "08695F636F9FDF6E934E7AAE8B7BBBE4E67E100E";
    let info = serde_json::json!({"sha1": sha1});
    assert!(rom_hash_matches(&info, &sha1.to_ascii_lowercase()));
    assert!(!rom_hash_matches(
        &info,
        "18695f636f9fdf6e934e7aae8b7bbbe4e67e100e"
    ));
}

#[test]
fn mednafen_cartridge_cases_compare_like_digests() {
    let sha1 = "08695F636F9FDF6E934E7AAE8B7BBBE4E67E100E";
    let md5 = "0f4a254db1b41abf3bd89d0560322055";
    for media in ["md", "ngp", "ngc", "ws", "wsc", "pce"] {
        let mut info = serde_json::json!({
            "adapter": "mednafen", "media_type": media, "content_md5": md5, "sha1": sha1
        });
        assert!(rom_hash_matches(&info, &sha1.to_ascii_lowercase()));
        assert!(rom_hash_matches(&info, md5));
        assert!(!rom_hash_matches(&info, &"0".repeat(40)));
        assert!(!rom_hash_matches(&info, &"0".repeat(32)));
        info["sha1"] = "skipped:too_large".into();
        assert!(!rom_hash_matches(&info, sha1));
    }
    for media in ["cue", "m3u", "ccd", "toc"] {
        let info = serde_json::json!({
            "adapter": "mednafen", "media_type": media, "content_md5": md5, "sha1": sha1
        });
        assert!(!rom_hash_matches(&info, sha1));
        assert!(rom_hash_matches(&info, md5));
    }
}

#[test]
fn determinism_differing_hashes_is_not_reproducible() {
    let (_t, dir, case) = det_input_case(None);
    let mut link = DetReplayLink::new(&[
        "reset",
        "pause",
        "set_input",
        "step",
        "read_memory",
        "clear_all_breakpoints",
    ])
    .obs(&["aa", "bb"]); // 재생 간 다름
    let r = verify_determinism_core(
        &mut link,
        &dir,
        &case,
        &ObserveSpec::Memory {
            memory_type: "w".into(),
            address: 0,
            length: 1,
        },
        2,
    );
    assert_eq!(r.outcome, DetOutcome::NotReproducible);
}

#[test]
fn determinism_aborts_on_second_replay_error() {
    // 재생1 read_memory ok, 재생2 read_memory 실패 → MeasurementInvalid(repro_error),
    // 조용히 Reproducible로 떨어지지 않음(어느 재생이든 Err면 중단).
    let (_t, dir, case) = det_input_case(None);
    let mut link = DetReplayLink::new(&[
        "reset",
        "pause",
        "set_input",
        "step",
        "read_memory",
        "clear_all_breakpoints",
    ])
    .obs(&["aa"])
    .fail_read_memory_on(2);
    let r = verify_determinism_core(
        &mut link,
        &dir,
        &case,
        &ObserveSpec::Memory {
            memory_type: "w".into(),
            address: 0,
            length: 1,
        },
        2,
    );
    assert!(matches!(r.outcome, DetOutcome::MeasurementInvalid(_)));
    assert_ne!(r.outcome, DetOutcome::Reproducible);
}

#[test]
fn determinism_anchor_miss_is_measurement_invalid_not_drift() {
    let (_t, dir, case) = det_input_case(Some(Predicate {
        memory_type: "w".into(),
        address: 0x100,
        length: 1,
        op: CmpOp::Eq,
        value: 0,
    }));
    // poll_events 항상 빈 → anchor 미히트
    let mut link = DetReplayLink::new(&[
        "reset",
        "pause",
        "set_input",
        "step",
        "read_memory",
        "clear_all_breakpoints",
        "set_breakpoint",
        "poll_events",
    ]);
    let r = verify_determinism_core(
        &mut link,
        &dir,
        &case,
        &ObserveSpec::Memory {
            memory_type: "w".into(),
            address: 0,
            length: 1,
        },
        2,
    );
    assert_eq!(
        r.outcome,
        DetOutcome::MeasurementInvalid("anchor_miss".into())
    );
}

#[test]
fn savestate_broad_observe_is_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("s");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("deadbeef.mss"), b"x").unwrap();
    let case = regression::Case {
        format_version: regression::CASE_FORMAT_VERSION,
        id: "s".into(),
        description: "s".into(),
        rom: regression::RomRef {
            sha1: "unused".into(),
            path_hint: "x".into(),
        },
        repro: regression::Repro::Savestate {
            state_sha1: "deadbeef".into(),
            advance_frames: 1,
        },
        predicate: Predicate {
            memory_type: "w".into(),
            address: 0,
            length: 1,
            op: CmpOp::Eq,
            value: 0,
        },
        expect: regression::Expect::Absent,
    };
    let mut link = DetReplayLink::new(&["probe", "screenshot"]);
    let r = verify_determinism_core(&mut link, &dir, &case, &ObserveSpec::Screenshot, 2);
    assert_eq!(
        r.outcome,
        DetOutcome::Unsupported("savestate_broad_observe".into())
    );
}

fn savestate_probe_case() -> (tempfile::TempDir, PathBuf, regression::Case) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("s");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("deadbeef.mss"), b"x").unwrap();
    let case = regression::Case {
        format_version: regression::CASE_FORMAT_VERSION,
        id: "s".into(),
        description: "s".into(),
        rom: regression::RomRef {
            sha1: "unused".into(),
            path_hint: "x".into(),
        },
        repro: regression::Repro::Savestate {
            state_sha1: "deadbeef".into(),
            advance_frames: 1,
        },
        predicate: Predicate {
            memory_type: "w".into(),
            address: 0,
            length: 2,
            op: CmpOp::Eq,
            value: 0,
        },
        expect: regression::Expect::Absent,
    };
    (tmp, dir, case)
}

#[test]
fn unsafe_probe_is_a_refusal_without_advance_or_retry() {
    let (_tmp, dir, case) = savestate_probe_case();
    let mut link = DetReplayLink::new(&["probe"]).probes(&["1234"]);
    let refusal = || LinkError::Emulator {
        kind: "unsafe_halt".into(),
        message: "private host detail".into(),
    };
    link.probe_failure = Some(refusal());
    let prepared = prepare_case(&dir, &case).unwrap();
    let verdict = run_prepared_case(&mut link, &prepared, regression_deadline());
    assert!(matches!(verdict, regression::Verdict::ReproError(reason) if reason=="unsafe_halt"));
    link.probe_failure = Some(refusal());
    let observe = ObserveSpec::Memory {
        memory_type: "w".into(),
        address: 0,
        length: 2,
    };
    let result = verify_determinism_core(&mut link, &dir, &case, &observe, 2);
    assert_eq!(
        result.outcome,
        DetOutcome::MeasurementInvalid("repro_error: unsafe_halt".into())
    );
    assert!(result.hashes.is_empty());
    assert_eq!(link.probe_queue.len(), 1);
    assert_ne!(
        probe_failure(LinkError::Protocol("unsafe_halt".into())),
        "unsafe_halt"
    );
}

#[test]
fn savestate_memory_uses_atomic_probe() {
    let (_tmp, dir, case) = savestate_probe_case();
    let mut link = DetReplayLink::new(&["probe"]).probes(&["1234", "1234"]);
    let r = verify_determinism_core(
        &mut link,
        &dir,
        &case,
        &ObserveSpec::Memory {
            memory_type: "w".into(),
            address: 0,
            length: 2,
        },
        2,
    );
    assert_eq!(r.outcome, DetOutcome::Reproducible);
}

#[test]
fn savestate_memory_uses_the_control_composed_probe_when_native_probe_is_absent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("s");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("deadbeef.mss"), b"x").unwrap();
    let case = regression::Case {
        format_version: regression::CASE_FORMAT_VERSION,
        id: "s".into(),
        description: "s".into(),
        rom: regression::RomRef {
            sha1: "unused".into(),
            path_hint: "x".into(),
        },
        repro: regression::Repro::Savestate {
            state_sha1: "deadbeef".into(),
            advance_frames: 1,
        },
        predicate: Predicate {
            memory_type: "w".into(),
            address: 0,
            length: 2,
            op: CmpOp::Eq,
            value: 0,
        },
        expect: regression::Expect::Absent,
    };
    let mut link = DetReplayLink::new(&[
        "status",
        "pause",
        "resume",
        "load_state",
        "step",
        "read_memory",
    ])
    // Each composed probe performs one non-mutating range preflight and one terminal read.
    .obs(&["1234", "1234", "1234", "1234"]);

    let result = verify_determinism_core(
        &mut link,
        &dir,
        &case,
        &ObserveSpec::Memory {
            memory_type: "w".into(),
            address: 0,
            length: 2,
        },
        2,
    );

    assert_eq!(result.outcome, DetOutcome::Reproducible);
}

#[test]
fn default_session_port_does_not_wrap() {
    assert_eq!(default_session_port(47800), 47900);
    assert_eq!(
        default_session_port(65535),
        65535,
        "u16 wrap 금지(saturating)"
    );
    assert_eq!(default_session_port(65500), 65535, "saturating으로 포화");
}

#[test]
fn validate_movie_frames_rejects_absurd_and_nonmonotonic() {
    use crate::analysis::regression::{Movie, MovieFrame};
    let absurd = Movie {
        frames: vec![MovieFrame {
            axes: Default::default(),
            frame: 5_000_000,
            buttons: vec![],
        }],
    };
    assert!(
        validate_movie_frames(&absurd).is_err(),
        "상한 초과 frame은 거부"
    );
    let nonmono = Movie {
        frames: vec![
            MovieFrame {
                axes: Default::default(),
                frame: 10,
                buttons: vec![],
            },
            MovieFrame {
                axes: Default::default(),
                frame: 3,
                buttons: vec![],
            },
        ],
    };
    assert!(
        validate_movie_frames(&nonmono).is_err(),
        "비단조 frame은 거부"
    );
    // 중복 frame도 거부(재생 루프의 조용한 버튼 드롭 방지)
    let dup = Movie {
        frames: vec![
            MovieFrame {
                axes: Default::default(),
                frame: 10,
                buttons: vec![],
            },
            MovieFrame {
                axes: Default::default(),
                frame: 10,
                buttons: vec!["a".into()],
            },
        ],
    };
    assert!(
        validate_movie_frames(&dup).is_err(),
        "중복 frame은 거부(엄격 증가)"
    );
    let ok = Movie {
        frames: vec![
            MovieFrame {
                axes: Default::default(),
                frame: 0,
                buttons: vec![],
            },
            MovieFrame {
                axes: Default::default(),
                frame: 10,
                buttons: vec![],
            },
        ],
    };
    assert!(validate_movie_frames(&ok).is_ok());

    let boundary = Movie {
        frames: vec![MovieFrame {
            axes: Default::default(),
            frame: regression::MAX_REGRESSION_ADVANCES - 1,
            buttons: vec![],
        }],
    };
    assert!(validate_movie_frames(&boundary).is_ok());
    let over = Movie {
        frames: vec![MovieFrame {
            axes: Default::default(),
            frame: regression::MAX_REGRESSION_ADVANCES,
            buttons: vec![],
        }],
    };
    assert!(validate_movie_frames(&over).is_err());
}

struct LazyNoProbe {
    caps: crate::live::link::Capabilities,
    calls: Vec<String>,
}

impl LazyNoProbe {
    fn new() -> Self {
        Self {
            caps: crate::live::link::Capabilities::empty(),
            calls: Vec::new(),
        }
    }
}

impl EmulatorLink for LazyNoProbe {
    fn capabilities(&self) -> &crate::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.calls.push(method.to_string());
        if method == "status" {
            self.caps.protocol_version = 1;
            self.caps.methods = vec!["status".into(), "read_memory".into()];
            return Ok(serde_json::json!({"connected": true, "state": "frozen"}));
        }
        Err(LinkError::Protocol(format!("unexpected call: {method}")))
    }
}

#[test]
fn savestate_regression_without_probe_is_unsupported_after_capability_load() {
    let tmp = tempfile::tempdir().unwrap();
    let case_dir = tmp.path().join("pc98-case");
    std::fs::create_dir_all(&case_dir).unwrap();
    std::fs::write(case_dir.join("missing.mss"), b"state").unwrap();
    let case = regression::Case {
        format_version: regression::CASE_FORMAT_VERSION,
        id: "pc98-case".into(),
        description: "probe 없는 어댑터".into(),
        rom: regression::RomRef {
            sha1: "unused".into(),
            path_hint: "disk.hdi".into(),
        },
        repro: regression::Repro::Savestate {
            state_sha1: "missing".into(),
            advance_frames: 0,
        },
        predicate: Predicate {
            memory_type: "ram".into(),
            address: 0,
            length: 1,
            op: CmpOp::Eq,
            value: 0,
        },
        expect: regression::Expect::Absent,
    };
    let mut link = LazyNoProbe::new();
    let verdict = run_one_case(&mut link, &case_dir, &case);
    assert_eq!(verdict, regression::Verdict::Unsupported);
    assert_eq!(link.calls, vec!["status"]);
}

struct Pc98InputReplayLink {
    caps: crate::live::link::Capabilities,
    calls: Vec<String>,
    read_hex: &'static str,
    state_restore: Option<serde_json::Value>,
    poll_events: Vec<serde_json::Value>,
    fail_call: Option<usize>,
    generation_change_call: Option<usize>,
    delay_after_call: Option<(usize, std::time::Duration)>,
}

impl Pc98InputReplayLink {
    fn new(methods: &[&str], read_hex: &'static str) -> Self {
        Self {
            caps: crate::live::link::Capabilities {
                protocol_version: 1,
                methods: methods.iter().map(|m| (*m).to_string()).collect(),
                memory_types: vec![],
                memory_regions: vec![],
                breakpoint_kinds: vec![],
                contracts: crate::contracts::ContractAdvertisement::Unreported,
                recording: None,
                features: Default::default(),
                identity: crate::live::link::EmulatorIdentity {
                    system: Some("pc98".into()),
                    adapter: Some("mame-pc98-gdb".into()),
                    launch_id: Some("launch-a".into()),
                    ..Default::default()
                },
            },
            calls: Vec::new(),
            read_hex,
            state_restore: None,
            poll_events: Vec::new(),
            fail_call: None,
            generation_change_call: None,
            delay_after_call: None,
        }
    }

    fn with_state_restore(mut self, state_restore: serde_json::Value) -> Self {
        self.state_restore = Some(state_restore);
        self
    }

    fn with_poll_events(mut self, poll_events: Vec<serde_json::Value>) -> Self {
        self.poll_events = poll_events;
        self
    }

    fn with_fail_call(mut self, call: usize) -> Self {
        self.fail_call = Some(call);
        self
    }

    fn with_generation_change_on(mut self, call: usize) -> Self {
        self.generation_change_call = Some(call);
        self
    }

    fn with_delay_after_call(mut self, call: usize, delay: std::time::Duration) -> Self {
        self.delay_after_call = Some((call, delay));
        self
    }
}

impl EmulatorLink for Pc98InputReplayLink {
    fn capabilities(&self) -> &crate::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.calls.push(method.to_string());
        if self.fail_call == Some(self.calls.len()) {
            return Err(LinkError::Timeout);
        }
        if self.generation_change_call == Some(self.calls.len()) {
            self.caps.identity.launch_id = Some("launch-b".into());
        }
        if let Some((call, delay)) = self.delay_after_call {
            if call == self.calls.len() {
                std::thread::sleep(delay);
            }
        }
        match method {
            "reset"
            | "load_state"
            | "pause"
            | "set_input"
            | "step"
            | "set_breakpoint"
            | "clear_all_breakpoints" => Ok(serde_json::json!({})),
            "status" => {
                let mut status = serde_json::json!({"connected": true, "state": "frozen"});
                if let Some(state_restore) = &self.state_restore {
                    status["state_restore"] = state_restore.clone();
                }
                Ok(status)
            }
            "poll_events" => {
                if self.poll_events.is_empty() {
                    Ok(serde_json::json!({"events": []}))
                } else {
                    Ok(self.poll_events.remove(0))
                }
            }
            "read_memory" => Ok(serde_json::json!({"hex": self.read_hex})),
            other => Err(LinkError::Protocol(format!("unexpected call: {other}"))),
        }
    }
}

fn input_replay_case() -> (tempfile::TempDir, std::path::PathBuf, regression::Case) {
    let tmp = tempfile::tempdir().unwrap();
    let case_dir = tmp.path().join("pc98-input");
    std::fs::create_dir_all(&case_dir).unwrap();
    std::fs::write(case_dir.join("inputs.movie"), "0:enter\n").unwrap();
    let case = regression::Case {
        format_version: regression::CASE_FORMAT_VERSION,
        id: "pc98-input".into(),
        description: "PC-98 reset input replay".into(),
        rom: regression::RomRef {
            sha1: "unused".into(),
            path_hint: "disk.hdi".into(),
        },
        repro: regression::Repro::InputReplay {
            start: "reset".into(),
            movie: "inputs.movie".into(),
            anchor: None,
        },
        predicate: Predicate {
            memory_type: "ram".into(),
            address: 0x9000,
            length: 1,
            op: CmpOp::Eq,
            value: 0,
        },
        expect: regression::Expect::Absent,
    };
    (tmp, case_dir, case)
}

#[test]
fn pc98_input_replay_without_probe_can_pass_from_reset() {
    let (_tmp, case_dir, case) = input_replay_case();
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    );
    let verdict = run_one_case(&mut link, &case_dir, &case);
    assert_eq!(verdict, regression::Verdict::Pass);
    assert_eq!(
        link.calls,
        vec![
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "set_input",
            "clear_all_breakpoints",
            "pause"
        ]
    );
}

#[test]
fn oversized_movie_is_rejected_before_any_emulator_call() {
    let (_tmp, case_dir, case) = input_replay_case();
    let movie = std::fs::File::create(case_dir.join("inputs.movie")).unwrap();
    movie
        .set_len(regression::MAX_REGRESSION_MOVIE_BYTES + 1)
        .unwrap();
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    );

    assert!(matches!(
        run_one_case(&mut link, &case_dir, &case),
        regression::Verdict::Invalid(_)
    ));
    assert!(link.calls.is_empty());
}

#[test]
fn movie_row_limit_is_rejected_before_any_emulator_call() {
    let (_tmp, case_dir, case) = input_replay_case();
    let text = (0..=regression::MAX_REGRESSION_MOVIE_ROWS)
        .map(|frame| format!("{frame}:a\n"))
        .collect::<String>();
    std::fs::write(case_dir.join("inputs.movie"), text).unwrap();
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    );

    assert!(matches!(
        run_one_case(&mut link, &case_dir, &case),
        regression::Verdict::Invalid(_)
    ));
    assert!(link.calls.is_empty());
}

#[test]
fn movie_advance_boundary_is_preflighted_without_emulator_calls() {
    let (_tmp, case_dir, case) = input_replay_case();
    std::fs::write(
        case_dir.join("inputs.movie"),
        format!("{}:a\n", regression::MAX_REGRESSION_ADVANCES - 1),
    )
    .unwrap();
    assert_eq!(prepare_case(&case_dir, &case).unwrap().advances(), 5_000);

    std::fs::write(
        case_dir.join("inputs.movie"),
        format!("{}:a\n", regression::MAX_REGRESSION_ADVANCES),
    )
    .unwrap();
    assert!(matches!(
        prepare_case(&case_dir, &case),
        Err(regression::Verdict::Invalid(_))
    ));
}

#[test]
fn suite_aggregate_advance_budget_is_checked_during_preflight() {
    let suite = tempfile::tempdir().unwrap();
    let mut cases = Vec::new();
    for (index, frame) in [2_499u64, 2_500].into_iter().enumerate() {
        let id = format!("case-{index}");
        let dir = suite.path().join(&id);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("inputs.movie"), format!("{frame}:a\n")).unwrap();
        let mut case = input_replay_case().2;
        case.id = id;
        cases.push((dir, case));
    }

    let error = prepare_suite(&cases).unwrap_err();
    assert!(error.contains("suite advances exceed 5000"));
}

#[test]
fn suite_aggregate_movie_bytes_include_every_preflighted_movie() {
    let suite = tempfile::tempdir().unwrap();
    let movie = format!(
        "{}0:a",
        " ".repeat(regression::MAX_REGRESSION_MOVIE_BYTES as usize - 3)
    );
    let mut cases = Vec::new();
    for index in 0..17 {
        let id = format!("case-{index}");
        let dir = suite.path().join(&id);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("inputs.movie"), &movie).unwrap();
        let mut case = input_replay_case().2;
        case.id = id;
        cases.push((dir, case));
    }

    let error = prepare_suite(&cases).unwrap_err();
    assert!(error.contains("suite movies exceed 16777216 aggregate bytes"));
}

#[cfg(unix)]
#[test]
fn input_replay_rejects_a_symlink_movie_member() {
    use std::os::unix::fs::symlink;

    let (tmp, case_dir, case) = input_replay_case();
    let outside = tmp.path().join("outside.movie");
    std::fs::write(&outside, "0:enter\n").unwrap();
    std::fs::remove_file(case_dir.join("inputs.movie")).unwrap();
    symlink(&outside, case_dir.join("inputs.movie")).unwrap();
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    );
    assert!(matches!(
        run_one_case(&mut link, &case_dir, &case),
        regression::Verdict::Invalid(reason) if reason.contains("regular owned file")
    ));
}

#[test]
fn load_state_input_replay_is_unsupported_when_state_is_not_deterministic() {
    let (tmp, case_dir, mut case) = input_replay_case();
    let state_sha1 = "base_state";
    std::fs::write(case_dir.join(format!("{state_sha1}.mss")), b"state").unwrap();
    case.repro = regression::Repro::InputReplay {
        start: state_sha1.into(),
        movie: "inputs.movie".into(),
        anchor: None,
    };
    let mut link = Pc98InputReplayLink::new(
        &[
            "status",
            "load_state",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    )
    .with_state_restore(serde_json::json!({
        "deterministic_replay": false,
        "hidden_device_state": false,
        "post_restore_instruction_exact": false
    }));

    let verdict = run_one_case(&mut link, &case_dir, &case);
    drop(tmp);
    assert_eq!(verdict, regression::Verdict::Unsupported);
    assert_eq!(
        link.calls,
        vec!["status"],
        "unsafe load_state replay must stop before loading or stepping"
    );
}

#[test]
fn load_state_input_replay_can_pass_when_state_is_deterministic() {
    let (tmp, case_dir, mut case) = input_replay_case();
    let state_sha1 = "base_state";
    std::fs::write(case_dir.join(format!("{state_sha1}.mss")), b"state").unwrap();
    case.repro = regression::Repro::InputReplay {
        start: state_sha1.into(),
        movie: "inputs.movie".into(),
        anchor: None,
    };
    let mut link = Pc98InputReplayLink::new(
        &[
            "status",
            "load_state",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    )
    .with_state_restore(serde_json::json!({
        "deterministic_replay": true,
        "hidden_device_state": true,
        "post_restore_instruction_exact": true
    }));

    let verdict = run_one_case(&mut link, &case_dir, &case);
    drop(tmp);
    assert_eq!(verdict, regression::Verdict::Pass);
    assert_eq!(
        link.calls,
        vec![
            "status",
            "load_state",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "set_input",
            "clear_all_breakpoints",
            "pause"
        ]
    );
}

#[test]
fn input_replay_anchor_hit_during_gap_is_polled_before_next_input() {
    let (_tmp, case_dir, mut case) = input_replay_case();
    std::fs::write(case_dir.join("inputs.movie"), "3:enter\n").unwrap();
    case.repro = regression::Repro::InputReplay {
        start: "reset".into(),
        movie: "inputs.movie".into(),
        anchor: Some(Predicate {
            memory_type: "cpu".into(),
            address: 0x1234,
            length: 1,
            op: CmpOp::Eq,
            value: 0,
        }),
    };
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
            "set_breakpoint",
            "poll_events",
        ],
        "01",
    )
    .with_poll_events(vec![
        // arming 전 stale-event 드레인이 첫 poll_events를 소비한다. 이후 pre-poll·
        // step1·step2 순으로 폴링해 2 step 뒤 anchor hit — frame 3 입력 전에 멈춘다.
        serde_json::json!({"events": []}),
        serde_json::json!({"events": []}),
        serde_json::json!({"events": []}),
        serde_json::json!({"events": [{"type": "breakpoint_hit", "address": 0x1234}]}),
    ]);

    let verdict = run_one_case(&mut link, &case_dir, &case);
    assert_eq!(verdict, regression::Verdict::Pass);
    assert_eq!(
        link.calls.iter().filter(|m| m.as_str() == "step").count(),
        2,
        "anchor hit during the empty-frame gap should stop before frame 3 input"
    );
}

#[test]
fn input_replay_failure_boundaries_run_terminal_cleanup() {
    let (_tmp, case_dir, mut case) = input_replay_case();
    std::fs::write(case_dir.join("inputs.movie"), "2:enter\n").unwrap();
    case.repro = regression::Repro::InputReplay {
        start: "reset".into(),
        movie: "inputs.movie".into(),
        anchor: Some(Predicate {
            memory_type: "cpu".into(),
            address: 0x1234,
            length: 1,
            op: CmpOp::Eq,
            value: 0,
        }),
    };
    let methods = [
        "reset",
        "pause",
        "set_input",
        "step",
        "read_memory",
        "clear_all_breakpoints",
        "set_breakpoint",
        "poll_events",
    ];
    let poll_events = vec![
        serde_json::json!({"events": []}),
        serde_json::json!({"events": []}),
        serde_json::json!({"events": []}),
        serde_json::json!({"events": []}),
        serde_json::json!({"events": []}),
    ];

    let mut baseline =
        Pc98InputReplayLink::new(&methods, "01").with_poll_events(poll_events.clone());
    assert_eq!(
        run_one_case(&mut baseline, &case_dir, &case),
        regression::Verdict::DriftSuspected
    );
    let cleanup_start = baseline.calls.len() - 3;
    let failure_points = baseline
        .calls
        .iter()
        .enumerate()
        .filter(|(index, method)| {
            *index < cleanup_start
                && matches!(method.as_str(), "set_input" | "step" | "poll_events")
        })
        .map(|(index, _)| index + 1)
        .collect::<Vec<_>>();
    assert!(!failure_points.is_empty());

    for failure_call in failure_points {
        let mut link = Pc98InputReplayLink::new(&methods, "01")
            .with_poll_events(poll_events.clone())
            .with_fail_call(failure_call);
        let verdict = run_one_case(&mut link, &case_dir, &case);
        assert!(
            matches!(verdict, regression::Verdict::ReproError(_)),
            "call {failure_call} must fail the replay: {verdict:?}"
        );
        assert_eq!(
            &link.calls[link.calls.len() - 3..],
            &["set_input", "clear_all_breakpoints", "pause"],
            "call {failure_call} must enter the one terminal cleanup path"
        );
    }
}

#[test]
fn input_replay_cleanup_failure_is_fail_loud_and_attempts_remaining_cleanup() {
    let (_tmp, case_dir, case) = input_replay_case();
    // reset, pause, body set_input, body step, read_memory, cleanup set_input(fail),
    // clear_all_breakpoints, pause
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    )
    .with_fail_call(6);
    let verdict = run_one_case(&mut link, &case_dir, &case);
    assert!(
        matches!(verdict, regression::Verdict::ReproError(ref error) if error.contains("temporal cleanup failed")),
        "cleanup failure must not be reported as a completed replay: {verdict:?}"
    );
    assert_eq!(
        &link.calls[link.calls.len() - 3..],
        &["set_input", "clear_all_breakpoints", "pause"]
    );
}

#[test]
fn input_replay_deadline_runs_terminal_cleanup() {
    let (_tmp, case_dir, case) = input_replay_case();
    let prepared = prepare_case(&case_dir, &case).unwrap();
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    )
    // reset is call 1 and replay pause is call 2. Expire after pause so the body fails through the
    // same terminal cleanup path used by backend errors.
    .with_delay_after_call(2, std::time::Duration::from_millis(250));
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);

    let verdict = run_prepared_case(&mut link, &prepared, deadline);
    assert!(
        matches!(verdict, regression::Verdict::ReproError(ref error) if error.contains("regression operation exceeded")),
        "deadline must fail the replay: {verdict:?}"
    );
    assert_eq!(
        &link.calls[link.calls.len() - 3..],
        &["set_input", "clear_all_breakpoints", "pause"]
    );
}

#[test]
fn input_replay_generation_change_rejects_cleanup_against_the_new_generation() {
    let (_tmp, case_dir, case) = input_replay_case();
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    )
    .with_generation_change_on(4);

    let verdict = run_one_case(&mut link, &case_dir, &case);
    assert!(
        matches!(verdict, regression::Verdict::ReproError(ref error) if error.contains("launch generation changed")),
        "a generation change must invalidate the replay: {verdict:?}"
    );
    assert_eq!(
        link.calls.last().map(String::as_str),
        Some("read_memory"),
        "cleanup must not mutate the replacement generation"
    );
}

#[test]
fn input_replay_missing_required_method_is_unsupported() {
    let (_tmp, case_dir, case) = input_replay_case();
    let mut link = Pc98InputReplayLink::new(
        &[
            "reset",
            "pause",
            "set_input",
            "read_memory",
            "clear_all_breakpoints",
        ],
        "01",
    );
    let verdict = run_one_case(&mut link, &case_dir, &case);
    assert_eq!(verdict, regression::Verdict::Unsupported);
    assert!(
        link.calls.is_empty(),
        "missing method should be gated before replay"
    );
}

#[test]
fn parse_observe_memory_rejects_zero_length() {
    let r = parse_observe_spec(Some("memory"), Some("w".into()), Some(0), Some(0));
    assert!(r.is_err());
}

#[test]
fn composite_regression_never_falls_back_when_live_identity_is_unavailable() {
    let mut link = DetReplayLink::new(&[]);
    assert!(!rom_mismatch(&mut link, "legacy", regression_deadline()));
    assert!(rom_mismatch(
        &mut link,
        &format!("sha256-{}", "0".repeat(64)),
        regression_deadline()
    ));
}
