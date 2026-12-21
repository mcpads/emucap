use super::*;

fn enriched_from(mut v: serde_json::Value, methods: &[&str]) -> serde_json::Value {
    let m: Vec<String> = methods.iter().map(|s| s.to_string()).collect();
    enrich_status_value(&mut v, &m, &[], None);
    let identity = EmulatorIdentity {
        adapter: Some("contract-test".into()),
        system: Some("test".into()),
        ..Default::default()
    };
    let hello = serde_json::json!({
        "contracts": emucap::contracts::advertisement_value(&[])
    });
    enrich_contract_status(
        &mut v,
        &identity,
        &emucap::contracts::advertisement_from_hello(&hello),
    );
    v
}

fn enriched(methods: &[&str]) -> serde_json::Value {
    enriched_from(serde_json::json!({"connected": true}), methods)
}

#[test]
fn connected_status_exposes_generation_bound_debug_selection() {
    let identity = EmulatorIdentity::from_hello(&serde_json::json!({
        "state_groups": ["cpu", "ppu"],
        "cpu_targets": [{
            "id": "arm9",
            "aliases": ["main"],
            "default": true,
            "disassembly_modes": ["auto", "arm", "thumb"]
        }]
    }));
    let mut value = serde_json::json!({
        "connected": true,
        "state_groups": ["stale"],
        "cpu_targets": [{"id":"stale"}]
    });
    enrich_debug_selection(&mut value, &identity);
    assert_eq!(value["state_groups"], serde_json::json!(["cpu", "ppu"]));
    assert_eq!(value["cpu_targets"][0]["id"], "arm9");
    assert_eq!(
        value["cpu_targets"][0]["aliases"],
        serde_json::json!(["main"])
    );
}
fn has_method(v: &serde_json::Value, name: &str) -> bool {
    v["methods"]
        .as_array()
        .map(|a| a.iter().any(|x| x == name))
        .unwrap_or(false)
}
fn notes_contain(v: &serde_json::Value, sub: &str) -> bool {
    v["capability_notes"]
        .as_array()
        .map(|a| {
            a.iter()
                .any(|x| x.as_str().map(|s| s.contains(sub)).unwrap_or(false))
        })
        .unwrap_or(false)
}

#[test]
fn composites_appear_when_deps_met() {
    let v = enriched(&[
        "set_input",
        "press_buttons",
        "step",
        "pause",
        "read_memory",
        "probe",
        "set_breakpoint",
        "watch_register",
        "step_instructions",
        "set_trace",
    ]);
    for c in [
        "tap",
        "pulse_while_running",
        "hold_until",
        "regression_run",
        "verify_determinism",
    ] {
        assert!(has_method(&v, c), "composite {c} missing");
    }
    assert!(
        !has_method(&v, "press_buttons"),
        "wire pulse must not compete with the exact public tap"
    );
    // 의존 충족된 풀셋엔 substitute note가 없다.
    assert!(v.get("capability_notes").is_none());
}

#[test]
fn real_time_button_pulse_is_named_by_its_execution_effect() {
    let value = enriched(&["press_buttons"]);
    assert!(has_method(&value, "pulse_while_running"));
    assert!(!has_method(&value, "press_buttons"));
    assert!(!has_method(&value, "tap"));
}

#[test]
fn touch_modes_are_named_by_ownership_and_terminal_execution_state() {
    let value = enriched(&["touch"]);
    for method in ["hold_touch", "release_touch", "pulse_touch_while_running"] {
        assert!(has_method(&value, method), "missing {method}");
    }
    assert!(!has_method(&value, "touch"));
}

#[test]
fn pointer_composites_require_live_pointer_buttons_and_relative_motion() {
    let value = enriched_from(
        serde_json::json!({
            "connected": true,
            "input_buttons": {
                "buttons": ["enter", "mouse_left", "mouse_right", "mouse_middle"],
                "available": ["enter", "mouse_left", "mouse_right", "mouse_middle"]
            }
        }),
        &["set_input", "step", "pause", "move_pointer"],
    );
    for method in ["move_pointer", "click_pointer", "drag_pointer"] {
        assert!(has_method(&value, method), "missing {method}");
    }

    let no_motion = enriched_from(
        serde_json::json!({
            "connected": true,
            "input_buttons": {"available": ["mouse_left"]}
        }),
        &["set_input", "step", "pause"],
    );
    assert!(has_method(&no_motion, "click_pointer"));
    assert!(!has_method(&no_motion, "drag_pointer"));

    let no_button = enriched_from(
        serde_json::json!({"connected": true, "input_buttons": {"available": ["enter"]}}),
        &["set_input", "step", "pause", "move_pointer"],
    );
    assert!(!has_method(&no_button, "click_pointer"));
    assert!(!has_method(&no_button, "drag_pointer"));
}

#[test]
fn write_memory_exposes_host_input_bounds() {
    let value = enriched(&["write_memory"]);
    assert_eq!(
        value.pointer("/contracts/constraints/memory.write.input_sources"),
        Some(&serde_json::json!(["hex"]))
    );
    assert_eq!(
        value.pointer("/contracts/constraints/memory.write.max_bytes"),
        Some(&serde_json::json!(tools::MAX_WRITE_BYTES))
    );
    assert_eq!(
        value.pointer("/contracts/constraints/memory.write.file_load_timeout_ms"),
        Some(&serde_json::json!(
            crate::memory_write::FILE_LOAD_TIMEOUT_MS
        ))
    );
}

