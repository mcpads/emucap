use super::*;

use crate::args::{Num, StatusArgs, VerifyDeterminismArgs, WriteMemoryArgs, WriteMemoryFileArgs};
use emucap::analysis::bisect::{CmpOp, Predicate};
use emucap::analysis::regression;
use emucap::live::link::{Capabilities, EmulatorIdentity, FakeLink};

#[test]
fn recording_import_requires_the_configured_retained_root() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    std::fs::create_dir(&root_path).unwrap();
    let inside = root_path.join("movie.txt");
    let outside = parent.path().join("outside.txt");
    std::fs::write(&inside, b"0:a\n").unwrap();
    std::fs::write(&outside, b"0:b\n").unwrap();

    assert!(debug_surface::open_recording_import(None, &inside).is_err());
    let root = emucap::mcp_files::MemoryImportRoot::open(&root_path).unwrap();
    assert!(debug_surface::open_recording_import(Some(&root), &inside).is_ok());
    assert!(debug_surface::open_recording_import(Some(&root), &outside).is_err());
}

struct DetReplayLink {
    running: bool,
    fail_resume: bool,
    caps: Capabilities,
    obs_queue: std::collections::VecDeque<&'static str>,
}

struct StepWireLink {
    caps: Capabilities,
    last_method: Option<String>,
    last_params: Option<serde_json::Value>,
}

struct InputWireLink {
    caps: Capabilities,
    calls: Vec<(String, serde_json::Value)>,
}

struct LazyNp2CapabilityLink {
    caps: Capabilities,
    calls: Vec<String>,
}

struct DumpWireLink {
    caps: Capabilities,
    dump_path: Option<std::path::PathBuf>,
}

impl DumpWireLink {
    fn new() -> Self {
        Self {
            caps: Capabilities::empty(),
            dump_path: None,
        }
    }
}

impl EmulatorLink for DumpWireLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        match method {
            "dump_memory" => {
                let path = std::path::PathBuf::from(params["path"].as_str().unwrap());
                std::fs::write(path.join("main.bin"), b"dump").unwrap();
                self.dump_path = Some(path);
                Ok(serde_json::json!({"regions": 1}))
            }
            "get_state" => Ok(serde_json::json!({"state": {"cpu.pc": 42}})),
            other => Err(LinkError::Protocol(format!("unexpected: {other}"))),
        }
    }
}

impl EmulatorLink for LazyNp2CapabilityLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.calls.push(method.into());
        assert_eq!(
            method, "status",
            "save output admission must precede save_state"
        );
        self.caps.protocol_version = 1;
        self.caps.methods = vec!["status".into(), "save_state".into()];
        self.caps.identity.adapter = Some("np2kai-libretro".into());
        Ok(serde_json::json!({"state":"frozen"}))
    }
}

impl InputWireLink {
    fn new() -> Self {
        Self {
            caps: Capabilities {
                protocol_version: 1,
                methods: vec!["status".into(), "touch".into()],
                memory_types: vec![],
                memory_regions: vec![],
                breakpoint_kinds: vec![],
                contracts: emucap::contracts::ContractAdvertisement::Reported(
                    emucap::contracts::AdvertisedContracts {
                        catalog: emucap::contracts::CATALOG_ID.into(),
                        active_exceptions: vec![],
                        constraints: None,
                        authority: None,
                    },
                ),
                recording: None,
                features: Default::default(),
                identity: EmulatorIdentity::default(),
            },
            calls: vec![],
        }
    }
}

impl EmulatorLink for InputWireLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        if method == "status" {
            return Ok(serde_json::json!({"connected": true, "state": "frozen"}));
        }
        self.calls.push((method.into(), params));
        Ok(serde_json::json!({"status": "completed"}))
    }
}

impl StepWireLink {
    fn new() -> Self {
        Self {
            caps: Capabilities {
                protocol_version: 1,
                methods: vec!["step".into()],
                memory_types: vec![],
                memory_regions: vec![],
                breakpoint_kinds: vec![],
                contracts: emucap::contracts::ContractAdvertisement::Unreported,
                recording: None,
                features: Default::default(),
                identity: EmulatorIdentity::default(),
            },
            last_method: None,
            last_params: None,
        }
    }
}

impl EmulatorLink for StepWireLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        self.last_method = Some(method.into());
        self.last_params = Some(params);
        Ok(serde_json::json!({"status": "completed", "state": "frozen"}))
    }
}

impl DetReplayLink {
    fn new(methods: &[&str]) -> Self {
        Self {
            caps: Capabilities {
                protocol_version: 1,
                methods: methods.iter().map(|method| (*method).to_string()).collect(),
                memory_types: vec![],
                memory_regions: vec![],
                breakpoint_kinds: vec![],
                contracts: emucap::contracts::ContractAdvertisement::Unreported,
                recording: None,
                features: Default::default(),
                identity: EmulatorIdentity::default(),
            },
            running: false,
            fail_resume: false,
            obs_queue: std::collections::VecDeque::new(),
        }
    }