#[test]
fn synchronous_advance_exposes_host_admission_bounds() {
    let value = enriched(&["step", "run_frames"]);
    assert_eq!(
        value.pointer("/contracts/constraints/execution.step.max_count"),
        Some(&serde_json::json!(crate::args::MAX_SYNC_ADVANCE_COUNT))
    );
    assert!(value
        .pointer("/contracts/constraints/execution.run_frames.max_frames")
        .is_none());
    assert!(!value["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "run_frames" || method == "wait_for_running_frames"));
}

#[test]
fn synchronous_advance_uses_smaller_adapter_frame_limit() {
    let value = enriched_from(
        serde_json::json!({
            "connected": true,
            "execution_limits": {
                "max_sync_advance_count": 5_000,
                "frame": {"max_count": 49}
            }
        }),
        &["step", "run_frames"],
    );
    assert_eq!(
        value.pointer("/contracts/constraints/execution.step.max_count"),
        Some(&serde_json::json!(5_000))
    );
    assert!(value
        .pointer("/contracts/constraints/execution.run_frames.max_frames")
        .is_none());
}

#[test]
fn recording_status_projects_only_the_negotiated_generic_capability() {
    use emucap::bundle::recording_manifest::RecordingLimits;
    use emucap::live::recording_capability::{
        RecordingCapability, RecordingCapabilityOrigin, RecordingCapabilityUnit,
        RecordingEventCapability,
    };

    let capability = RecordingCapability {
        revision: emucap::live::recording_capability::INITIAL_RECORDING_CAPABILITY_REVISION.into(),
        origins: vec![RecordingCapabilityOrigin::NextFrameBoundary],
        units: vec![RecordingCapabilityUnit::Frames],
        default_event_classes: vec!["frame_boundary".into()],
        event_classes: vec![RecordingEventCapability {
            id: "frame_boundary".into(),
            contract_sha256: "498fcd52f2fa2327e0af9e9730b4314f0854a6047f57dcde16961b8a4ecb80cd"
                .into(),
            clock_domains: vec!["frame".into()],
            exact: true,
            stoppable: false,
            startable: false,
            filterable_fields: vec![],
        }],
        event_order: None,
        class_accounting: false,
        poll_replay: None,
        poll_replay_origins: vec![],
        input_movie: None,
        state_load: None,
        initial_snapshots: None,
        terminal_snapshots: None,
        terminal_state: None,
        warmup: None,
        repeatability: None,
        limits: RecordingLimits {
            max_frames: 300,
            max_events: 100_000,
            max_bytes: 64 * 1024 * 1024,
            max_line_bytes: 64 * 1024,
            max_host_ms: 30_000,
            progress_interval_ms: 250,
        },
    };
    let mut value = serde_json::json!({"connected": true});
    enrich_recording_capability(&mut value, Some(&capability));
    assert_eq!(
        value.pointer("/recording_capability/origins/0"),
        Some(&serde_json::json!("next_frame_boundary"))
    );
    assert_eq!(
        value.pointer("/recording_capability/limits/max_frames"),
        Some(&serde_json::json!(300))
    );
    let encoded = serde_json::to_string(&value).unwrap().to_ascii_lowercase();
    assert!(!encoded.contains("mesen"));
    assert!(!encoded.contains("snes"));

    let mut absent = serde_json::json!({"connected": true});
    enrich_recording_capability(&mut absent, None);
    assert!(absent.get("recording_capability").is_none());
}

struct RecordingStatusLink {
    caps: emucap::live::link::Capabilities,
    port: Option<u16>,
    binding: emucap::live::continuity::RuntimeBindingState,
}

impl EmulatorLink for RecordingStatusLink {
    fn capabilities(&self) -> &emucap::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        Err(LinkError::NotConnected)
    }

    fn endpoint_port(&self) -> Option<u16> {
        self.port
    }

    fn continuity(&self) -> emucap::live::continuity::ContinuitySnapshot {
        let mut continuity = emucap::live::continuity::ContinuitySnapshot::default();
        continuity.runtime_binding.state = self.binding;
        continuity
    }
}

#[test]
fn connected_status_exposes_recording_only_for_a_bound_direct_generation() {
    use emucap::bundle::recording_manifest::RecordingLimits;
    use emucap::live::recording_capability::{
        RecordingCapability, RecordingCapabilityOrigin, RecordingCapabilityUnit,
        RecordingEventCapability,
    };

    let capability = RecordingCapability {
        revision: emucap::live::recording_capability::INITIAL_RECORDING_CAPABILITY_REVISION.into(),
        origins: vec![RecordingCapabilityOrigin::NextFrameBoundary],
        units: vec![RecordingCapabilityUnit::Frames],
        default_event_classes: vec!["frame_boundary".into()],
        event_classes: vec![RecordingEventCapability {
            id: "frame_boundary".into(),
            contract_sha256: "498fcd52f2fa2327e0af9e9730b4314f0854a6047f57dcde16961b8a4ecb80cd"
                .into(),
            clock_domains: vec!["frame".into()],
            exact: true,
            stoppable: false,
            startable: false,
            filterable_fields: vec![],
        }],
        event_order: None,
        class_accounting: false,
        poll_replay: None,
        poll_replay_origins: vec![],
        input_movie: None,
        state_load: None,
        initial_snapshots: None,
        terminal_snapshots: None,
        terminal_state: None,
        warmup: None,
        repeatability: None,
        limits: RecordingLimits {
            max_frames: 300,
            max_events: 100_000,
            max_bytes: 64 * 1024 * 1024,
            max_line_bytes: 64 * 1024,
            max_host_ms: 30_000,
            progress_interval_ms: 250,
        },
    };
    let caps = emucap::live::link::Capabilities {
        protocol_version: 1,
        methods: vec!["status".into(), "record_window".into()],
        memory_types: vec![],
        memory_regions: vec![],
        breakpoint_kinds: vec![],
        contracts: emucap::contracts::ContractAdvertisement::Unreported,
        recording: Some(capability),
        features: Default::default(),
        identity: EmulatorIdentity::default(),
    };

    for (port, binding, exposed) in [
        (
            Some(47800),
            emucap::live::continuity::RuntimeBindingState::Bound,
            true,
        ),
        (
            None,
            emucap::live::continuity::RuntimeBindingState::Bound,
            false,
        ),
        (
            Some(47800),
            emucap::live::continuity::RuntimeBindingState::Unmanaged,
            false,
        ),
    ] {
        let link = RecordingStatusLink {
            caps: caps.clone(),
            port,
            binding,
        };
        let mut value = serde_json::json!({"connected": true});
        enrich_connected_status(&mut value, &link).unwrap();
        assert_eq!(
            value.get("recording_capability").is_some(),
            exposed,
            "port={port:?} binding={binding:?}"
        );
    }
}

#[test]
fn recording_capture_status_is_bounded_and_omits_private_staging_paths() {
    use emucap::live::capture_capsule::{
        CaptureCapsule, CaptureLeaseIdentity, CaptureState, FilesystemIdentity,
    };

    let mut capsule = CaptureCapsule {
        schema_version: 1,
        capture_id: "capture-test".into(),
        launch_id: "launch-test".into(),
        request_digest_sha256: "11".repeat(32),
        capability_revision: "22".repeat(32),
        output_root: "/private/evidence".into(),
        destination_path: "/private/evidence/capture-test".into(),
        staging_path: "/private/evidence/.capture-test.staging-secret".into(),
        output_root_identity: FilesystemIdentity {
            canonical_path: "/private/evidence".into(),
            device: Some(1),
            inode: Some(2),
            created_at: None,
        },
        staging_owner: None,
        staging_identity: FilesystemIdentity {
            canonical_path: "/private/evidence/.capture-test.staging-secret".into(),
            device: Some(1),
            inode: Some(3),
            created_at: None,
        },
        lease: CaptureLeaseIdentity::current(),
        state: CaptureState::Recording,
        progress: None,
        terminal: None,
        created_at_unix_ms: 1,
        updated_at_unix_ms: 2,
    };

    let projection = recording_capture_projection(&capsule);
    assert_eq!(projection["state"], serde_json::json!("recording"));
    assert_eq!(projection["capture_id"], serde_json::json!("capture-test"));
    let encoded = serde_json::to_string(&projection).unwrap();
    assert!(!encoded.contains("staging"));
    assert!(!encoded.contains("/private/evidence"));
    assert!(encoded.len() < 1024);

    capsule.state = CaptureState::PublicationFailed;
    capsule.terminal = Some(emucap::live::capture_capsule::CaptureTerminalSummary {
        operation_outcome: emucap::bundle::recording_manifest::OperationOutcome::Failed,
        execution_outcome: emucap::bundle::recording_manifest::ExecutionOutcome::AdapterError,
        integrity: emucap::bundle::recording_manifest::Integrity::Unverifiable,
        publication: emucap::bundle::recording_manifest::PublicationOutcome::Failed,
        final_execution_state: emucap::bundle::recording_manifest::FinalExecutionState::Frozen,
        final_frame: 3,
        counters: emucap::bundle::recording_manifest::RecordingCounters {
            frames: 2,
            events: 2,
            bytes: 256,
            dropped: 0,
        },
        cleanup: emucap::bundle::recording_manifest::CleanupFacts {
            hooks: emucap::bundle::recording_manifest::CleanupState::Released,
            transient_input: emucap::bundle::recording_manifest::CleanupState::NotAcquired,
            sink: emucap::bundle::recording_manifest::CleanupState::Released,
        },
        stop_event: None,
        bundle_path: Some(format!("/evidence/{}", "x".repeat(5000))),
        manifest_sha256: Some("11".repeat(32)),
        reason: Some("failure ".repeat(1000)),
    });
    let terminal_projection = recording_capture_projection(&capsule);
    let encoded = serde_json::to_string(&terminal_projection).unwrap();
    assert!(encoded.len() < 2048);
    assert_eq!(
        terminal_projection.pointer("/terminal/bundle_path_omitted"),
        Some(&serde_json::json!(true))
    );
    assert!(terminal_projection["terminal"]["reason"]
        .as_str()
        .is_some_and(|reason| reason.ends_with("...") && reason.len() <= 515));
}

#[cfg(unix)]
struct ReconnectingRecordingLink {
    caps: emucap::live::link::Capabilities,
    store: emucap::live::runtime::RuntimeStore,
    port: u16,
    launch_id: String,
    capture_id: String,
}

#[cfg(unix)]
impl EmulatorLink for ReconnectingRecordingLink {
    fn capabilities(&self) -> &emucap::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        assert_eq!(method, "status");
        Ok(serde_json::json!({
            "connected": true,
            "recording": {
                "last": {
                    "capture_id": self.capture_id,
                    "operation_outcome": "failed",
                    "execution_outcome": "adapter_error",
                    "integrity": "unverifiable",
                    "final_execution_state": "frozen",
                    "final_frame": 42,
                    "counters": {"frames": 2, "events": 2, "bytes": 256, "dropped": 0},
                    "event_classes": [{
                        "id": "frame_boundary", "armed": true, "observed": 2, "dropped": 0
                    }],
                    "cleanup": {
                        "hooks": "released",
                        "transient_input": "not_acquired",
                        "sink": "released"
                    },
                    "reason": "connection_closed"
                }
            }
        }))
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(self.port)
    }

    fn acquire_control_lease(
        &mut self,
        expected_launch_id: &str,
    ) -> Result<emucap::live::runtime::LeaseView, LinkError> {
        assert_eq!(expected_launch_id, self.launch_id);
        let current = emucap::live::capture_capsule::CaptureLeaseIdentity::current();
        let current_for_record = current.clone();
        self.store
            .update_link_json(
                self.port,
                &self.launch_id,
                move |record: Option<emucap::live::continuity::LinkRecord>| {
                    let mut record = record.expect("test link record");
                    record.lease = Some(emucap::live::runtime::LeaseRecord {
                        control_session_key: current_for_record.control_session_key,
                        holder: current_for_record.holder,
                        acquired_at_unix_ms: 2,
                        refreshed_at_unix_ms: 2,
                    });
                    Ok(record)
                },
            )
            .unwrap();
        Ok(emucap::live::runtime::LeaseView {
            state: emucap::live::runtime::LeaseState::Held,
            holder_pid: Some(current.holder.pid),
        })
    }
}

#[cfg(unix)]
#[test]
fn connected_status_reconciles_an_abandoned_exact_generation_capture() {
    use emucap::live::capture_capsule::{
        CaptureCapsuleRepository, CaptureLeaseIdentity, CapturePreparation, CaptureState,
    };
    use emucap::live::continuity::{LinkRecord, TransportState};
    use emucap::live::runtime::{capture_process, LeaseRecord, ManifestSpec, RuntimeStore};

    let temp = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(temp.path().join("sessions"));
    let port = 47800;
    let prepared = store.prepare(port).unwrap();
    let launch_id = prepared.launch_id().to_string();
    prepared
        .commit(&prepared.manifest(ManifestSpec {
            adapter: "synthetic-recording".into(),
            system: "test".into(),
            content: "/content/test.rom".into(),
            emulator_pid: std::process::id(),
            bridge_pid: None,
            backend_endpoint: None,
            build: Some("test-build".into()),
        }))
        .unwrap();

    let mut former = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let former_lease = CaptureLeaseIdentity {
        control_session_key: Some("former-controller".into()),
        holder: capture_process(former.id()),
    };
    former.wait().unwrap();
    let record = LinkRecord {
        schema_version: 1,
        launch_id: launch_id.clone(),
        temporal_operation: None,
        lease: Some(LeaseRecord {
            control_session_key: former_lease.control_session_key.clone(),
            holder: former_lease.holder.clone(),
            acquired_at_unix_ms: 1,
            refreshed_at_unix_ms: 1,
        }),
        last_identity: None,
        last_response_unix_ms: None,
        last_method: None,
        last_status: None,
        transport_state: TransportState::Disconnected,
        consecutive_timeouts: 0,
        last_failure: None,
        truncated: false,
        updated_at_unix_ms: 1,
    };
    store
        .update_link_json(port, &launch_id, move |_| Ok(record))
        .unwrap();

    let capture_id = "capture-reconnect";
    let staging_path = output.path().join(format!(".{capture_id}.staging-test"));
    std::fs::create_dir(&staging_path).unwrap();
    let repository = CaptureCapsuleRepository::new(store.clone(), port, &launch_id);
    repository
        .create(CapturePreparation {
            capture_id: capture_id.into(),
            request_digest_sha256: "11".repeat(32),
            capability_revision: "22".repeat(32),
            output_root: output.path().to_path_buf(),
            destination_path: output.path().join(capture_id),
            staging_path: staging_path.clone(),
            lease: former_lease,
        })
        .unwrap();
    repository
        .transition(
            capture_id,
            CaptureState::Prepared,
            CaptureState::Arming,
            None,
        )
        .unwrap();
    repository
        .transition(capture_id, CaptureState::Arming, CaptureState::Armed, None)
        .unwrap();
    repository
        .transition(
            capture_id,
            CaptureState::Armed,
            CaptureState::Recording,
            None,
        )
        .unwrap();

    let caps = emucap::live::link::Capabilities {
        protocol_version: 1,
        methods: vec!["status".into()],
        memory_types: vec![],
        memory_regions: vec![],
        breakpoint_kinds: vec![],
        contracts: emucap::contracts::ContractAdvertisement::Unreported,
        recording: None,
        features: Default::default(),
        identity: EmulatorIdentity {
            launch_id: Some(launch_id.clone()),
            ..EmulatorIdentity::default()
        },
    };
    let mut link = ReconnectingRecordingLink {
        caps,
        store: store.clone(),
        port,
        launch_id: launch_id.clone(),
        capture_id: capture_id.into(),
    };

    assert!(reconcile_connected_recording_with_store(&mut link, store).unwrap());
    let recovered = repository.read().unwrap().unwrap();
    assert_eq!(recovered.state, CaptureState::PublicationFailed);
    assert!(recovered.generation_mutation_blocker().is_none());
    let terminal = recovered.terminal.unwrap();
    assert!(terminal.bundle_path.is_none() && terminal.manifest_sha256.is_none());
    assert!(terminal
        .reason
        .as_deref()
        .unwrap()
        .contains("abandoned staging"));
    assert!(!staging_path.exists());
    assert!(std::fs::read_dir(output.path()).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".capture-reconnect.invalid-")));
}

#[test]
fn composites_absent_without_deps_and_trace_note_present() {
    // MD류: set_input/step/pause 있으나 probe 없음 → tap O. trace 없음 → 콜체인 역추적 대체 note만.
    let v = enriched(&[
        "status",
        "set_input",
        "step",
        "pause",
        "read_memory",
        "set_breakpoint",
        "screenshot",
    ]);
    assert!(has_method(&v, "tap") && has_method(&v, "hold_until"));
    let notes = v["capability_notes"].as_array().unwrap();
    assert_eq!(
        notes.len(),
        1,
        "only the trace substitute should be derived"
    );
    assert!(notes_contain(&v, "exec breakpoint"));
    // step 없으면 tap도 없다.
    let v2 = enriched(&["read_memory", "set_breakpoint"]);
    assert!(!has_method(&v2, "tap"));
}

#[test]
fn replay_composites_accept_load_state_without_probe() {
    // A validated frozen load + exact frame step + read surface is itself an atomic Control probe:
    // the MCP holds the link lock and no guest time runs between its component requests.
    let v = enriched(&[
        "status",
        "set_input",
        "step",
        "pause",
        "resume",
        "load_state",
        "run_frames",
        "read_memory",
    ]);
    assert!(has_method(&v, "probe"));
    assert!(has_method(&v, "regression_run") && has_method(&v, "verify_determinism"));

    let without_frozen_entry = enriched(&["status", "step", "load_state", "read_memory"]);
    assert!(!has_method(&without_frozen_entry, "probe"));

    let without_running_cleanup =
        enriched(&["status", "pause", "step", "load_state", "read_memory"]);
    assert!(!has_method(&without_running_cleanup, "probe"));
}