    fn obs(mut self, hexes: &[&'static str]) -> Self {
        self.obs_queue = hexes.iter().copied().collect();
        self
    }
}

impl EmulatorLink for DetReplayLink {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn call(
        &mut self,
        method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, LinkError> {
        match method {
            "status" => {
                Ok(serde_json::json!({"state":if self.running {"running"} else {"frozen"}}))
            }
            "pause" => {
                self.running = false;
                Ok(serde_json::json!({"state":"frozen"}))
            }
            "resume" => {
                if self.fail_resume {
                    return Err(LinkError::Protocol("resume failed".into()));
                }
                self.running = true;
                Ok(serde_json::json!({"state":"running"}))
            }
            "reset" | "set_input" | "step" | "clear_all_breakpoints" => Ok(serde_json::json!({})),
            "read_memory" => Ok(serde_json::json!({
                "hex": self.obs_queue.pop_front().unwrap_or("00")
            })),
            other => Err(LinkError::Protocol(format!("unexpected: {other}"))),
        }
    }
}

fn det_input_case() -> (tempfile::TempDir, std::path::PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("c");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("inputs.movie"), "0:enter\n").unwrap();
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
            anchor: None,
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
    regression::save_case(&directory, &case).unwrap();
    (temporary, directory)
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
fn server_info_identifies_the_control_binary() {
    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let info = Emucap::new(shared).get_info();
    assert_eq!(info.server_info.name, "emucap-mcp");
    assert_eq!(info.server_info.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(info.instructions.as_deref(), Some(SERVER_INSTRUCTIONS));
}

#[test]
fn file_authority_changes_the_advertised_memory_sources() {
    let link: SharedLink = Arc::new(Mutex::new(FakeLink::ok(serde_json::json!({}))));
    let disabled = Emucap::new(link.clone());
    let mut disabled_status = serde_json::json!({
        "contracts": {"constraints": {"memory.write.input_sources": ["hex"]}}
    });
    disabled.apply_file_authority(&mut disabled_status);
    assert_eq!(
        disabled_status.pointer("/contracts/constraints/memory.write.input_sources"),
        Some(&serde_json::json!(["hex"]))
    );
    assert_eq!(
        disabled_status.pointer("/host_file_authority/export/enabled"),
        Some(&serde_json::json!(false))
    );

    let root = tempfile::tempdir().unwrap();
    let import = emucap::mcp_files::MemoryImportRoot::open(root.path()).unwrap();
    let export = emucap::mcp_files::McpExportRoot::open(root.path()).unwrap();
    let enabled = Emucap::with_file_roots(link, Some(import), Some(export));
    let mut enabled_status = serde_json::json!({
        "contracts": {"constraints": {"memory.write.input_sources": ["hex"]}}
    });
    enabled.apply_file_authority(&mut enabled_status);
    assert_eq!(
        enabled_status.pointer("/contracts/constraints/memory.write.input_sources"),
        Some(&serde_json::json!(["hex", "file"]))
    );
    assert_eq!(
        enabled_status.pointer("/contracts/constraints/memory.write.file_policy"),
        Some(&serde_json::json!(
            "regular_single_link_no_symlink_components"
        ))
    );
    assert_eq!(
        enabled_status.pointer("/host_file_authority/export/enabled"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(
        enabled_status.pointer("/host_file_authority/memory_import/directory_policy"),
        Some(&serde_json::json!(
            "existing_real_no_symlink_directory_with_bounded_retained_handle_staging"
        ))
    );
    let purposes = enabled_status
        .pointer("/host_file_authority/memory_import/purposes")
        .and_then(serde_json::Value::as_array)
        .unwrap();
    for purpose in [
        "analysis.regression_run.suite_dir",
        "analysis.verify_determinism.case_dir",
        "snapshot_receipt.path",
    ] {
        assert!(purposes.iter().any(|value| value == purpose), "{purpose}");
    }
}

#[test]
fn control_mcp_consumer_metadata_is_english() {
    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let server = Emucap::new(shared);
    let instructions = server.get_info().instructions.unwrap_or_default();
    let tools = serde_json::to_string(&server.tool_router.list_all()).unwrap();
    assert!(!contains_hangul(&instructions), "{instructions}");
    assert!(!contains_hangul(&tools), "{tools}");
    assert!(
        instructions.len() <= 4 * 1024,
        "Server Instructions exceeded the public context budget"
    );
}

#[test]
fn instructions_limit_state_loads_to_trusted_sources() {
    assert!(SERVER_INSTRUCTIONS.contains(
        "native loader receives a state file as is, so load only states from a source the\nuser trusts."
    ));
}

#[tokio::test]
async fn analysis_dispatcher_is_the_only_analysis_tool_surface() {
    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let server = Emucap::new(shared);

    let initial: Vec<_> = server
        .visible_tools()
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
    assert!(initial.iter().any(|name| name == "analysis"));
    for name in ["regression_run", "verify_determinism"] {
        assert!(!initial.iter().any(|visible| visible == name));
        assert!(server.get_tool(name).is_none());
    }

    let description = server
        .analysis(Parameters(AnalysisArgs {
            operation: AnalysisOperation::Describe,
            arguments: None,
        }))
        .await
        .structured_content
        .expect("analysis description");
    assert_eq!(description["surface"], "analysis");
    assert_eq!(
        description["limits"]["suite_state_bytes"],
        crate::regression_import::MAX_SUITE_STATE_BYTES
    );
    assert!(description["operations"]["regression_run"]["arguments_schema"].is_object());
    assert!(description["operations"]["verify_determinism"]["arguments_schema"].is_object());
    assert_eq!(description["next_action"]["tool"], "analysis");
}

#[test]
fn front_panel_exposes_basic_controls_and_hides_drawer_operations() {
    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let server = Emucap::new(shared);
    let visible: std::collections::BTreeSet<_> = server
        .visible_tools()
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
    let expected: std::collections::BTreeSet<_> = emucap::contracts::catalog()
        .features
        .iter()
        .filter(|feature| feature.surface == "public")
        .flat_map(|feature| match &feature.route {
            Some(route) => vec![route.clone()],
            None => feature.methods.clone(),
        })
        .collect();
    assert_eq!(visible, expected, "tools/list drifted from contract routes");

    for name in [
        "bootstrap",
        "launch_plan",
        "launch",
        "reattach",
        "stop",
        "status",
        "tap",
        "change_media",
        "write_memory",
        "read_memory_batch",
        "disassemble",
        "call_stack",
        "set_breakpoint",
        "clear_breakpoint",
        "list_breakpoints",
        "clear_all_breakpoints",
        "poll_events",
        "pause",
        "step",
        "resume",
        "pointer",
        "debug",
        "analysis",
    ] {
        assert!(visible.contains(name), "missing front-panel tool: {name}");
    }
    for name in [
        "input_control",
        "run_frames",
        "wait_for_running_frames",
        "advance_and_freeze",
        "set_input",
        "touch",
        "press_buttons",
        "hold_touch",
        "release_touch",
        "pulse_touch_while_running",
        "hold_until",
        "record_window",
        "power_cycle",
    ] {
        assert!(!visible.contains(name), "drawer operation leaked: {name}");
        assert!(server.get_tool(name).is_none());
    }
}

#[test]
fn drawer_operation_registries_match_the_contract_catalog() {
    for (route, implementation) in [
        ("debug", debug_surface::operation_ids()),
        ("pointer", pointer_surface::operation_ids()),
    ] {
        let expected: std::collections::BTreeSet<_> = emucap::contracts::catalog()
            .features
            .iter()
            .filter(|feature| feature.route.as_deref() == Some(route))
            .flat_map(|feature| feature.methods.iter().map(String::as_str))
            .collect();
        let actual: std::collections::BTreeSet<_> = implementation.iter().copied().collect();
        assert_eq!(actual, expected, "{route} drawer drifted from catalog");
    }
}

#[test]
fn drawers_publish_only_current_operations_and_bind_execution_to_the_revision() {
    let status = serde_json::json!({
        "contracts": {"state": "validated"},
        "capability_revision": "revision-a",
        "methods": [
            "probe",
            "power_cycle",
            "execution_speed",
            "disassemble",
            "set_input",
            "hold_touch",
            "release_touch",
            "pulse_touch_while_running"
        ],
        "input_buttons": ["a", "b"]
    });
    let debug = debug_surface::describe(&status);
    assert!(debug["operations"]["probe"].is_object());
    assert!(debug["operations"]["power_cycle"].is_object());
    assert!(debug["operations"]["execution_speed"]["arguments_schema"].is_object());
    assert!(debug["operations"].get("disassemble").is_none());
    assert!(debug["operations"].get("record_window").is_none());
    assert_eq!(debug["capability_revision"], "revision-a");
    assert!(!serde_json::to_string(&debug).unwrap().contains("snes_"));

    for operation in [
        "set_input",
        "hold_touch",
        "release_touch",
        "pulse_touch_while_running",
    ] {
        assert!(debug["operations"][operation]["arguments_schema"].is_object());
    }
    assert_eq!(debug["input_buttons"], serde_json::json!(["a", "b"]));
    let pointer = pointer_surface::describe(&status);
    assert_eq!(pointer["available"], false);
    assert_eq!(pointer["operations"], serde_json::json!({}));
    assert_ne!(pointer["next_action"]["tool"], "pointer");
    assert!(pointer.get("input_buttons").is_none());
    let mut pointer_status = status.clone();
    pointer_status["methods"] =
        serde_json::json!(["move_pointer", "click_pointer", "drag_pointer", "set_input"]);
    let pointer = pointer_surface::describe(&pointer_status);
    assert_eq!(pointer["available"], true);
    assert_eq!(pointer["operations"].as_object().unwrap().len(), 3);
    assert!(pointer["operations"].get("set_input").is_none());
    assert!(debug_surface::describe(&pointer_status)["operations"]
        .get("move_pointer")
        .is_none());

    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let server = Emucap::new(shared);
    assert!(server
        .validate_routed_operation(&status, "debug", "probe", Some("revision-a"), true, true,)
        .is_ok());
    for revision in [None, Some("stale-revision")] {
        assert!(server
            .validate_routed_operation(&status, "debug", "probe", revision, true, true,)
            .is_err());
    }
}

#[tokio::test]
async fn step_keeps_the_existing_exact_frozen_wire_contract() {
    let concrete = Arc::new(Mutex::new(StepWireLink::new()));
    let shared: SharedLink = concrete.clone();
    let server = Emucap::new(shared);
    let result = temporal::tests::request(
        server,
        "step",
        serde_json::json!({"count":2,"unit":"frames"}),
    )
    .await;
    assert_ne!(result["isError"], true);
    let link = concrete.lock().unwrap();
    assert_eq!(link.last_method.as_deref(), Some("step"));
    assert_eq!(link.last_params, Some(serde_json::json!({"frames": 2})));
}

#[tokio::test]
async fn debugger_cpu_and_mode_selection_reaches_the_adapter_wire() {
    let concrete = Arc::new(Mutex::new(StepWireLink::new()));
    let shared: SharedLink = concrete.clone();
    let server = Emucap::new(shared);

    let result = server
        .disassemble(Parameters(DisassembleArgs {
            address: Num(0x0200_0000),
            count: 4,
            output_path: None,
            cpu: Some("arm7".into()),
            mode: Some("thumb".into()),
        }))
        .await;
    assert_ne!(result.is_error, Some(true));
    {
        let link = concrete.lock().unwrap();
        assert_eq!(link.last_method.as_deref(), Some("disassemble"));
        assert_eq!(
            link.last_params,
            Some(serde_json::json!({
                "address": 0x0200_0000,
                "count": 4,
                "cpu": "arm7",
                "mode": "thumb"
            }))
        );
    }

    let result = server
        .call_stack(Parameters(CallStackArgs {
            cpu: Some("arm7".into()),
        }))
        .await;
    assert_ne!(result.is_error, Some(true));
    let link = concrete.lock().unwrap();
    assert_eq!(link.last_method.as_deref(), Some("call_stack"));
    assert_eq!(link.last_params, Some(serde_json::json!({"cpu": "arm7"})));
}

#[tokio::test]
async fn named_touch_operations_preserve_the_single_wire_contract() {
    let concrete = Arc::new(Mutex::new(InputWireLink::new()));
    let shared: SharedLink = concrete.clone();
    let server = Emucap::new(shared);
    let status = server.current_surface_status().expect("touch status");
    let revision = status["capability_revision"]
        .as_str()
        .expect("capability revision")
        .to_string();

    for (operation, arguments) in [
        ("hold_touch", serde_json::json!({"x": 10, "y": 20})),
        ("release_touch", serde_json::json!({})),
        (
            "pulse_touch_while_running",
            serde_json::json!({"x": 30, "y": 40, "frames": 5}),
        ),
    ] {
        assert!(server
            .validate_routed_operation(
                &status,
                "debug",
                operation,
                Some(&revision),
                debug_surface::supports(operation),
                debug_surface::advertised(&status, operation)
            )
            .is_ok());
        let result = debug_surface::input::execute(
            &server,
            &status,
            operation,
            Some(arguments.as_object().unwrap().clone()),
        )
        .await;
        assert_ne!(result.is_error, Some(true), "{operation}");
    }

    assert_eq!(
        concrete.lock().unwrap().calls,
        vec![
            (
                "touch".into(),
                serde_json::json!({"port": 0, "x": 10, "y": 20})
            ),
            (
                "touch".into(),
                serde_json::json!({"port": 0, "release": true})
            ),
            (
                "touch".into(),
                serde_json::json!({"port": 0, "x": 30, "y": 40, "frames": 5}),
            ),
        ]
    );
}

#[tokio::test]
async fn repeated_status_keeps_live_state_and_omits_unchanged_capabilities() {
    let shared: SharedLink = Arc::new(Mutex::new(FakeLink::ok(serde_json::json!({
        "connected": true,
        "execution": {"state": "frozen"},
        "execution_limits": {"frame": {"max_count": 60}}
    }))));
    let server = Emucap::new(shared);

    let first = server
        .status(Parameters(StatusArgs {
            known_capability_revision: None,
        }))
        .await;
    let first = first.structured_content.expect("full status JSON");
    let revision = first["capability_revision"]
        .as_str()
        .expect("capability revision")
        .to_string();
    assert_eq!(first["capability_snapshot"], "full");
    assert!(first["methods"].is_array());

    let repeated = server
        .status(Parameters(StatusArgs {
            known_capability_revision: Some(revision.clone()),
        }))
        .await;
    let repeated = repeated.structured_content.expect("compact status JSON");
    assert_eq!(repeated["capability_revision"], revision);
    assert_eq!(repeated["capability_snapshot"], "unchanged");
    assert_eq!(repeated["execution"]["state"], "frozen");
    assert!(repeated.get("continuity").is_some());
    assert!(repeated.get("methods").is_none());
    assert!(
        serde_json::to_vec(&repeated)
            .expect("serialize compact connected status")
            .len()
            <= 4 * 1024
    );
}

#[test]
fn stop_is_exposed_as_a_host_lifecycle_tool_with_required_generation_identity() {
    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let tools = Emucap::new(shared).tool_router.list_all();
    let stop = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "stop")
        .expect("stop tool");
    let schema = serde_json::to_value(&stop.input_schema).unwrap();
    assert_eq!(schema["required"], serde_json::json!(["launch_id"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["launch_id"]["type"], "string");
}

#[test]
fn reattach_is_exposed_as_an_exact_generation_lifecycle_tool() {
    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let tools = Emucap::new(shared).tool_router.list_all();
    let reattach = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "reattach")
        .expect("reattach tool");
    let schema = serde_json::to_value(&reattach.input_schema).unwrap();
    assert_eq!(schema["required"], serde_json::json!(["launch_id"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["launch_id"]["type"], "string");
}

#[test]
fn debugger_tools_expose_optional_cpu_and_instruction_mode_routing() {
    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let tools = Emucap::new(shared).tool_router.list_all();

    let disassemble = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "disassemble")
        .expect("disassemble tool");
    let schema = serde_json::to_value(&disassemble.input_schema).unwrap();
    assert!(schema["properties"]["cpu"].is_object());
    assert!(schema["properties"]["mode"].is_object());

    let call_stack = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "call_stack")
        .expect("call_stack tool");
    let schema = serde_json::to_value(&call_stack.input_schema).unwrap();
    assert!(schema["properties"]["cpu"].is_object());
}

#[test]
fn record_window_drawer_schema_is_generic_and_requires_an_explicit_evidence_root() {
    let description = debug_surface::describe(&serde_json::json!({
        "contracts": {"state": "validated"},
        "capability_revision": "revision-a",
        "methods": ["record_window"]
    }));
    let schema = &description["operations"]["record_window"]["arguments_schema"];
    assert_eq!(
        schema["required"],
        serde_json::json!(["output_root", "frames"])
    );
    let mut properties: Vec<_> = schema["properties"]
        .as_object()
        .expect("record_window properties")
        .keys()
        .map(String::as_str)
        .collect();
    properties.sort_unstable();
    assert_eq!(
        properties,
        [
            "event_arming_overrides",
            "event_classes",
            "event_filters",
            "frames",
            "initial_snapshots",
            "initial_state",
            "input_path",
            "limits",
            "origin",
            "output_root",
            "poll_replay",
            "require_repeatable",
            "save_start",
            "start_on",
            "stop_on",
            "terminal_snapshots",
            "terminal_state_profile",
            "warmup_frames"
        ]
    );
    let snapshot_items = &schema["properties"]["terminal_snapshots"]["items"];
    let definition = snapshot_items["$ref"]
        .as_str()
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
        .expect("terminal snapshot definition reference");
    let snapshot = &schema["$defs"][definition];
    assert_eq!(snapshot["type"], "object");
    assert_eq!(
        snapshot["required"],
        serde_json::json!(["label", "memory_type", "address", "length"])
    );
}

#[test]
fn broker_probe_rejects_an_unauthenticated_listener() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    assert!(!broker_session_ready(
        &listener.local_addr().unwrap().to_string()
    ));
}

#[cfg(unix)]
#[test]
fn broker_helper_child_is_waited_by_reaper_thread() {
    let command = std::process::Command::new("true");
    spawn_reaped(command).join().unwrap().unwrap();
}

#[cfg(unix)]
#[test]
fn broker_helper_reports_failed_exit_after_spawn() {
    let mut command = std::process::Command::new("sh");
    command.args(["-c", "exit 127"]);
    let error = spawn_reaped(command).join().unwrap().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Other);
    assert!(error.to_string().contains("127"), "{error}");
}

#[test]
fn broker_missing_helper_reports_spawn_failure() {
    let root = tempfile::tempdir().unwrap();
    let command = std::process::Command::new(root.path().join("missing-broker"));
    assert!(spawn_reaped(command).join().unwrap().is_err());
}

#[test]
fn image_output_publishes_screenshot_provenance() {
    let result = tool_output_result(ToolOutput::Image {
        png_base64: "QUJD".into(),
        saved_path: Some("/tmp/shot.png".into()),
        provenance: serde_json::json!({
            "sha256": "abc",
            "byte_len": 3,
            "frame_before": 42,
            "frame_after": 42,
            "state": "frozen",
        }),
    });
    assert!(result
        .content
        .first()
        .and_then(|block| block.as_image())
        .is_some());
    let metadata = result.structured_content.as_ref().unwrap();
    assert_eq!(metadata["saved_path"], "/tmp/shot.png");
    assert_eq!(metadata["provenance"]["sha256"], "abc");
    assert_eq!(metadata["provenance"]["frame_before"], 42);
    assert_eq!(metadata["provenance"]["frame_after"], 42);
    assert_eq!(metadata["provenance"]["state"], "frozen");
    assert_eq!(body_text(&result), metadata.to_string());
}

// 한 도구가 lock을 쥔 채 panic해 뮤텍스가 poisoned돼도, link() 헬퍼가 복구해 서버가
// 죽지 않는지(다음 호출이 panic 안 함). poison이면 lock().unwrap()은 panic한다.
#[test]
fn link_helper_recovers_from_poison() {
    let shared: SharedLink = Arc::new(Mutex::new(
        tcp::lazy("127.0.0.1:0", Duration::from_millis(50)).unwrap(),
    ));
    let server = Emucap::new(shared.clone());
    let s2 = shared.clone();
    let _ = std::thread::spawn(move || {
        let _g = s2.lock().unwrap();
        panic!("의도적 poison");
    })
    .join();
    assert!(
        shared.is_poisoned(),
        "테스트 전제: 뮤텍스가 poison돼야 한다"
    );
    // 복구 — panic하면 테스트 실패.
    let _guard = server.link();
}

#[test]
fn verify_determinism_returns_result_without_ledger() {
    // 단일-writer: 제어 MCP는 원장에 쓰지 않고 결과만 반환한다(원장 바인딩·gate 기록 없음).
    let link: SharedLink = Arc::new(Mutex::new(
        DetReplayLink::new(&[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
            "resume",
        ])
        .obs(&["aa", "aa"]),
    ));
    let (temporary, dir) = det_input_case();
    let import_root = emucap::mcp_files::MemoryImportRoot::open(temporary.path()).unwrap();
    let srv = Emucap::with_file_roots(link, Some(import_root), None);
    let args = VerifyDeterminismArgs {
        case_dir: dir.to_string_lossy().to_string(),
        observe: Some("memory".into()),
        memory_type: Some("w".into()),
        address: Some(Num(0)),
        length: Some(Num(1)),
        replays: Some(2),
    };
    let res = srv.verify_determinism_impl(args);
    assert_ne!(res.is_error, Some(true)); // success: is_error ≠ Some(true)
    let body = body_text(&res);
    assert!(body.contains("\"outcome\":\"reproducible\""), "{body}");
    assert!(body.contains("\"reproducible\":true"), "{body}");
    assert!(body.contains("\"passed\":true"), "{body}");
    // 원장 바인딩 흔적이 없어야(반환만): gate_logged/run_id 키 부재
    assert!(!body.contains("gate_logged"), "{body}");
    assert!(!body.contains("\"run_id\""), "{body}");
}

#[test]
fn verify_determinism_rejects_replays_below_two() {
    let link: SharedLink = Arc::new(Mutex::new(DetReplayLink::new(&["reset"])));
    let srv = Emucap::new(link);
    let (_t, dir) = det_input_case();
    let args = VerifyDeterminismArgs {
        case_dir: dir.to_string_lossy().to_string(),
        observe: None,
        memory_type: None,
        address: None,
        length: None,
        replays: Some(1),
    };
    let res = srv.verify_determinism_impl(args);
    assert_eq!(res.is_error, Some(true));
}

#[tokio::test]
async fn file_write_stages_bytes_before_calling_the_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("payload.bin");
    std::fs::write(&path, [0xaa, 0xbb, 0xcc, 0xdd]).unwrap();

    let concrete = Arc::new(Mutex::new(FakeLink::ok(serde_json::json!({"written": 2}))));
    let shared: SharedLink = concrete.clone();
    let import_root = emucap::mcp_files::MemoryImportRoot::open(dir.path()).unwrap();
    let srv = Emucap::with_file_roots(shared, Some(import_root), None);
    let result = srv
        .write_memory(Parameters(WriteMemoryArgs {
            memory_type: "ram".into(),
            address: Num(0x20),
            hex: None,
            input_file: Some(WriteMemoryFileArgs {
                path: path.to_string_lossy().into_owned(),
                offset: Some(Num(1)),
                length: Num(2),
                sha256: None,
            }),
        }))
        .await;

    assert_ne!(result.is_error, Some(true));
    let body = body_text(&result);
    assert!(body.contains("\"input_kind\":\"file\""), "{body}");
    assert!(body.contains("\"input_bytes\":2"), "{body}");

    let link = concrete.lock().unwrap();
    assert_eq!(link.last_method.as_deref(), Some("write_memory"));
    assert_eq!(
        link.last_params,
        Some(serde_json::json!({
            "memory_type": "ram",
            "address": 0x20,
            "hex": "bbcc",
        }))
    );
    assert!(
        !link
            .last_params
            .as_ref()
            .unwrap()
            .to_string()
            .contains(path.to_string_lossy().as_ref()),
        "host path must not cross the adapter protocol boundary"
    );
}

#[tokio::test]
async fn file_write_validation_failure_has_no_adapter_side_effect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("payload.bin");
    std::fs::write(&path, [0xaa, 0xbb]).unwrap();

    let concrete = Arc::new(Mutex::new(FakeLink::ok(serde_json::json!({"written": 2}))));
    let shared: SharedLink = concrete.clone();
    let import_root = emucap::mcp_files::MemoryImportRoot::open(dir.path()).unwrap();
    let srv = Emucap::with_file_roots(shared, Some(import_root), None);
    let result = srv
        .write_memory(Parameters(WriteMemoryArgs {
            memory_type: "ram".into(),
            address: Num(0x20),
            hex: None,
            input_file: Some(WriteMemoryFileArgs {
                path: path.to_string_lossy().into_owned(),
                offset: None,
                length: Num(2),
                sha256: Some("0".repeat(64)),
            }),
        }))
        .await;

    assert_eq!(result.is_error, Some(true));
    assert!(body_text(&result).contains("sha256 mismatch"));
    let link = concrete.lock().unwrap();
    assert_eq!(link.last_method, None);
    assert_eq!(link.last_params, None);
}

#[tokio::test]
async fn disabled_file_input_has_no_adapter_side_effect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("payload.bin");
    std::fs::write(&path, [0xaa]).unwrap();
    let concrete = Arc::new(Mutex::new(FakeLink::ok(serde_json::json!({"written": 1}))));
    let shared: SharedLink = concrete.clone();
    let srv = Emucap::new(shared);