#[test]
fn snes_button_hint_exposes_common_aliases() {
    let hint = button_hint_for_system(Some("snes")).unwrap();

    assert_eq!(hint["aliases"]["enter"], "start");
    assert_eq!(hint["aliases"]["return"], "start");
    assert_eq!(hint["aliases"]["l1"], "l");
    assert!(hint["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b.as_str() == Some("start")));
}

#[test]
fn pc98_button_hint_keeps_digit_row_and_keypad_distinct() {
    let hint = button_hint_for_system(Some("pc98")).unwrap();
    let buttons = hint["buttons"].as_array().unwrap();
    for button in ["0", "9", "kp0", "kp9"] {
        assert!(
            buttons.iter().any(|candidate| candidate == button),
            "missing PC-98 input hint: {button}"
        );
    }
}

#[test]
fn original_xbox_catalog_and_button_hint_match_callable_names() {
    let systems = supported_systems_value();
    let xbox = systems
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["system"] == "xbox")
        .expect("original Xbox catalog entry");
    assert_eq!(xbox["adapter"], "xemu");
    assert_eq!(xbox["content"], serde_json::json!(["xiso", "iso"]));

    let hint = button_hint_for_system(Some("xbox")).unwrap();
    assert_eq!(hint["aliases"]["lt"], "l");
    assert_eq!(hint["aliases"]["select"], "back");
    for button in ["a", "white", "black", "l", "r", "lstick", "rstick"] {
        assert!(hint["buttons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|candidate| candidate == button));
    }
}

#[test]
fn mednafen_button_hints_expose_common_aliases() {
    let saturn = button_hint_for_system(Some("saturn")).unwrap();
    assert_eq!(saturn["aliases"]["enter"], "start");
    assert_eq!(saturn["aliases"]["l1"], "l");

    let psx = button_hint_for_system(Some("psx")).unwrap();
    assert_eq!(psx["aliases"]["x"], "cross");
    assert_eq!(psx["aliases"]["o"], "circle");

    let pce = button_hint_for_system(Some("pce")).unwrap();
    assert_eq!(pce["aliases"]["start"], "run");
    assert_eq!(pce["aliases"]["a"], "i");

    let pcfx = button_hint_for_system(Some("pc-fx")).unwrap();
    assert_eq!(pcfx["system"], "pcfx");
    assert_eq!(pcfx["aliases"]["start"], "run");
    assert_eq!(pcfx["aliases"]["a"], "i");

    let md = button_hint_for_system(Some("md")).unwrap();
    assert_eq!(md["aliases"]["enter"], "start");

    let ngp = button_hint_for_system(Some("ngpc")).unwrap();
    assert_eq!(ngp["system"], "ngp");
    assert_eq!(ngp["aliases"]["start"], "option");
    assert_eq!(
        ngp["buttons"],
        serde_json::json!(["a", "b", "option", "up", "down", "left", "right"])
    );
}

#[test]
fn dreamcast_button_hint_exposes_start_aliases() {
    let hint = button_hint_for_system(Some("dreamcast")).unwrap();

    assert_eq!(hint["aliases"]["enter"], "start");
    assert_eq!(hint["aliases"]["return"], "start");
    assert!(hint["notes"]
        .as_str()
        .unwrap()
        .contains("only controller port 0"));
    assert!(!hint["notes"].as_str().unwrap().contains("ignored"));
    assert!(hint["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b.as_str() == Some("start")));
}

#[test]
fn nds_button_hint_describes_current_input_contract() {
    let hint = button_hint_for_system(Some("nds")).unwrap();
    let notes = hint["notes"].as_str().unwrap();

    assert!(notes.contains("only controller port 0"));
    assert!(notes.contains("dedicated touch tool"));
    assert!(!notes.contains("planned"));
}

#[test]
fn adapter_provided_dict_capability_notes_preserved() {
    // PC-98류: 어댑터가 capability_notes를 dict로 제공 → enrich가 보존(배열로 덮어쓰지 않음).
    let m: Vec<String> = ["read_memory", "set_breakpoint"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut v = serde_json::json!({"connected": true, "capability_notes": {"backend": "gdbstub", "frame_step": true}});
    enrich_status_value(&mut v, &m, &[], None);
    assert!(
        v["capability_notes"].is_object(),
        "어댑터 dict capability_notes가 파괴됨"
    );
    assert_eq!(v["capability_notes"]["backend"], "gdbstub");
}

#[test]
fn runtime_paths_exposes_build_and_runtime_locations_without_launcher_aliases() {
    let paths = runtime_paths(Some(47803));
    let root = paths
        .get("repo_root")
        .and_then(|v| v.as_str())
        .expect("repo_root");
    assert!(std::path::Path::new(root).join("Cargo.toml").is_file());
    assert!(paths
        .pointer("/adapters/openmsx/bridge_binary")
        .and_then(|v| v.as_str())
        .is_some_and(|path| path.contains("emucap-openmsx-bridge")));
    assert!(paths.pointer("/adapters/mesen2/build").is_some());
    assert!(paths.pointer("/runtime_capsule/current").is_some());
    assert!(paths.pointer("/command_templates").is_none());
    assert!(paths.pointer("/legacy_fallbacks").is_none());
    assert!(paths.pointer("/adapters/mesen2/launch").is_none());
    assert!(paths.pointer("/adapters/pcsx2/launch").is_none());
}

#[test]
fn supported_system_catalog_keeps_platform_routing_without_launcher_paths() {
    let systems = supported_systems_value();
    assert!(systems
        .as_array()
        .is_some_and(|systems| systems.iter().all(|system| {
            system.get("launcher").is_none() && system.get("legacy_launcher").is_none()
        })));
    assert!(supported_systems_value()
        .as_array()
        .and_then(|systems| systems.iter().find(|system| system["system"] == "n64"))
        .is_some_and(|system| {
            system["adapter"] == "mupen64plus"
                && system["content"] == serde_json::json!(["z64", "n64", "v64"])
                && system["notes"]
                    .as_str()
                    .is_some_and(|notes| notes.contains("Both modes expose rendered-frame"))
        }));
    assert!(supported_systems_value()
        .as_array()
        .and_then(|systems| systems.iter().find(|system| system["system"] == "msx"))
        .is_some_and(|system| {
            system["adapter"] == "openmsx"
                && system["content"] == serde_json::json!(["rom", "mx1", "mx2", "ri", "sg"])
        }));
    assert!(supported_systems_value()
        .as_array()
        .and_then(|systems| systems.iter().find(|system| system["system"] == "wswan"))
        .is_some_and(|system| {
            system["adapter"] == "mednafen"
                && system["content"] == serde_json::json!(["ws", "wsc", "wsr"])
                && system["force_module"] == "wswan"
        }));
    assert!(supported_systems_value()
        .as_array()
        .and_then(|systems| systems.iter().find(|system| system["system"] == "pcfx"))
        .is_some_and(|system| {
            system["adapter"] == "mednafen"
                && system["content"] == serde_json::json!(["cue", "ccd", "toc", "m3u"])
                && system["force_module"] == "pcfx"
                && system["required_firmware"] == serde_json::json!(["pcfx.rom"])
        }));
    assert!(supported_systems_value()
        .as_array()
        .and_then(|systems| systems.iter().find(|system| system["system"] == "ngp"))
        .is_some_and(|system| {
            system["adapter"] == "mednafen"
                && system["content"] == serde_json::json!(["ngp", "ngpc", "ngc", "npc"])
                && system["force_module"] == "ngp"
        }));
    assert!(supported_systems_value()
        .as_array()
        .and_then(|systems| systems
            .iter()
            .find(|system| system["system"] == "neogeo_aes"))
        .is_some_and(|system| {
            system["adapter"] == "mame_neogeo"
                && system["content"] == serde_json::json!(["zip"])
                && system["required_firmware"] == serde_json::json!(["aes.zip"])
        }));
    assert!(supported_systems_value()
        .as_array()
        .and_then(|systems| systems
            .iter()
            .find(|system| system["system"] == "neogeo_cd"))
        .is_some_and(|system| {
            system["adapter"] == "mame_neogeo"
                && system["content"] == serde_json::json!(["cue"])
                && system["required_firmware"] == serde_json::json!(["neocdz.zip"])
        }));
}

#[test]
fn neogeo_aes_button_hint_describes_console_controls() {
    let hint = button_hint_for_system(Some("neogeo_aes")).expect("AES input hint");
    assert_eq!(hint["system"], "neogeo_aes");
    assert!(hint["buttons"]
        .as_array()
        .is_some_and(|buttons| buttons.iter().any(|button| button == "select")));
    assert!(!hint["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|button| button == "coin"));
}

#[test]
fn msx_button_hint_describes_keyboard_matrix_and_release() {
    let hint = button_hint_for_system(Some("msx")).expect("MSX input hint");
    assert_eq!(hint["system"], "msx");
    assert!(hint["buttons"]
        .as_array()
        .is_some_and(|buttons| buttons.iter().any(|button| button == "space")));
    assert_eq!(hint["aliases"]["fire1"], "space");
    assert_eq!(hint["devices"][0]["device"], "keyboard");
    assert_eq!(hint["devices"][1]["device"], "joystick");
    assert_eq!(hint["devices"][1]["port"], 1);
    assert_eq!(hint["devices"][2]["port"], 2);
    assert!(hint["notes"]
        .as_str()
        .is_some_and(|notes| notes.contains("empty set") && notes.contains("native input")));
}

struct NotConnectedLink {
    caps: emucap::live::link::Capabilities,
}

impl EmulatorLink for NotConnectedLink {
    fn capabilities(&self) -> &emucap::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        Err(LinkError::NotConnected)
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(47855)
    }

    fn session_token(&self) -> Option<&str> {
        Some("test-token")
    }
}

struct LazySelectedPortLink {
    caps: emucap::live::link::Capabilities,
    bound: bool,
}

impl EmulatorLink for LazySelectedPortLink {
    fn capabilities(&self) -> &emucap::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.bound = true;
        Err(LinkError::NotConnected)
    }

    fn base_port(&self) -> Option<u16> {
        Some(47800)
    }

    fn endpoint_port(&self) -> Option<u16> {
        self.bound.then_some(47801)
    }

    fn session_token(&self) -> Option<&str> {
        Some("selected-port-token")
    }
}

#[test]
fn status_reports_the_port_selected_during_lazy_binding() {
    let mut link = LazySelectedPortLink {
        caps: emucap::live::link::Capabilities::empty(),
        bound: false,
    };

    let observation = observe_control_state(&mut link).unwrap();

    assert_eq!(observation.status["base_port"], 47800);
    assert_eq!(observation.status["listening_port"], 47801);
    assert_eq!(observation.runtime.listener, ListenerState::Bound);
}

#[test]
fn bootstrap_distinguishes_the_search_base_from_the_selected_listener() {
    let mut link = LazySelectedPortLink {
        caps: emucap::live::link::Capabilities::empty(),
        bound: false,
    };

    let value = make_bootstrap_value(&mut link, false, false, false).unwrap();

    assert_eq!(value["listener"]["base_port"], 47800);
    assert_eq!(value["listener"]["port"], 47801);
}

struct RuntimeDiscoveryLink {
    caps: emucap::live::link::Capabilities,
    listener_blocked: bool,
}

impl EmulatorLink for RuntimeDiscoveryLink {
    fn capabilities(&self) -> &emucap::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        if self.listener_blocked {
            Err(LinkError::PortBusy {
                addr: "127.0.0.1:47800".into(),
            })
        } else {
            Err(LinkError::NotConnected)
        }
    }

    fn base_port(&self) -> Option<u16> {
        Some(47800)
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(47801)
    }

    fn runtime_reservations(&self) -> Vec<serde_json::Value> {
        vec![serde_json::json!({
            "launch_id": "launch-returned",
            "port": 47800,
            "reattach": {
                "available": true,
                "tool": "reattach",
                "arguments": {"launch_id": "launch-returned"},
            }
        })]
    }
}

#[test]
fn bootstrap_keeps_runtime_inventory_compact_until_requested() {
    let mut link = RuntimeDiscoveryLink {
        caps: emucap::live::link::Capabilities::empty(),
        listener_blocked: false,
    };

    let compact = make_bootstrap_value(&mut link, false, false, false).unwrap();
    assert_eq!(compact["runtime_reservation_count"], 1);
    assert!(compact.get("runtime_reservations").is_none());

    let detailed = make_bootstrap_value(&mut link, false, false, true).unwrap();
    assert_eq!(
        detailed["runtime_reservations"][0]["reattach"]["tool"],
        "reattach"
    );
}

#[test]
fn blocked_listener_routes_to_runtime_inventory_instead_of_a_status_loop() {
    let mut link = RuntimeDiscoveryLink {
        caps: emucap::live::link::Capabilities::empty(),
        listener_blocked: true,
    };

    let value = make_bootstrap_value(&mut link, false, false, false).unwrap();

    assert_eq!(value["entry"]["reason"], "listener_blocked");
    assert_eq!(value["entry"]["primary_action"]["tool"], "bootstrap");
    assert_eq!(
        value["entry"]["primary_action"]["arguments"]["include"],
        serde_json::json!(["runtimes"])
    );
}

#[test]
fn bootstrap_not_connected_tells_agent_to_ask_when_content_unknown() {
    let mut link = NotConnectedLink {
        caps: emucap::live::link::Capabilities {
            protocol_version: 1,
            methods: vec![],
            memory_types: vec![],
            memory_regions: vec![],
            breakpoint_kinds: vec![],
            contracts: emucap::contracts::ContractAdvertisement::Unreported,
            recording: None,
            features: Default::default(),
            identity: EmulatorIdentity::default(),
        },
    };
    let value = make_bootstrap_value(&mut link, false, false, false).unwrap();
    assert_eq!(value["listener"]["state"], "bound");
    assert_eq!(value["listener"]["port"], 47855);
    assert_eq!(value["adapter_connection"]["state"], "disconnected");
    assert_eq!(value["entry"]["state"], "ready_for_content");
    assert_eq!(value["entry"]["reason"], "ready_no_history");
    assert_eq!(value["entry"]["primary_action"]["kind"], "resolve_input");
    assert_eq!(
        value["entry"]["primary_action"]["question_if_missing"],
        unknown_content_question()
    );
    assert_eq!(
        value["entry"]["primary_action"]["required_input"],
        serde_json::json!(["content_path"])
    );
    assert_eq!(
        value
            .pointer("/entry/primary_action/then_call/tool")
            .and_then(|v| v.as_str()),
        Some("launch_plan")
    );
    assert!(value["supported_system_ids"].is_array());
    assert!(value["system_catalog_revision"]
        .as_str()
        .is_some_and(|revision| revision.starts_with("sha256:")));
    assert!(value.get("supported_systems").is_none());
    assert!(value.get("runtime_paths").is_none());
    assert!(value.get("status").is_none());
    assert!(value.get("workflow").is_none());
    assert!(value.get("do_not").is_none());
    assert!(value.get("ok").is_none());
}

#[test]
fn bootstrap_details_are_explicit_opt_in_sections() {
    let mut link = NotConnectedLink {
        caps: emucap::live::link::Capabilities::empty(),
    };

    let compact = make_bootstrap_value(&mut link, false, false, false).unwrap();
    let value = make_bootstrap_value(&mut link, true, true, false).unwrap();

    assert!(value["supported_systems"].is_array());
    assert!(value["runtime_paths"].is_object());
    assert_eq!(value["entry"], compact["entry"]);
}

#[test]
fn matching_capability_revision_omits_only_the_capability_snapshot() {
    let mut full = serde_json::json!({
        "connected": true,
        "execution": {"state": "frozen"},
        "continuity": {"transport": {"state": "connected"}},
        "emulator_identity": {"system": "snes", "adapter": "mesen2", "launch_id": "launch-a"},
        "methods": ["status", "read_memory"],
        "memory_types": ["workram"],
        "breakpoint_kinds": [{"kind": "exec"}],
        "input_buttons": {"buttons": ["a"]},
        "input_axes": {"ports":[{"port":0,"axes":{"left_x":{"minimum":-32768,"neutral":0,"maximum":32767}}}]},
        "contracts": {"state": "validated"},
        "capability_notes": ["test"],
        "execution_limits": {"frame": {"max_count": 60}}
    });
    let revision = apply_capability_revision(&mut full, None);
    assert_eq!(full["capability_snapshot"], "full");
    assert!(full.get("methods").is_some());

    let mut unchanged = serde_json::json!({
        "connected": true,
        "execution": {"state": "running"},
        "continuity": {"transport": {"state": "connected"}},
        "emulator_identity": {"system": "snes", "adapter": "mesen2", "launch_id": "launch-a"},
        "methods": ["status", "read_memory"],
        "memory_types": ["workram"],
        "breakpoint_kinds": [{"kind": "exec"}],
        "input_buttons": {"buttons": ["a"]},
        "input_axes": {"ports":[{"port":0,"axes":{"left_x":{"minimum":-32768,"neutral":0,"maximum":32767}}}]},
        "contracts": {"state": "validated"},
        "capability_notes": ["test"],
        "execution_limits": {"frame": {"max_count": 60}}
    });
    apply_capability_revision(&mut unchanged, Some(&revision));

    assert_eq!(unchanged["capability_snapshot"], "unchanged");
    assert_eq!(unchanged["execution"]["state"], "running");
    assert!(unchanged.get("continuity").is_some());
    for field in CAPABILITY_FIELDS {
        assert!(
            unchanged.get(*field).is_none(),
            "{field} should be omitted when unchanged"
        );
    }
}

#[test]
fn capability_revision_changes_with_catalog_or_generation() {
    let base = serde_json::json!({
        "emulator_identity": {"system": "snes", "adapter": "mesen2", "launch_id": "launch-a"},
        "methods": ["status"],
        "memory_types": ["workram"],
        "input_axes": {"ports":[{"port":0,"axes":{"left_x":{"minimum":-32768,"neutral":0,"maximum":32767}}}]}
    });
    let mut changed_catalog = base.clone();
    changed_catalog["methods"] = serde_json::json!(["status", "read_memory"]);
    let mut changed_generation = base.clone();
    changed_generation["emulator_identity"]["launch_id"] = serde_json::json!("launch-b");
    let mut changed_axes = base.clone();
    changed_axes["input_axes"]["ports"][0]["axes"]["left_x"]["maximum"] = serde_json::json!(255);

    assert_ne!(
        capability_revision(&base),
        capability_revision(&changed_catalog)
    );
    assert_ne!(
        capability_revision(&base),
        capability_revision(&changed_generation)
    );
    assert_ne!(
        capability_revision(&base),
        capability_revision(&changed_axes)
    );
}

struct TimeoutLink {
    caps: emucap::live::link::Capabilities,
}

impl EmulatorLink for TimeoutLink {
    fn capabilities(&self) -> &emucap::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        Err(LinkError::Timeout)
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(47856)
    }
}

#[test]
fn bootstrap_is_total_when_status_times_out() {
    let mut link = TimeoutLink {
        caps: emucap::live::link::Capabilities::empty(),
    };

    let observation = observe_control_state(&mut link).unwrap();
    assert_eq!(observation.status["request_succeeded"], false);
    assert_eq!(observation.status["error_kind"], "request_timeout");
    assert_eq!(observation.runtime.listener, ListenerState::Bound);
    assert_eq!(
        observation.runtime.transport,
        emucap::live::continuity::TransportState::Stalled
    );
    assert_eq!(
        observation.disposition.state,
        emucap::live::task_entry::EntryState::TransitionBlocked
    );
    assert_eq!(
        observation.disposition.reason,
        emucap::live::task_entry::EntryReason::TransportUncertain
    );

    let value = make_bootstrap_value(&mut link, false, false, false).unwrap();
    assert_eq!(value["listener"]["port"], 47856);
    assert_eq!(value["adapter_connection"]["state"], "stalled");
    assert_eq!(value["entry"]["state"], "transition_blocked");
    assert_eq!(value["entry"]["reason"], "transport_uncertain");
    assert_eq!(value["entry"]["primary_action"]["tool"], "status");
    assert!(value.get("status").is_none());
    assert!(value.get("error").is_none());
}

#[test]
fn mismatched_live_identity_demotes_the_old_runtime_capsule() {
    let mut value = serde_json::json!({
        "connected": true,
        "runtime_instance": {"launch_id": "old-pc98"}
    });
    let mut continuity = emucap::live::continuity::ContinuitySnapshot::default();
    continuity.runtime_binding = emucap::live::continuity::RuntimeBinding {
        state: emucap::live::continuity::RuntimeBindingState::Mismatched,
        current_launch_id: Some("old-pc98".into()),
        live_launch_id: None,
        reason: "live identity differs".into(),
    };

    enrich_runtime_instance(
        value.as_object_mut().unwrap(),
        &continuity,
        Some(serde_json::json!({"launch_id": "old-pc98", "system": "pc98"})),
    );

    assert!(value.get("runtime_instance").is_none());
    assert_eq!(value["stale_runtime_instance"]["launch_id"], "old-pc98");
    assert!(value["next_safe_action"]
        .as_str()
        .is_some_and(|message| message.contains("do not treat the stale capsule")));
}

#[test]
fn terminal_entry_replaces_stale_missing_lease_advice() {
    let mut observation = RuntimeObservation::empty(ListenerState::Bound);
    observation.termination_completed = true;
    observation.current = Some(emucap::live::task_entry::RuntimeProcessObservation {
        emulator: emucap::live::runtime::ProcessState::Exited,
        bridge: Some(emucap::live::runtime::ProcessState::Exited),
    });
    let disposition = classify_entry(&observation);
    assert_eq!(disposition.reason, EntryReason::TerminalHistory);

    let mut value = serde_json::json!({
        "runtime_instance": {
            "next_safe_action": "inspect_lease_before_generation_transition"
        }
    });
    reconcile_runtime_instance_entry(&mut value, disposition);

    assert_eq!(
        value["runtime_instance"]["next_safe_action"],
        "launch_allowed"
    );
}

#[test]
fn owned_helper_cleanup_replaces_stale_missing_lease_advice() {
    let mut observation = RuntimeObservation::empty(ListenerState::Bound);
    observation.current = Some(emucap::live::task_entry::RuntimeProcessObservation {
        emulator: emucap::live::runtime::ProcessState::Exited,
        bridge: Some(emucap::live::runtime::ProcessState::Alive),
    });
    let disposition = classify_entry(&observation);
    assert_eq!(disposition.reason, EntryReason::OwnedHelperCleanupPending);

    let mut value = serde_json::json!({
        "runtime_instance": {
            "next_safe_action": "inspect_lease_before_generation_transition"
        }
    });
    reconcile_runtime_instance_entry(&mut value, disposition);

    assert_eq!(
        value["runtime_instance"]["next_safe_action"],
        "cleanup_owned_bridge_then_launch"
    );
}

struct DiagnosticLink {
    caps: emucap::live::link::Capabilities,
    artifact: &'static str,
    blocks_generation_transition: bool,
}

impl EmulatorLink for DiagnosticLink {
    fn capabilities(&self) -> &emucap::live::link::Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        Err(LinkError::NotConnected)
    }

    fn endpoint_port(&self) -> Option<u16> {
        Some(47857)
    }

    fn continuity(&self) -> emucap::live::continuity::ContinuitySnapshot {
        let mut continuity = emucap::live::continuity::ContinuitySnapshot::default();
        continuity
            .runtime_diagnostics
            .push(emucap::live::continuity::RuntimeDiagnostic {
                artifact: self.artifact.into(),
                path: "/runtime/47857/current.json".into(),
                kind: "invalid".into(),
                reason: "invalid JSON".into(),
                blocks_generation_transition: self.blocks_generation_transition,
            });
        continuity
    }
}

#[test]
fn bootstrap_returns_diagnostic_json_when_runtime_capsule_is_corrupt() {
    let mut link = DiagnosticLink {
        caps: emucap::live::link::Capabilities::empty(),
        artifact: "current",
        blocks_generation_transition: true,
    };

    let value = make_bootstrap_value(&mut link, false, false, false).unwrap();

    assert_eq!(value["entry"]["state"], "repair_runtime_metadata");
    assert_eq!(value["entry"]["reason"], "runtime_metadata_invalid");
    assert_eq!(value["entry"]["primary_action"]["tool"], "status");
    assert!(value.get("status").is_none());
    assert!(!value.to_string().contains("/runtime/47857/current.json"));
}

#[test]
fn bootstrap_does_not_block_on_corrupt_adapter_failure_evidence() {
    let mut link = DiagnosticLink {
        caps: emucap::live::link::Capabilities::empty(),
        artifact: "adapter_failure",
        blocks_generation_transition: false,
    };

    let value = make_bootstrap_value(&mut link, false, false, false).unwrap();

    assert_eq!(value["entry"]["state"], "ready_for_content");
    assert_eq!(value["entry"]["reason"], "ready_no_history");
    assert_eq!(value["entry"]["primary_action"]["kind"], "resolve_input");
    assert_eq!(
        value["entry"]["primary_action"]["then_call"]["tool"],
        "launch_plan"
    );
}

#[test]
fn enrich_status_value_adds_methods() {
    let mut v = serde_json::json!({"connected": true, "system": "snes"});
    enrich_status_value(
        &mut v,
        &["read_memory".to_string(), "set_breakpoint".to_string()],
        &[],
        None,
    );
    assert_eq!(
        v["methods"],
        serde_json::json!(["read_memory", "set_breakpoint"])
    );
    // 기존 보강(input_buttons)도 유지
    assert!(v.get("input_buttons").is_some());
}

#[test]
fn enrich_status_value_methods_reflect_downgrade() {
    // 강등 어댑터(pce_fast)는 hello에 memory/BP를 안 실음 → methods가 강등을 그대로 반영
    let mut v = serde_json::json!({"connected": true, "system": "pce"});
    enrich_status_value(
        &mut v,
        &["status".to_string(), "screenshot".to_string()],
        &[],
        None,
    );
    let methods = v["methods"].as_array().unwrap();
    assert!(!methods.iter().any(|m| m == "read_memory"));
}

#[test]
fn contract_status_distinguishes_unreported_from_validated() {
    let identity = EmulatorIdentity {
        adapter: Some("desmume-nds-rust-gdb".into()),
        system: Some("nds".into()),
        ..Default::default()
    };
    let mut unreported = serde_json::json!({
        "connected": true,
        "methods": ["status", "step", "call_stack"]
    });
    enrich_contract_status(
        &mut unreported,
        &identity,
        &emucap::contracts::ContractAdvertisement::Unreported,
    );
    assert_eq!(unreported["contracts"]["state"], "unreported");
    assert!(
        !has_method(&unreported, "tap"),
        "unreported primitive set must not be promoted to a composite"
    );
    assert_eq!(
        unreported["contracts"]["catalog"],
        emucap::contracts::CATALOG_ID
    );

    let hello = serde_json::json!({
        "contracts": emucap::contracts::advertisement_value(&[
            "nds.execution.frame-step-vblank",
            "nds.call-stack.best-effort",
        ])
    });
    let advertisement = emucap::contracts::advertisement_from_hello(&hello);
    let mut validated = serde_json::json!({
        "connected": true,
        "methods": ["status", "step", "call_stack"]
    });
    enrich_contract_status(&mut validated, &identity, &advertisement);
    assert_eq!(validated["contracts"]["state"], "validated");
    assert_eq!(
        validated["contracts"]["active_exceptions"],
        serde_json::json!([
            "nds.execution.frame-step-vblank",
            "nds.call-stack.best-effort"
        ])
    );
    assert_eq!(
        validated["contracts"]["constraints"]["execution.step.units"],
        serde_json::json!(["frames", "instructions"])
    );
    assert_eq!(
        validated["contracts"]["authority"]["debug.call-stack"],
        "best_effort"
    );
}

#[test]
fn public_methods_consolidate_instruction_step_without_duplicates() {
    let mut v = serde_json::json!({"connected": true});
    enrich_status_value(
        &mut v,
        &[
            "status".to_string(),
            "step".to_string(),
            "step_instructions".to_string(),
        ],
        &[],
        None,
    );

    assert_eq!(v["methods"], serde_json::json!(["status", "step"]));
}

#[test]
fn adapter_provided_status_methods_are_also_normalized() {
    let mut v = serde_json::json!({
        "connected": true,
        "methods": ["status", "step_instructions"]
    });
    enrich_status_value(&mut v, &[], &[], None);

    assert_eq!(v["methods"], serde_json::json!(["status", "step"]));
}

#[test]
fn instruction_only_step_does_not_admit_frame_composites() {
    let identity = EmulatorIdentity {
        adapter: Some("mupen64plus-native".into()),
        system: Some("n64".into()),
        ..Default::default()
    };
    let methods = [
        "status",
        "set_input",
        "step_instructions",
        "pause",
        "read_memory",
    ]
    .into_iter()
    .map(String::from)
    .collect::<Vec<_>>();
    let hello = serde_json::json!({
        "contracts": emucap::contracts::advertisement_value(&[
            "n64.execution.frame-step-absent"
        ])
    });
    let mut value = serde_json::json!({"connected": true});

    enrich_status_value(&mut value, &methods, &[], None);
    enrich_contract_status(
        &mut value,
        &identity,
        &emucap::contracts::advertisement_from_hello(&hello),
    );

    assert!(has_method(&value, "step"));
    assert!(!has_method(&value, "step_instructions"));
    assert!(!has_method(&value, "tap"));
    assert!(!has_method(&value, "hold_until"));
    assert_eq!(value["contracts"]["state"], "validated");
}

#[test]
fn composite_admission_requires_a_validated_contract_generation() {
    let identity = EmulatorIdentity {
        adapter: Some("contract-test".into()),
        system: Some("test".into()),
        ..Default::default()
    };
    let methods = ["set_input", "step", "pause", "read_memory"]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();

    let mut unreported = serde_json::json!({"connected": true});
    enrich_status_value(&mut unreported, &methods, &[], None);
    enrich_contract_status(
        &mut unreported,
        &identity,
        &emucap::contracts::ContractAdvertisement::Unreported,
    );
    assert!(!has_method(&unreported, "tap"));

    let hello = serde_json::json!({
        "contracts": emucap::contracts::advertisement_value(&[])
    });
    let mut validated = serde_json::json!({"connected": true});
    enrich_status_value(&mut validated, &methods, &[], None);
    enrich_contract_status(
        &mut validated,
        &identity,
        &emucap::contracts::advertisement_from_hello(&hello),
    );
    assert!(has_method(&validated, "tap"));
    assert!(has_method(&validated, "hold_until"));
}

#[test]
fn normalize_rom_sha1_prefers_content_md5() {
    // Single-file legacy responses retain the adapter's preferred identifier.
    let mut v = serde_json::json!({"content_md5": "abc", "sha1": "def"});
    normalize_rom_sha1(&mut v, None);
    assert_eq!(v["rom_sha1"], "abc");
    // 기존 필드 보존.
    assert_eq!(v["content_md5"], "abc");
    assert_eq!(v["sha1"], "def");
}

#[test]
fn exact_cue_identity_replaces_layout_and_entry_file_identifiers() {
    let directory = tempfile::tempdir().unwrap();
    let cue = directory.path().join("disc.cue");
    std::fs::write(directory.path().join("track.bin"), b"rebuilt-track").unwrap();
    std::fs::write(&cue, "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2352\n").unwrap();
    let mut value = serde_json::json!({
        "path": cue,
        "content_md5": "layout-only",
        "sha1": "cue-only",
        "rom_sha1": "legacy-adapter-value"
    });

    let identity = emucap::content_identity::identify_composite_content(&cue)
        .unwrap()
        .unwrap();
    normalize_rom_sha1(&mut value, Some(&identity));

    assert_eq!(value["content_identity"]["scope"], "cue_graph");
    assert_eq!(value["content_identity"]["algorithm"], "sha256");
    assert_eq!(value["content_identity_binding"], "prelaunch");
    assert_eq!(
        value["content_identity"]["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(value["rom_sha1"], identity.tracking_id());
    assert_eq!(value["content_md5"], "layout-only");
    assert_eq!(value["sha1"], "cue-only");
}

#[test]
fn unmanaged_descriptor_rom_info_does_not_expand_adapter_paths() {
    let directory = tempfile::tempdir().unwrap();
    let cue = directory.path().join("disc.cue");
    std::fs::write(directory.path().join("track.bin"), b"track").unwrap();
    std::fs::write(directory.path().join("disc.sbi"), b"SBI\0").unwrap();
    std::fs::write(&cue, "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2352\n").unwrap();
    let value = serde_json::json!({"adapter": "mednafen", "path": cue});

    let error = content_identity_for_rom_info(&value, None, None).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
fn managed_rom_info_reports_the_identity_bound_at_launch() {
    let directory = tempfile::tempdir().unwrap();
    let cue = directory.path().join("disc.cue");
    let track = directory.path().join("track.bin");
    std::fs::write(&track, b"launch-input").unwrap();
    std::fs::write(&cue, "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2352\n").unwrap();
    let launch_identity = emucap::content_identity::identify_composite_content(&cue)
        .unwrap()
        .unwrap();

    let store = emucap::live::runtime::RuntimeStore::new(directory.path().join("sessions"));
    let prepared = store.prepare(47991).unwrap();
    let launch_id = prepared.launch_id().to_string();
    let mut manifest = prepared.manifest(emucap::live::runtime::ManifestSpec {
        adapter: "mednafen".into(),
        system: "saturn".into(),
        content: cue.display().to_string(),
        emulator_pid: std::process::id(),
        bridge_pid: None,
        backend_endpoint: None,
        build: Some("test-build".into()),
    });
    manifest.content_identity = Some(launch_identity.clone());
    prepared.commit(&manifest).unwrap();

    let value = serde_json::json!({"path": cue});
    let unchanged =
        content_identity_for_rom_info_with_store(&value, Some(47991), Some(&launch_id), &store)
            .unwrap()
            .unwrap();
    assert_eq!(unchanged, launch_identity);

    let without_adapter_path = content_identity_for_rom_info_with_store(
        &serde_json::json!({}),
        Some(47991),
        Some(&launch_id),
        &store,
    )
    .unwrap()
    .unwrap();
    assert_eq!(without_adapter_path, launch_identity);

    std::fs::write(&track, b"changed-after-launch").unwrap();
    let still_bound =
        content_identity_for_rom_info_with_store(&value, Some(47991), Some(&launch_id), &store)
            .unwrap()
            .unwrap();
    assert_eq!(still_bound, launch_identity);
}

#[test]
fn normalize_rom_sha1_falls_back_to_sha1() {
    // Mesen/PC-98: content_md5 없음 → sha1로 폴백.
    let mut v = serde_json::json!({"sha1": "def"});
    normalize_rom_sha1(&mut v, None);
    assert_eq!(v["rom_sha1"], "def");
}

#[test]
fn normalize_rom_sha1_skips_too_large_marker() {
    // 대용량 디스크: content_md5는 유효하면 그것을 쓴다(sha1=skipped 무관).
    let mut v = serde_json::json!({"content_md5": "abc", "sha1": "skipped:too_large"});
    normalize_rom_sha1(&mut v, None);
    assert_eq!(v["rom_sha1"], "abc");
    // content_md5도 무효(skipped/빈값)이고 sha1만 skipped면 폴백 대상 없음 → rom_sha1 미생성.
    let mut v2 =
        serde_json::json!({"content_md5": "skipped:too_large", "sha1": "skipped:too_large"});
    normalize_rom_sha1(&mut v2, None);
    assert!(v2.get("rom_sha1").is_none());
}

#[test]
fn normalize_rom_sha1_absent_when_no_hash() {
    // Flycast(gameId만, 해시 미반환): rom_sha1 미생성 → 호출자 shasum 폴백.
    let mut v = serde_json::json!({"game_id": "T1234", "name": "GAME"});
    normalize_rom_sha1(&mut v, None);
    assert!(v.get("rom_sha1").is_none());
}

#[test]
fn normalize_rom_sha1_no_overwrite() {
    // 이미 rom_sha1이 있으면 덮어쓰지 않는다.
    let mut v = serde_json::json!({"rom_sha1": "preset", "content_md5": "abc"});
    normalize_rom_sha1(&mut v, None);
    assert_eq!(v["rom_sha1"], "preset");
}

#[test]
fn enrich_status_value_adds_memory_types() {
    let mut v = serde_json::json!({"connected": true, "system": "ss"});
    enrich_status_value(
        &mut v,
        &["read_memory".to_string()],
        &["workraml".to_string(), "vdp2vram".to_string()],
        None,
    );
    assert_eq!(
        v["memory_types"],
        serde_json::json!(["workraml", "vdp2vram"])
    );
}

#[test]
fn enrich_status_value_no_memory_types_when_empty() {
    // 어댑터가 빈 목록을 advertise(예: Debugger 부재)하면 표면화하지 않는다.
    let mut v = serde_json::json!({"connected": true});
    enrich_status_value(&mut v, &["status".to_string()], &[], None);
    assert!(v.get("memory_types").is_none());
}

#[test]
fn enrich_memory_regions_exposes_only_exact_advertised_regions() {
    use emucap::live::link::MemoryRegion;

    let regions = vec![MemoryRegion {
        memory_type: "workram".into(),
        size: 0x20_000,
    }];
    let mut connected = serde_json::json!({"connected": true});
    enrich_memory_regions(&mut connected, &regions);
    assert_eq!(
        connected["memory_regions"],
        serde_json::json!([{"memory_type": "workram", "size": 0x20_000}])
    );

    let mut disconnected = serde_json::json!({"connected": false});
    enrich_memory_regions(&mut disconnected, &regions);
    assert!(disconnected.get("memory_regions").is_none());

    let mut legacy = serde_json::json!({"connected": true});
    enrich_memory_regions(&mut legacy, &[]);
    assert!(legacy.get("memory_regions").is_none());
}

#[test]
fn breakpoint_kinds_are_connection_advertised_data() {
    let advertised = vec![serde_json::json!({
        "kind": "device_boundary",
        "range_unit": "scanline",
        "memory_type_used": false,
        "snapshot": true
    })];
    let mut connected = serde_json::json!({"connected": true});
    enrich_breakpoint_kinds(&mut connected, &advertised);
    assert_eq!(connected["breakpoint_kinds"], serde_json::json!(advertised));

    let mut disconnected = serde_json::json!({"connected": false});
    enrich_breakpoint_kinds(&mut disconnected, &advertised);
    assert!(disconnected.get("breakpoint_kinds").is_none());
}

#[test]
fn missing_system_does_not_default_to_snes() {
    // system을 특정할 수 없으면 input_buttons를 snes로 위장하지 말고 생략한다 —
    // 조용한 default는 다른 시스템(예: DC)을 SNES로 오표시하는 거짓 신호를 만든다.
    let mut v = serde_json::json!({"connected": true});
    enrich_status_value(&mut v, &["status".to_string()], &[], None);
    assert!(
        v.get("input_buttons").is_none(),
        "system 불명이면 input_buttons를 snes로 위장하지 말고 생략해야 한다"
    );
}

#[test]
fn enrich_status_value_disconnected_is_noop() {
    let mut v = serde_json::json!({"connected": false});
    enrich_status_value(
        &mut v,
        &["read_memory".to_string()],
        &["workraml".to_string()],
        None,
    );
    assert!(v.get("methods").is_none());
    assert!(v.get("memory_types").is_none());
}

#[test]
fn input_buttons_uses_fallback_system_when_top_level_missing() {
    // Flycast류: status 최상위에 system이 없고 어댑터가 advertise한 emulator_identity.system만
    // 있을 때 — fallback_system으로 정확한 힌트를 낸다(snes로 위장하지 않는다).
    let mut v = serde_json::json!({"connected": true});
    enrich_status_value(&mut v, &["status".to_string()], &[], Some("dreamcast"));
    assert_eq!(v["input_buttons"]["system"], "dreamcast");
}

#[test]
fn button_hint_none_for_unknown_or_absent_system() {
    assert!(button_hint_for_system(None).is_none());
    assert!(button_hint_for_system(Some("unknown")).is_none());
    assert!(button_hint_for_system(Some("gamecube")).is_some());
    let wii = button_hint_for_system(Some("wii")).unwrap();
    assert_eq!(wii["system"], "wii");
    assert_eq!(
        wii["buttons"],
        serde_json::json!([
            "a", "b", "one", "two", "minus", "plus", "home", "up", "down", "left", "right"
        ])
    );
    assert!(button_hint_for_system(Some("snes")).is_some());
    assert!(button_hint_for_system(Some("dreamcast")).is_some());
    // The Mednafen adapter reports only the system; the hint is the WonderSwan input catalog.
    let wswan = button_hint_for_system(Some("wswan")).unwrap();
    assert_eq!(wswan["system"], "wswan");
    for name in ["x1", "y4", "a", "b", "start"] {
        assert!(wswan["buttons"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(name)));
    }
}

#[test]
fn changed_snapshot_limits_invalidate_the_consumers_cached_capability() {
    let original = serde_json::json!({"snapshot_capability":{"max_snapshot_bytes":1048576}});
    let mut first = original.clone();
    let revision = apply_capability_revision(&mut first, None);
    let mut same = original.clone();
    assert_eq!(
        apply_capability_revision(&mut same, Some(&revision)),
        revision
    );
    assert!(same.get("snapshot_capability").is_none());
    let mut changed = original;
    changed["snapshot_capability"]["max_snapshot_bytes"] = serde_json::json!(2097152);
    assert_ne!(
        apply_capability_revision(&mut changed, Some(&revision)),
        revision
    );
    assert!(changed.get("snapshot_capability").is_some());
}

#[test]
fn verified_state_load_is_an_optional_public_load_argument() {
    let status = enriched(&["status", "load_state", "load_state_verified"]);
    assert_eq!(status["verified_state_load"]["argument"], "expected_sha256");
    assert!(has_method(&status, "load_state"));
    assert!(!has_method(&status, "load_state_verified"));
    let legacy = enriched_from(
        serde_json::json!({"connected":true,"verified_state_load":true}),
        &["load_state"],
    );
    assert!(legacy.get("verified_state_load").is_none());
}

#[test]
fn marked_save_requires_the_connected_producer_method() {
    let status = enriched(&["status", "save_state", "save_state_marked"]);
    assert_eq!(
        status["marked_external_save"]["argument"],
        "mark_external_origin"
    );
    assert!(has_method(&status, "save_state"));
    assert!(!has_method(&status, "save_state_marked"));
    assert_eq!(
        status["marked_external_save"]["restores_after_preview"],
        true
    );
    let pending = enriched(&[
        "status",
        "save_state",
        "save_state_marked",
        "calibrate_saved_dispatch",
    ]);
    assert_eq!(
        pending["marked_external_save"]["calibration"]["operation"],
        "calibrate_saved_dispatch"
    );
    assert_eq!(
        pending["marked_external_save"]["calibration"]["requires_separate_launch"],
        true
    );
    assert!(pending["marked_external_save"]
        .get("restores_after_preview")
        .is_none());
    let legacy = enriched_from(
        serde_json::json!({"connected":true,"marked_external_save":true}),
        &["save_state"],
    );
    assert!(legacy.get("marked_external_save").is_none());
}

#[test]
fn explicit_repo_root_without_adapter_markers_is_not_replaced_by_a_discovered_root() {
    let installed = find_repo_root().expect("repo root");
    let partial = std::env::temp_dir().join(format!("emucap-partial-root-{}", std::process::id()));
    std::fs::create_dir_all(partial.join("adapters/mesen2")).unwrap();
    std::fs::write(partial.join("adapters/mesen2/launch.sh"), "").unwrap();
    let binary = installed.join("target/release/emucap-mcp");
    let selected = select_repo_root(Some(partial.clone()), Some(&binary));
    std::fs::remove_dir_all(&partial).unwrap();
    assert_eq!(selected, None);
    assert_eq!(select_repo_root(None, None), None);
    assert_eq!(
        select_repo_root(Some(installed.clone()), None),
        Some(installed.clone())
    );
    assert_eq!(select_repo_root(None, Some(&binary)), Some(installed));
}