    let result = srv
        .write_memory(Parameters(WriteMemoryArgs {
            memory_type: "ram".into(),
            address: Num(0x20),
            hex: None,
            input_file: Some(WriteMemoryFileArgs {
                path: path.display().to_string(),
                offset: None,
                length: Num(1),
                sha256: None,
            }),
        }))
        .await;

    assert_eq!(result.is_error, Some(true));
    assert!(body_text(&result).contains("input_file is disabled"));
    assert_eq!(concrete.lock().unwrap().last_method, None);
}

#[tokio::test]
async fn rejected_offload_path_has_no_adapter_side_effect() {
    let export_dir = tempfile::tempdir().unwrap();
    let outside_dir = tempfile::tempdir().unwrap();
    let output = outside_dir.path().join("matches.json");
    let concrete = Arc::new(Mutex::new(FakeLink::ok(
        serde_json::json!({"matches": [1, 2]}),
    )));
    let shared: SharedLink = concrete.clone();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();
    let srv = Emucap::with_file_roots(shared, None, Some(export_root));

    let result = srv
        .find_pattern(Parameters(FindPatternArgs {
            memory_type: "ram".into(),
            hex: "00".into(),
            start: None,
            length: None,
            max_matches: 16,
            align: 1,
            output_path: Some(output.display().to_string()),
        }))
        .await;

    assert_eq!(result.is_error, Some(true));
    assert!(!output.exists());
    assert_eq!(concrete.lock().unwrap().last_method, None);
}

#[tokio::test]
async fn admitted_offload_publishes_one_fresh_file() {
    let export_dir = tempfile::tempdir().unwrap();
    let output = export_dir.path().join("matches.json");
    let concrete = Arc::new(Mutex::new(FakeLink::ok(
        serde_json::json!({"matches": [1, 2]}),
    )));
    let shared: SharedLink = concrete.clone();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();
    let srv = Emucap::with_file_roots(shared, None, Some(export_root));

    let result = srv
        .find_pattern(Parameters(FindPatternArgs {
            memory_type: "ram".into(),
            hex: "00".into(),
            start: None,
            length: None,
            max_matches: 16,
            align: 1,
            output_path: Some(output.display().to_string()),
        }))
        .await;

    assert_ne!(result.is_error, Some(true));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&output).unwrap()).unwrap(),
        serde_json::json!({"matches": [1, 2]})
    );
    assert_eq!(
        concrete.lock().unwrap().last_method.as_deref(),
        Some("find_pattern")
    );
}

#[tokio::test]
async fn rejected_screenshot_path_is_checked_before_capture() {
    let export_dir = tempfile::tempdir().unwrap();
    let outside_dir = tempfile::tempdir().unwrap();
    let output = outside_dir.path().join("shot.png");
    std::fs::write(&output, b"protected").unwrap();
    let concrete = Arc::new(Mutex::new(FakeLink::ok(
        serde_json::json!({"png_base64": "QUJD"}),
    )));
    let shared: SharedLink = concrete.clone();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();
    let srv = Emucap::with_file_roots(shared, None, Some(export_root));

    let result = srv
        .screenshot(Parameters(ScreenshotArgs {
            save_path: Some(output.display().to_string()),
        }))
        .await;

    assert_eq!(result.is_error, Some(true));
    assert_eq!(std::fs::read(output).unwrap(), b"protected");
    assert_eq!(concrete.lock().unwrap().last_method, None);
}

#[tokio::test]
async fn rejected_dump_directory_is_checked_before_adapter_capture() {
    let export_dir = tempfile::tempdir().unwrap();
    let outside_dir = tempfile::tempdir().unwrap();
    let output = outside_dir.path().join("dump");
    let concrete = Arc::new(Mutex::new(FakeLink::ok(serde_json::json!({}))));
    let shared: SharedLink = concrete.clone();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();
    let srv = Emucap::with_file_roots(shared, None, Some(export_root));

    let result = srv
        .dump_memory(Parameters(crate::args::PathArgs {
            path: output.display().to_string(),
        }))
        .await;

    assert_eq!(result.is_error, Some(true));
    assert!(!output.exists());
    assert_eq!(concrete.lock().unwrap().last_method, None);
}

#[tokio::test]
async fn admitted_dump_directory_reaches_adapter_with_canonical_fresh_path() {
    let export_dir = tempfile::tempdir().unwrap();
    let output = export_dir.path().join("dump");
    let concrete = Arc::new(Mutex::new(DumpWireLink::new()));
    let shared: SharedLink = concrete.clone();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();
    let srv = Emucap::with_file_roots(shared, None, Some(export_root));

    let result = srv
        .dump_memory(Parameters(crate::args::PathArgs {
            path: output.display().to_string(),
        }))
        .await;

    assert_ne!(result.is_error, Some(true));
    let link = concrete.lock().unwrap();
    let staging = link.dump_path.as_ref().unwrap();
    assert_eq!(
        staging.parent().and_then(std::path::Path::parent),
        Some(std::fs::canonicalize(export_dir.path()).unwrap().as_path())
    );
    assert_eq!(std::fs::read(output.join("main.bin")).unwrap(), b"dump");
    assert!(output.join("state.json").is_file());
    let body: serde_json::Value = serde_json::from_str(&body_text(&result)).unwrap();
    assert_eq!(
        body["path"],
        serde_json::json!(std::fs::canonicalize(export_dir.path())
            .unwrap()
            .join("dump"))
    );
}

#[test]
fn snapshot_copy_import_requires_root_and_reads_only_an_authorized_member() {
    let parent = tempfile::tempdir().unwrap();
    let imports = parent.path().join("imports");
    std::fs::create_dir(&imports).unwrap();
    let inside = imports.join("copy.mss");
    let outside = parent.path().join("outside.mss");
    std::fs::write(&inside, b"authorized-copy").unwrap();
    std::fs::write(&outside, b"outside-copy").unwrap();
    let link: SharedLink = Arc::new(Mutex::new(FakeLink::ok(serde_json::json!({}))));

    let disabled = Emucap::with_file_roots(Arc::clone(&link), None, None);
    assert_eq!(
        state_snapshot::read_snapshot_copy(disabled.memory_import_root.as_ref(), None).unwrap(),
        None
    );
    assert!(state_snapshot::read_snapshot_copy(
        disabled.memory_import_root.as_ref(),
        Some(inside.to_str().unwrap())
    )
    .is_err());

    let import_root = emucap::mcp_files::MemoryImportRoot::open(&imports).unwrap();
    let enabled = Emucap::with_file_roots(link, Some(import_root), None);
    assert!(state_snapshot::read_snapshot_copy(
        enabled.memory_import_root.as_ref(),
        Some(outside.to_str().unwrap())
    )
    .is_err());
    assert_eq!(
        state_snapshot::read_snapshot_copy(
            enabled.memory_import_root.as_ref(),
            Some(inside.to_str().unwrap())
        )
        .unwrap(),
        Some(b"authorized-copy".to_vec())
    );
    assert_eq!(
        state_snapshot::read_snapshot_copy(enabled.memory_import_root.as_ref(), None).unwrap(),
        None
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let linked = imports.join("linked.mss");
        symlink(&outside, &linked).unwrap();
        assert!(state_snapshot::read_snapshot_copy(
            enabled.memory_import_root.as_ref(),
            Some(linked.to_str().unwrap())
        )
        .is_err());
        let hard_link = imports.join("hard-linked.mss");
        std::fs::hard_link(&outside, &hard_link).unwrap();
        assert!(state_snapshot::read_snapshot_copy(
            enabled.memory_import_root.as_ref(),
            Some(hard_link.to_str().unwrap())
        )
        .is_err());
    }
}

#[tokio::test]
async fn admitted_screenshot_publishes_verified_png_bytes() {
    let export_dir = tempfile::tempdir().unwrap();
    let output = export_dir.path().join("shot.png");
    let concrete = Arc::new(Mutex::new(FakeLink::ok(
        serde_json::json!({"png_base64": "QUJD"}),
    )));
    let shared: SharedLink = concrete.clone();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();
    let srv = Emucap::with_file_roots(shared, None, Some(export_root));

    let result = srv
        .screenshot(Parameters(ScreenshotArgs {
            save_path: Some(output.display().to_string()),
        }))
        .await;

    assert_ne!(result.is_error, Some(true));
    assert_eq!(std::fs::read(output).unwrap(), b"ABC");
    assert_eq!(
        concrete.lock().unwrap().last_method.as_deref(),
        Some("screenshot")
    );
}

#[test]
fn np2kai_save_authority_rejects_an_existing_sidecar_before_reserving_the_main_file() {
    let export_dir = tempfile::tempdir().unwrap();
    let output = export_dir.path().join("state.bin");
    let sidecar = export_dir.path().join("state.bin.emucap.json");
    std::fs::write(&sidecar, b"protected").unwrap();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();

    assert!(state_snapshot::admit_adapter_save_authority(
        &export_root,
        &output.display().to_string(),
        true,
    )
    .is_err());
    assert!(!output.exists());
    assert_eq!(std::fs::read(sidecar).unwrap(), b"protected");
}

#[test]
fn lazy_np2kai_link_refreshes_identity_before_sidecar_admission() {
    let export_dir = tempfile::tempdir().unwrap();
    let output = export_dir.path().join("state.bin");
    let sidecar = export_dir.path().join("state.bin.emucap.json");
    std::fs::write(&sidecar, b"protected").unwrap();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();
    let mut link = LazyNp2CapabilityLink {
        caps: Capabilities {
            protocol_version: 1,
            ..Capabilities::empty()
        },
        calls: Vec::new(),
    };

    let needs_sidecar = state_snapshot::np2kai_sidecar_required(&mut link).unwrap();
    assert!(needs_sidecar);
    assert_eq!(link.calls, ["status"]);
    assert!(state_snapshot::admit_adapter_save_authority(
        &export_root,
        &output.display().to_string(),
        needs_sidecar,
    )
    .is_err());
    assert!(!output.exists());
    assert_eq!(std::fs::read(sidecar).unwrap(), b"protected");
}

#[test]
fn determinism_restores_execution_mode_and_reports_cleanup_failure() {
    for (running, fail_resume) in [(false, false), (true, false), (true, true)] {
        let mut mock = DetReplayLink::new(&[
            "reset",
            "pause",
            "set_input",
            "step",
            "read_memory",
            "clear_all_breakpoints",
            "resume",
            "status",
        ])
        .obs(&["aa", "aa"]);
        mock.running = running;
        mock.fail_resume = fail_resume;
        let shared = Arc::new(Mutex::new(mock));
        let (temporary, dir) = det_input_case();
        let import_root = emucap::mcp_files::MemoryImportRoot::open(temporary.path()).unwrap();
        let srv = Emucap::with_file_roots(shared.clone(), Some(import_root), None);
        let result = srv.verify_determinism_impl(VerifyDeterminismArgs {
            case_dir: dir.to_string_lossy().into(),
            observe: Some("memory".into()),
            memory_type: Some("w".into()),
            address: Some(Num(0)),
            length: Some(Num(1)),
            replays: Some(2),
        });
        if fail_resume {
            assert_eq!(result.is_error, Some(true));
            assert!(body_text(&result).contains("cleanup_failed"));
        } else {
            assert_ne!(result.is_error, Some(true), "{}", body_text(&result));
            assert_eq!(shared.lock().unwrap().running, running);
        }
        shared.lock().unwrap().running = running;
        let result = srv.regression_run_impl(RegressionRunArgs {
            suite_dir: dir.parent().unwrap().to_string_lossy().into(),
        });
        if fail_resume {
            assert_eq!(result.is_error, Some(true));
            assert!(body_text(&result).contains("cleanup_failed"));
        } else {
            assert_ne!(result.is_error, Some(true), "{}", body_text(&result));
            assert_eq!(shared.lock().unwrap().running, running);
        }
    }
}

#[test]
fn first_description_refreshes_each_connected_generation_without_a_status_prerequisite() {
    use emucap::live::continuity::{ContinuitySnapshot, TransportState};
    struct DiscoveryLink {
        caps: Capabilities,
        connected: bool,
        reads: usize,
    }
    impl EmulatorLink for DiscoveryLink {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn continuity(&self) -> ContinuitySnapshot {
            let mut snapshot = ContinuitySnapshot::default();
            if self.connected {
                snapshot.transport.state = TransportState::Connected;
            }
            snapshot
        }
        fn call(
            &mut self,
            method: &str,
            _: serde_json::Value,
        ) -> Result<serde_json::Value, LinkError> {
            assert_eq!(method, "status");
            self.reads += 1;
            Ok(serde_json::json!({"connected":true, "state":"frozen",
                "processor_clock_capability":{"domain":"md.m68k_clock"}}))
        }
    }
    let mut caps = FakeLink::ok(serde_json::json!({})).capabilities().clone();
    caps.methods = vec!["status".into(), "execution_speed".into()];
    let link = Arc::new(Mutex::new(DiscoveryLink {
        caps,
        connected: false,
        reads: 0,
    }));
    let server = Emucap::new(link.clone());
    let before = server.surface_description_status().unwrap();
    assert_eq!(link.lock().unwrap().reads, 0);
    for generation in ["launch-first", "launch-second"] {
        {
            let mut link = link.lock().unwrap();
            link.connected = true;
            link.caps.identity.launch_id = Some(generation.into());
        }
        let first = server.surface_description_status().unwrap();
        assert_eq!(first["connected"], true);
        assert_ne!(first["capability_revision"], before["capability_revision"]);
        assert_eq!(
            first["processor_clock_capability"]["domain"],
            "md.m68k_clock"
        );
        let reads = link.lock().unwrap().reads;
        assert_eq!(server.surface_description_status().unwrap(), first);
        assert_eq!(link.lock().unwrap().reads, reads);
        let execution = server.current_surface_status().unwrap();
        assert_eq!(
            execution["capability_revision"],
            first["capability_revision"]
        );
    }
    assert_eq!(link.lock().unwrap().reads, 4);
    link.lock().unwrap().connected = false;
    assert_eq!(
        server.surface_description_status().unwrap()["connected"],
        false
    );
    assert_eq!(link.lock().unwrap().reads, 4);
}

#[test]
fn adapter_save_removes_its_empty_reservation_only_after_an_answered_failure() {
    use emucap::live::link::LinkError;
    let export_dir = tempfile::tempdir().unwrap();
    let export_root = emucap::mcp_files::McpExportRoot::open(export_dir.path()).unwrap();
    let authority = |name: &str| {
        let path = export_dir.path().join(name);
        let authority = state_snapshot::admit_adapter_save_authority(
            &export_root,
            &path.display().to_string(),
            false,
        )
        .unwrap();
        (path, authority)
    };

    let (refused, export) = authority("refused.bin");
    let refusal = || LinkError::Emulator {
        kind: "unsafe_halt".into(),
        message: "step to an instruction boundary".into(),
    };
    assert!(export.save(|_| Err(refusal())).is_err());
    assert!(!refused.exists());
    let (_, retry) = authority("refused.bin");
    retry
        .save(|path| {
            std::fs::write(path, b"state").unwrap();
            Ok(ToolOutput::Json(serde_json::json!({ "status": "ok" })))
        })
        .unwrap();
    assert_eq!(std::fs::read(&refused).unwrap(), b"state");

    let (failed, export) = authority("failed.bin");
    export
        .save(|_| Ok(ToolOutput::Json(serde_json::json!({ "status": "failed" }))))
        .unwrap();
    assert!(!failed.exists());

    let (unsupported, export) = authority("recording.bin");
    let mut link = emucap::live::link::FakeLink::ok(serde_json::json!({}));
    assert!(export.save_for_recording(&mut link).is_err());
    assert!(link.last_method.is_none());
    assert!(!unsupported.exists());

    let (partial, export) = authority("partial.bin");
    assert!(export
        .save(|path| {
            std::fs::write(path, b"partial").unwrap();
            Err(refusal())
        })
        .is_err());
    assert_eq!(std::fs::read(&partial).unwrap(), b"partial");

    for error in [
        LinkError::Timeout,
        LinkError::NotConnected,
        LinkError::Cancelled,
        LinkError::Protocol("unreadable response".into()),
    ] {
        let name = format!("{}.bin", error.kind());
        let (pending, export) = authority(&name);
        assert!(export.save(|_| Err(error)).is_err());
        assert!(pending.exists(), "lost reservation after {name}");
        assert!(export_root.admit_new_file(&pending).is_err());
    }
}
