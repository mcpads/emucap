use super::*;
use std::cell::Cell;
use std::collections::VecDeque;
use std::path::Path;
use std::rc::Rc;

use crate::gdb_rsp::GdbResult;
use crate::qmp::QmpResult;

struct FakeQmp {
    pending_events: Vec<Value>,
    replies: VecDeque<(String, QmpResult<Value>)>,
    calls: Vec<(String, Option<Value>)>,
    terminal: bool,
    job_deadlines: Vec<(String, std::time::Instant)>,
    require_stop_before_call: Option<(usize, Rc<Cell<bool>>)>,
}

impl FakeQmp {
    fn new(replies: Vec<(&str, Value)>) -> Self {
        Self {
            replies: replies
                .into_iter()
                .map(|(command, value)| (command.into(), Ok(value)))
                .collect(),
            calls: Vec::new(),
            pending_events: Vec::new(),
            terminal: false,
            job_deadlines: Vec::new(),
            require_stop_before_call: None,
        }
    }

    fn require_stop_before_call(mut self, index: usize, observed: Rc<Cell<bool>>) -> Self {
        self.require_stop_before_call = Some((index, observed));
        self
    }

    fn assert_drained(&self) {
        assert!(
            self.replies.is_empty(),
            "unconsumed QMP replies: {:?}",
            self.replies
                .iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        );
    }
}

impl QmpTransport for FakeQmp {
    fn execute_job_until(
        &mut self,
        command: &str,
        arguments: Option<Value>,
        deadline: std::time::Instant,
    ) -> QmpResult<Value> {
        self.job_deadlines.push((command.into(), deadline));
        self.execute(command, arguments)
    }

    fn drain_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.pending_events)
    }

    fn execute(&mut self, command: &str, arguments: Option<Value>) -> QmpResult<Value> {
        if let Some((index, observed)) = &self.require_stop_before_call {
            assert!(
                self.calls.len() < *index || observed.get(),
                "QMP was queried before the terminal GDB stop was consumed"
            );
        }
        self.calls.push((command.into(), arguments));
        let (expected, response) = self
            .replies
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected QMP command: {command}"));
        assert_eq!(command, expected);
        response
    }

    fn is_terminal(&self) -> bool {
        self.terminal
    }
}

struct FakeGdb {
    replies: VecDeque<(String, GdbResult<String>)>,
    receive_replies: VecDeque<GdbResult<String>>,
    asynchronous: VecDeque<GdbResult<Option<String>>>,
    /// Stop packets the stub sends once the guest continues.
    after_continue: VecDeque<String>,
    calls: Vec<String>,
    terminal: bool,
    stop_observed: Option<Rc<Cell<bool>>>,
}

impl FakeGdb {
    fn empty() -> Self {
        Self {
            replies: VecDeque::new(),
            receive_replies: VecDeque::new(),
            asynchronous: VecDeque::new(),
            after_continue: VecDeque::new(),
            calls: Vec::new(),
            terminal: false,
            stop_observed: None,
        }
    }

    fn with_replies(replies: Vec<(&str, &str)>) -> Self {
        let mut gdb = Self::empty();
        gdb.replies = replies
            .into_iter()
            .map(|(command, response)| (command.into(), Ok(response.into())))
            .collect();
        gdb
    }

    fn mark_stop_observed(mut self, observed: Rc<Cell<bool>>) -> Self {
        self.stop_observed = Some(observed);
        self
    }
}

impl GdbTransport for FakeGdb {
    fn send_with_timeout(&mut self, payload: &str, _budget: Duration) -> GdbResult<String> {
        self.send(payload)
    }
    fn recv_reply_with_timeout(&mut self, _budget: Duration) -> GdbResult<String> {
        self.recv_reply()
    }
    fn recv_nonblocking_with_timeout(&mut self, _budget: Duration) -> GdbResult<Option<String>> {
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        self.calls.push(payload.into());
        let (expected, response) = self
            .replies
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected GDB command: {payload}"));
        assert_eq!(payload, expected);
        response
    }

    fn send_no_reply(&mut self, payload: &str) -> GdbResult<()> {
        self.calls.push(payload.into());
        if payload == "c" {
            let stops = std::mem::take(&mut self.after_continue);
            self.asynchronous
                .extend(stops.into_iter().map(|stop| Ok(Some(stop))));
        }
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        if let Some(observed) = &self.stop_observed {
            observed.set(true);
        }
        self.receive_replies
            .pop_front()
            .unwrap_or_else(|| Ok("S02".into()))
    }

    fn recv_reply(&mut self) -> GdbResult<String> {
        let reply = self
            .receive_replies
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected GDB recv_reply"));
        if reply.as_ref().is_ok_and(|packet| is_stop_packet(packet)) {
            if let Some(observed) = &self.stop_observed {
                observed.set(true);
            }
        }
        reply
    }

    fn recv_nonblocking(&mut self) -> GdbResult<Option<String>> {
        let packet = self.asynchronous.pop_front().unwrap_or(Ok(None));
        if let (Ok(Some(stop)), Some(observed)) = (&packet, &self.stop_observed) {
            if is_stop_packet(stop) {
                observed.set(true);
            }
        }
        packet
    }

    fn is_terminal(&self) -> bool {
        self.terminal
    }
}

fn extension(frame: u64, active: bool, remaining: u64, input: bool) -> Value {
    json!({
        "api":REQUIRED_HOST_API,
        "clock-profile":XemuClockProfile::candidate(0).unwrap(),
        "frame-boundary":frame,
        "frame-step-active":active,
        "frame-step-remaining":remaining,
        "input-engaged":input,
        "pacing-percent":100,
        "pacing-revision":0,
        "virtual-ns":frame * 16_666_666,
        "instructions":frame * 123,
    })
}

fn machine(running: bool) -> Value {
    json!({"running":running, "status":if running {"running"} else {"paused"}})
}

fn state_environment(root: &Path) -> XemuStateEnvironment {
    let hdd = root.join("hdd.qcow2");
    let eeprom = root.join("eeprom.bin");
    if !hdd.exists() {
        std::fs::write(&hdd, b"QFI\xfbstate-test").unwrap();
    }
    if !eeprom.exists() {
        std::fs::write(&eeprom, [0_u8; 256]).unwrap();
    }
    XemuStateEnvironment {
        clock_profile: XemuClockProfile::candidate(0).unwrap(),
        hdd,
        eeprom,
        host_build: XemuHostBuildIdentity {
            upstream: "https://example.invalid/xemu".into(),
            tag: "test".into(),
            commit: "1".repeat(40),
            host_api: REQUIRED_HOST_API as u32,
            patchset_sha256: "2".repeat(64),
            binary_sha256: "3".repeat(64),
        },
    }
}

fn complete_machine_identity() -> XemuMachineIdentity {
    XemuMachineIdentity {
        mcpx_sha256: Some("4".repeat(64)),
        flash_sha256: Some("5".repeat(64)),
        hdd_template_sha256: Some("6".repeat(64)),
        eeprom_initial_sha256: Some("7".repeat(64)),
    }
}

fn state_block_layout(root: &Path) -> Value {
    json!([
        {
            "device":"ide0-hd0", "removable":false,
            "inserted":{
                "ro":false, "drv":"qcow2",
                "file":root.join("hdd.qcow2").display().to_string(),
                "node-name":"#block-state-hdd"
            }
        },
        {
            "device":"ide0-cd1", "removable":true,
            "inserted":{
                "ro":true, "drv":"raw",
                "file":root.join("game.xiso").display().to_string(),
                "node-name":"#block-state-disc"
            }
        }
    ])
}

fn concluded_job(id: &str, operation: &str) -> Value {
    json!([{
        "id":id, "type":format!("snapshot-{operation}"), "status":"concluded",
        "current-progress":1, "total-progress":1
    }])
}

fn failed_job(id: &str, operation: &str, error: &str) -> Value {
    json!([{
        "id":id, "type":format!("snapshot-{operation}"), "status":"concluded",
        "current-progress":0, "total-progress":1, "error":error
    }])
}

fn state_bridge(qmp: FakeQmp, gdb: FakeGdb, root: &Path) -> XemuBridge<FakeQmp, FakeGdb> {
    let environment = state_environment(root);
    let disc = root.join("game.xiso");
    if !disc.exists() {
        std::fs::write(&disc, b"state-test-xiso").unwrap();
    }
    XemuBridge::new(
        qmp,
        gdb,
        GdbBridgeEnv {
            name: Some("xbox-state-test".into()),
            session_token: Some("token".into()),
            launch_id: Some("launch-state-test".into()),
            content: Some(disc),
            build: Some("state-test-build".into()),
        },
        root.into(),
        true,
        complete_machine_identity(),
        environment,
    )
}

fn save_state_container(root: &Path, state_path: &Path) -> Value {
    let mut bridge = state_bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(root)),
            ("snapshot-save", json!({})),
            ("query-jobs", concluded_job("emucap-save-1", "save")),
            ("job-dismiss", json!({})),
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(42, false, 0, false)),
        ]),
        FakeGdb::empty(),
        root,
    );
    let saved =
        result(bridge.handle_request(Request::new(100, "save_state", json!({"path":state_path}))));
    bridge.qmp.assert_drained();
    saved
}

fn load_state_replies(root: &Path, frame: u64) -> Vec<(&'static str, Value)> {
    vec![
        ("query-status", machine(false)),
        ("xemu-emucap-status", extension(0, false, 0, false)),
        ("query-block", state_block_layout(root)),
        ("snapshot-save", json!({})),
        ("query-jobs", concluded_job("emucap-save-1", "save")),
        ("job-dismiss", json!({})),
        ("snapshot-load", json!({})),
        ("query-jobs", concluded_job("emucap-load-2", "load")),
        ("job-dismiss", json!({})),
        ("query-status", machine(false)),
        ("xemu-emucap-set-input", json!({})),
        ("xemu-emucap-status", extension(frame, false, 0, true)),
        ("xemu-emucap-set-input", json!({})),
        ("xemu-emucap-status", extension(frame, false, 0, false)),
        ("query-block", state_block_layout(root)),
        ("xemu-emucap-status", extension(frame, false, 0, false)),
        ("snapshot-delete", json!({})),
        ("query-jobs", concluded_job("emucap-delete-3", "delete")),
        ("job-dismiss", json!({})),
    ]
}

fn bridge(qmp: FakeQmp, gdb: FakeGdb, root: &Path) -> XemuBridge<FakeQmp, FakeGdb> {
    XemuBridge::new(
        qmp,
        gdb,
        GdbBridgeEnv {
            name: Some("xbox-test".into()),
            session_token: Some("token".into()),
            launch_id: Some("launch-test".into()),
            content: None,
            build: Some("build".into()),
        },
        root.into(),
        false,
        XemuMachineIdentity::default(),
        state_environment(root),
    )
}

#[test]
fn change_media_mounts_a_verified_generation_copy() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("replacement.xiso");
    std::fs::write(&source, b"replacement disc bytes").unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-load-disc", json!({})),
        ]),
        FakeGdb::empty(),
        temporary.path(),
    );

    let response = bridge
        .change_media(&json!({"path":source.display().to_string()}))
        .unwrap();

    let mounted = PathBuf::from(response["current"]["path"].as_str().unwrap());
    assert_ne!(mounted, source);
    assert!(mounted.starts_with(temporary.path().join("removable-media")));
    assert_eq!(std::fs::read(&mounted).unwrap(), b"replacement disc bytes");
    assert!(std::fs::metadata(&mounted)
        .unwrap()
        .permissions()
        .readonly());
    assert_eq!(bridge.current_disc.as_deref(), Some(mounted.as_path()));
    assert_eq!(
        bridge.qmp.calls[1].1.as_ref().unwrap()["path"],
        mounted.display().to_string()
    );
    bridge.qmp.assert_drained();
}

fn result(response: Response) -> Value {
    assert!(response.ok, "request failed: {:?}", response.error);
    response.result.unwrap()
}

fn frame_step_gdb(stop: &str) -> FakeGdb {
    let registers = hex::encode([0_u8; 64]);
    let mut gdb = FakeGdb::with_replies(vec![("g", &registers)]);
    gdb.after_continue.push_back(stop.into());
    gdb
}

fn i386_register_packet(eip: u32) -> String {
    let mut registers = [0_u8; 64];
    registers[8 * 4..9 * 4].copy_from_slice(&eip.to_le_bytes());
    hex::encode(registers)
}

#[test]
fn hello_advertises_implemented_state_and_debug_methods() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-status", machine(false)),
            ("query-status", machine(true)),
        ]),
        FakeGdb::with_replies(vec![("g", &hex::encode([0_u8; 64]))]),
        temp.path(),
    );
    let hello = result(bridge.handle_request(Request::new(1, "hello", json!({}))));
    assert_eq!(
        crate::live::control_session::advertised_runtime(&hello)
            .unwrap()
            .as_deref(),
        Some("launch-test")
    );
    let methods = hello["methods"].as_array().unwrap();
    assert!(!methods.iter().any(|method| method == "record_window"));
    assert!(methods.iter().any(|method| method == "step"));
    assert!(methods.iter().any(|method| method == "call_stack"));
    assert!(methods.iter().any(|method| method == "save_state"));
    assert!(methods.iter().any(|method| method == "load_state"));
    assert!(methods.iter().any(|method| method == "probe"));
    assert!(hello["capability_notes"].get("planned_methods").is_none());
    assert_eq!(
        hello["contracts"]["active_exceptions"],
        json!([
            "xemu.state-save.frozen-only",
            "xemu.state-load.frozen-only",
            "xemu.state-load.same-generation-only"
        ])
    );
    assert_eq!(hello["name"], "xbox-test");
    assert!(hello.get("session_token").is_none());
    assert!(hello["host_features"]
        .as_array()
        .unwrap()
        .iter()
        .any(|feature| feature == "controlled_start"));
    assert_eq!(bridge.gdb.calls, ["g", "c"]);
    bridge.qmp.assert_drained();
}

#[test]
fn reconnect_hello_observes_running_machine_without_reapplying_launch_start() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-status", machine(false)),
            ("query-status", machine(true)),
            ("xemu-emucap-status", extension(3, false, 0, false)),
            ("query-status", machine(true)),
        ]),
        FakeGdb::with_replies(vec![("g", &hex::encode([0_u8; 64]))]),
        temp.path(),
    );

    let first = result(bridge.handle_request(Request::new(10, "hello", json!({}))));
    let reconnect = result(bridge.handle_request(Request::new(11, "hello", json!({}))));

    assert_eq!(first["launch_start"]["controlled"], false);
    assert_eq!(reconnect["launch_start"]["controlled"], false);
    assert_eq!(bridge.gdb.calls, ["g", "c"]);
    bridge.qmp.assert_drained();
}

#[test]
fn controlled_hello_proves_frozen_qmp_and_gdb_readiness() {
    let temp = tempfile::tempdir().unwrap();
    let registers = hex::encode([0_u8; 64]);
    let identity = XemuMachineIdentity {
        mcpx_sha256: Some("1".repeat(64)),
        flash_sha256: Some("2".repeat(64)),
        hdd_template_sha256: Some("3".repeat(64)),
        eeprom_initial_sha256: Some("4".repeat(64)),
    };
    let mut controlled = XemuBridge::new(
        FakeQmp::new(vec![
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-status", machine(false)),
        ]),
        FakeGdb::with_replies(vec![("g", &registers)]),
        GdbBridgeEnv::default(),
        temp.path().into(),
        true,
        identity,
        state_environment(temp.path()),
    );
    let hello = result(controlled.handle_request(Request::new(12, "hello", json!({}))));
    assert_eq!(hello["launch_start"]["controlled"], true);
    assert_eq!(hello["launch_start"]["boundary"], "pre_first_instruction");
    assert_eq!(
        hello["launch_start"]["reset_linear_address"],
        0xffff_fff0u64
    );
    assert_eq!(
        hello["machine_inputs"]["hdd"]["template_sha256"],
        "3".repeat(64)
    );
    assert_eq!(controlled.gdb.calls, ["g"]);
    controlled.qmp.assert_drained();
}

#[test]
fn main_memory_cross_boundary_fails_before_touching_a_transport() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(FakeQmp::new(vec![]), FakeGdb::empty(), temp.path());
    let response = bridge.handle_request(Request::new(
        2,
        "read_memory",
        json!({"memory_type":"main", "address":XBOX_RAM_SIZE - 1, "length":2}),
    ));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
    assert!(bridge.qmp.calls.is_empty());
    assert!(bridge.gdb.calls.is_empty());
}

#[test]
fn set_input_maps_buttons_and_triggers_then_returns_native_ownership() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("xemu-emucap-set-input", json!({})),
            ("xemu-emucap-status", extension(0, false, 0, true)),
            ("xemu-emucap-set-input", json!({})),
            ("xemu-emucap-status", extension(0, false, 0, false)),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let engaged = result(bridge.handle_request(Request::new(
        3,
        "set_input",
        json!({"buttons":["a", "up", "lt"]}),
    )));
    assert_eq!(engaged["override_engaged"], true);
    let args = bridge.qmp.calls[0].1.as_ref().unwrap();
    assert_eq!(args["buttons"], (1u16 << 0) | (1u16 << 5));
    assert_eq!(args["ltrigger"], i16::MAX);

    let released =
        result(bridge.handle_request(Request::new(4, "set_input", json!({"buttons":[]}))));
    assert_eq!(released["ownership"], "native");
    assert_eq!(bridge.qmp.calls[2].1.as_ref().unwrap()["engaged"], false);
    bridge.qmp.assert_drained();
}

#[test]
fn detach_releases_only_pending_xbox_input_and_checks_native_ownership() {
    use crate::live::{control_session::EventKind, reconnect::BridgeDirective};
    for (confirmed, released) in [(true, true), (false, true), (true, false)] {
        let temp = tempfile::tempdir().unwrap();
        let mut bridge = bridge(
            FakeQmp::new(vec![
                ("xemu-emucap-set-input", json!({})),
                ("xemu-emucap-status", extension(0, false, 0, confirmed)),
                ("xemu-emucap-set-input", json!({})),
                ("xemu-emucap-status", extension(0, false, 0, !released)),
            ]),
            FakeGdb::empty(),
            temp.path(),
        );
        assert_eq!(
            bridge.input_lifecycle(EventKind::Detach),
            BridgeDirective::Continue
        );
        assert!(bridge.qmp.calls.is_empty());
        let reply = bridge.handle_request(Request::new(
            1,
            "set_input",
            json!({
                "buttons": ["a"], "axes": {"left_x": 42}
            }),
        ));
        assert_eq!(reply.ok, confirmed);
        assert_eq!(
            bridge.input_lifecycle(EventKind::Attach),
            BridgeDirective::Continue
        );
        assert_eq!(bridge.qmp.calls.len(), 2);
        let action = bridge.input_lifecycle(EventKind::Detach);
        let release = bridge.qmp.calls[2].1.as_ref().unwrap();
        assert_eq!(release["engaged"], false);
        assert_eq!(release["buttons"], 0);
        assert_eq!(release["lstick-x"], 0);
        if released {
            assert_eq!(action, BridgeDirective::Continue);
            assert!(bridge.held_input.is_none());
            assert!(!bridge.control_unverified);
            assert_eq!(
                bridge.input_lifecycle(EventKind::Detach),
                BridgeDirective::Continue
            );
        } else {
            assert_eq!(action, BridgeDirective::Terminate);
            assert!(bridge.control_unverified);
            assert!(bridge.backend_terminal());
        }
        bridge.qmp.assert_drained();
    }
}

#[test]
fn set_input_maps_axis_only_state_and_neutral_axis_still_owns_the_controller() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("xemu-emucap-set-input", json!({})),
            ("xemu-emucap-status", extension(0, false, 0, true)),
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, true)),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let engaged = result(bridge.handle_request(Request::new(
        31,
        "set_input",
        json!({
            "buttons":[],
            "axes":{"left_x":-32768, "left_y":32767, "right_x":0, "right_trigger":12345}
        }),
    )));
    assert_eq!(engaged["override_engaged"], true);
    assert_eq!(engaged["axes"]["right_x"], 0);
    let args = bridge.qmp.calls[0].1.as_ref().unwrap();
    assert_eq!(args["lstick-x"], -32768);
    assert_eq!(args["lstick-y"], 32767);
    assert_eq!(args["rstick-x"], 0);
    assert_eq!(args["rtrigger"], 12345);

    let status = result(bridge.handle_request(Request::new(32, "status", json!({}))));
    assert_eq!(status["input_override"]["engaged"], true);
    assert_eq!(status["input_override"]["axes"]["right_x"], 0);
    bridge.qmp.assert_drained();
}

#[test]
fn set_input_rejects_invalid_or_conflicting_axes_before_qmp_mutation() {
    for params in [
        json!({"buttons":[], "axes":{"throttle":1}}),
        json!({"buttons":[], "axes":{"left_trigger":-1}}),
        json!({"buttons":[], "axes":{"left_x":32768}}),
        json!({"buttons":["l"], "axes":{"left_trigger":100}}),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut bridge = bridge(FakeQmp::new(vec![]), FakeGdb::empty(), temp.path());
        let response = bridge.handle_request(Request::new(33, "set_input", params));
        assert!(!response.ok);
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert!(bridge.qmp.calls.is_empty());
    }
}

#[test]
fn save_state_rejects_running_vm_before_snapshot_mutation() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = state_bridge(
        FakeQmp::new(vec![("query-status", machine(true))]),
        FakeGdb::empty(),
        temp.path(),
    );
    let response = bridge.handle_request(Request::new(
        101,
        "save_state",
        json!({"path":temp.path().join("running-state.json")}),
    ));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_state");
    assert_eq!(bridge.qmp.calls.len(), 1);
    bridge.qmp.assert_drained();
}

#[test]
fn save_state_publishes_generation_media_eeprom_and_host_identity() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("xbox-state.json");
    let saved = save_state_container(temp.path(), &path);
    assert_eq!(saved["state"], "frozen");
    assert_eq!(saved["scope"], "same_generation");
    assert_eq!(saved["boundary"], "frozen");
    assert!(saved["vblank"].is_null());
    assert_eq!(saved["frame"], 42);

    let container: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(container["format"], "emucap-xemu-state");
    assert_eq!(container["launch_id"], "launch-state-test");
    assert_eq!(container["host_build"]["commit"], "1".repeat(40));
    assert_eq!(
        container["storage"]["eeprom_hex"].as_str().unwrap().len(),
        512
    );
    assert_eq!(
        container["media"]["path"],
        temp.path().join("game.xiso").display().to_string()
    );
    assert_eq!(container["controller"]["port"], 0);
}

#[test]
fn save_state_accepts_only_an_empty_reserved_destination_in_fresh_output_mode() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("reserved-xbox-state.json");
    std::fs::write(&path, []).unwrap();
    let mut bridge = state_bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
            ("snapshot-save", json!({})),
            ("query-jobs", concluded_job("emucap-save-1", "save")),
            ("job-dismiss", json!({})),
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(42, false, 0, false)),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let saved = result(bridge.handle_request(Request::new(
        101,
        "save_state",
        json!({"path":path,"require_fresh_outputs":true}),
    )));
    assert_eq!(saved["state"], "frozen");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap()["format"],
        "emucap-xemu-state"
    );
    bridge.qmp.assert_drained();

    let protected = temp.path().join("protected.json");
    std::fs::write(&protected, b"caller-data").unwrap();
    let mut rejected = state_bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let response = rejected.handle_request(Request::new(
        102,
        "save_state",
        json!({"path":protected,"require_fresh_outputs":true}),
    ));
    assert!(!response.ok);
    assert_eq!(std::fs::read(&protected).unwrap(), b"caller-data");
    assert!(response
        .error
        .unwrap()
        .message
        .contains("empty reserved file"));
    rejected.qmp.assert_drained();
}

#[test]
fn load_state_restores_eeprom_and_proves_both_transports_while_frozen() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("xbox-state.json");
    save_state_container(temp.path(), &path);
    let container: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let snapshot_tag = container["storage"]["snapshot_tag"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(temp.path().join("eeprom.bin"), [0xaa_u8; 256]).unwrap();
    let registers = hex::encode([0_u8; 64]);
    let mut bridge = state_bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
            ("snapshot-save", json!({})),
            ("query-jobs", concluded_job("emucap-save-1", "save")),
            ("job-dismiss", json!({})),
            ("snapshot-load", json!({})),
            (
                "query-jobs",
                json!([{"id":"emucap-load-2","status":"running"}]),
            ),
            ("query-jobs", concluded_job("emucap-load-2", "load")),
            ("job-dismiss", json!({})),
            ("query-status", machine(false)),
            ("xemu-emucap-set-input", json!({})),
            ("xemu-emucap-status", extension(84, false, 0, true)),
            ("xemu-emucap-set-input", json!({})),
            ("xemu-emucap-status", extension(84, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
            ("xemu-emucap-status", extension(84, false, 0, false)),
            ("snapshot-delete", json!({})),
            ("query-jobs", concluded_job("emucap-delete-3", "delete")),
            ("job-dismiss", json!({})),
        ]),
        FakeGdb::with_replies(vec![("g", &registers)]),
        temp.path(),
    );
    let loaded =
        result(bridge.handle_request(Request::new(102, "load_state", json!({"path":path}))));
    assert_eq!(loaded["state"], "frozen");
    assert_eq!(loaded["backend_round_trip_verified"], true);
    assert_eq!(loaded["control_serviceable"], true);
    assert_eq!(loaded["cleanup"]["rollback_snapshot"], "deleted");
    assert_eq!(
        std::fs::read(temp.path().join("eeprom.bin")).unwrap(),
        [0_u8; 256]
    );
    let target_load = bridge
        .qmp
        .calls
        .iter()
        .find(|(command, _)| command == "snapshot-load")
        .unwrap();
    assert_eq!(target_load.1.as_ref().unwrap()["tag"], snapshot_tag);
    let jobs = &bridge.qmp.job_deadlines;
    assert_eq!(
        jobs.iter()
            .map(|(command, _)| command.as_str())
            .collect::<Vec<_>>(),
        [
            "snapshot-save",
            "query-jobs",
            "snapshot-load",
            "query-jobs",
            "query-jobs",
            "snapshot-delete",
            "query-jobs"
        ]
    );
    for group in [&jobs[0..2], &jobs[2..5], &jobs[5..7]] {
        assert!(group.iter().all(|(_, deadline)| *deadline == group[0].1));
    }
    assert_eq!(bridge.gdb.calls, ["g"]);
    bridge.qmp.assert_drained();
}

#[test]
fn load_state_rejects_foreign_generation_before_snapshot_mutation() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("xbox-state.json");
    save_state_container(temp.path(), &path);
    let mut container: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    container["launch_id"] = json!("launch-foreign");
    std::fs::write(&path, serde_json::to_vec_pretty(&container).unwrap()).unwrap();
    let mut bridge = state_bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let response = bridge.handle_request(Request::new(103, "load_state", json!({"path":path})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_state");
    assert!(bridge
        .qmp
        .calls
        .iter()
        .all(|(command, _)| command != "snapshot-load" && command != "snapshot-save"));
    bridge.qmp.assert_drained();
}

#[test]
fn load_state_rejects_changed_disc_before_snapshot_mutation() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("xbox-state.json");
    save_state_container(temp.path(), &path);
    std::fs::write(temp.path().join("game.xiso"), b"changed-state-test-xiso").unwrap();
    let mut bridge = state_bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let response = bridge.handle_request(Request::new(104, "load_state", json!({"path":path})));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "bad_state");
    assert!(error.message.contains("exact disc"));
    assert!(bridge
        .qmp
        .calls
        .iter()
        .all(|(command, _)| command != "snapshot-load" && command != "snapshot-save"));
    bridge.qmp.assert_drained();
}

#[test]
fn cached_disc_identity_is_invalidated_by_same_generation_file_drift() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("xbox-state.json");
    let mut bridge = state_bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
            ("snapshot-save", json!({})),
            ("query-jobs", concluded_job("emucap-save-1", "save")),
            ("job-dismiss", json!({})),
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(42, false, 0, false)),
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    result(bridge.handle_request(Request::new(106, "save_state", json!({"path":path}))));
    std::fs::write(temp.path().join("game.xiso"), b"same-generation-drift").unwrap();
    let response = bridge.handle_request(Request::new(107, "load_state", json!({"path":path})));
    assert!(!response.ok);
    assert!(response.error.unwrap().message.contains("exact disc"));
    assert!(bridge
        .qmp
        .calls
        .iter()
        .skip(7)
        .all(|(command, _)| command != "snapshot-load" && command != "snapshot-save"));
    bridge.qmp.assert_drained();
}

#[test]
fn failed_load_restores_the_prior_frozen_snapshot_and_keeps_control_serviceable() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("xbox-state.json");
    save_state_container(temp.path(), &path);
    std::fs::write(temp.path().join("eeprom.bin"), [0xaa_u8; 256]).unwrap();
    let registers = hex::encode([0_u8; 64]);
    let mut bridge = state_bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(0, false, 0, false)),
            ("query-block", state_block_layout(temp.path())),
            ("snapshot-save", json!({})),
            ("query-jobs", concluded_job("emucap-save-1", "save")),
            ("job-dismiss", json!({})),
            ("snapshot-load", json!({})),
            (
                "query-jobs",
                failed_job("emucap-load-2", "load", "injected load failure"),
            ),
            ("job-dismiss", json!({})),
            ("snapshot-load", json!({})),
            ("query-jobs", concluded_job("emucap-load-3", "load")),
            ("job-dismiss", json!({})),
            ("xemu-emucap-set-input", json!({})),
            ("xemu-emucap-status", extension(42, false, 0, true)),
            ("xemu-emucap-set-input", json!({})),
            ("xemu-emucap-status", extension(42, false, 0, false)),
            ("query-status", machine(false)),
            ("snapshot-delete", json!({})),
            ("query-jobs", concluded_job("emucap-delete-4", "delete")),
            ("job-dismiss", json!({})),
        ]),
        FakeGdb::with_replies(vec![("g", &registers)]),
        temp.path(),
    );
    let response = bridge.handle_request(Request::new(105, "load_state", json!({"path":path})));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "emulator_error");
    assert!(error.message.contains("prior frozen state was restored"));
    assert_eq!(
        std::fs::read(temp.path().join("eeprom.bin")).unwrap(),
        [0xaa_u8; 256]
    );
    assert!(bridge.state_integrity_error.is_none());
    assert_eq!(bridge.clock_epoch, 1);
    bridge.qmp.assert_drained();
}

#[test]
fn probe_rejects_invalid_bounds_before_loading_state() {
    for params in [
        json!({
            "state":"/tmp/not-consumed.json", "frame":1,
            "memory_type":"main", "address":XBOX_RAM_SIZE - 1, "length":2
        }),
        json!({
            "state":"/tmp/not-consumed.json",
            "frame":crate::live::temporal::MAX_SYNC_ADVANCE_COUNT + 1,
            "memory_type":"main", "address":0, "length":1
        }),
        json!({
            "state":"/tmp/not-consumed.json", "frame":0,
            "memory_type":"main", "address":0, "length":0
        }),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut bridge = state_bridge(FakeQmp::new(vec![]), FakeGdb::empty(), temp.path());
        let response = bridge.handle_request(Request::new(108, "probe", params));
        assert!(!response.ok);
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert!(bridge.qmp.calls.is_empty());
        assert!(bridge.gdb.calls.is_empty());
    }
}

#[test]
fn probe_loads_advances_reads_and_returns_one_frozen_transaction() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("xbox-state.json");
    save_state_container(temp.path(), &path);
    let mut qmp = load_state_replies(temp.path(), 84);
    qmp.extend([
        ("query-status", machine(false)),
        ("xemu-emucap-status", extension(84, false, 0, false)),
        ("xemu-emucap-status", extension(84, false, 0, false)),
        ("xemu-emucap-arm-frame-step", json!({})),
        ("xemu-emucap-status", extension(87, false, 0, false)),
        ("query-status", machine(false)),
        ("query-status", machine(false)),
    ]);
    let registers = i386_register_packet(0x8001_0000);
    let mut gdb = FakeGdb::with_replies(vec![
        ("g", &registers),
        ("g", &registers),
        ("Qqemu.PhyMemMode:1", "OK"),
        ("m1000,4", "deadbeef"),
        ("Qqemu.PhyMemMode:0", "OK"),
    ]);
    gdb.after_continue.push_back("S02".into());
    let mut bridge = state_bridge(FakeQmp::new(qmp), gdb, temp.path());

    let probed = result(bridge.handle_request(Request::new(
        109,
        "probe",
        json!({
            "state":path, "frame":3,
            "memory_type":"main", "address":"0x1000", "length":4
        }),
    )));

    assert_eq!(probed["status"], "completed");
    assert_eq!(probed["state"], "frozen");
    assert_eq!(probed["requested_frames"], 3);
    assert_eq!(probed["completed_frames"], 3);
    assert_eq!(probed["start_frame"], 84);
    assert_eq!(probed["end_frame"], 87);
    assert_eq!(probed["hex"], "deadbeef");
    assert_eq!(probed["input_override"]["ownership"], "native");
    assert_eq!(probed["base_state"]["launch_id"], "launch-state-test");
    assert_eq!(probed["base_state"]["sha256"].as_str().unwrap().len(), 64);
    bridge.qmp.assert_drained();
}

#[test]
fn probe_breakpoint_stop_preempts_target_and_reads_the_interrupted_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("xbox-state.json");
    save_state_container(temp.path(), &path);
    let mut qmp = load_state_replies(temp.path(), 84);
    qmp.extend([
        ("query-status", machine(false)),
        ("xemu-emucap-status", extension(84, false, 0, false)),
        ("xemu-emucap-status", extension(84, false, 0, false)),
        ("xemu-emucap-arm-frame-step", json!({})),
        ("xemu-emucap-status", extension(85, true, 2, false)),
        ("query-status", machine(false)),
        ("xemu-emucap-cancel-frame-step", json!({})),
        ("query-status", machine(false)),
    ]);
    let registers = i386_register_packet(0x8001_0000);
    let mut gdb = FakeGdb::with_replies(vec![
        ("g", &registers),
        ("g", &registers),
        ("Qqemu.PhyMemMode:1", "OK"),
        ("m1000,4", "01020304"),
        ("Qqemu.PhyMemMode:0", "OK"),
    ]);
    gdb.after_continue.push_back("T05watch:80001000;".into());
    let mut bridge = state_bridge(FakeQmp::new(qmp), gdb, temp.path());

    let probed = result(bridge.handle_request(Request::new(
        110,
        "probe",
        json!({
            "state":path, "frame":3,
            "memory_type":"main", "address":"0x1000", "length":4
        }),
    )));

    assert_eq!(probed["status"], "interrupted");
    assert_eq!(probed["completed_frames"], 1);
    assert_eq!(probed["end_frame"], 85);
    assert_eq!(probed["hex"], "01020304");
    assert_eq!(bridge.events.len(), 1);
    assert_eq!(bridge.events[0]["watch_address"], 0x8000_1000u64);
    bridge.qmp.assert_drained();
}

#[test]
fn frame_step_completes_only_at_exact_frozen_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(100, false, 0, false)),
            ("xemu-emucap-status", extension(100, false, 0, false)),
            ("xemu-emucap-arm-frame-step", json!({})),
            ("xemu-emucap-status", extension(103, false, 0, false)),
            ("query-status", machine(false)),
        ]),
        frame_step_gdb("S02"),
        temp.path(),
    );
    let completed =
        result(bridge.handle_request(Request::new(5, "step", json!({"unit":"frames", "count":3}))));
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["count"], 3);
    assert_eq!(completed["state"], "frozen");
    assert_eq!(bridge.qmp.calls[3].1.as_ref().unwrap()["count"], json!(3));
    assert!(bridge.gdb.calls.iter().any(|command| command == "c"));
    bridge.qmp.assert_drained();
}

#[test]
fn debugger_stop_preempts_frame_completion_and_cancels_remaining_work() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(200, false, 0, false)),
            ("xemu-emucap-status", extension(200, false, 0, false)),
            ("xemu-emucap-arm-frame-step", json!({})),
            ("xemu-emucap-status", extension(201, true, 2, false)),
            ("query-status", json!({"running":false, "status":"debug"})),
            ("xemu-emucap-cancel-frame-step", json!({})),
        ]),
        frame_step_gdb("S05"),
        temp.path(),
    );
    let interrupted =
        result(bridge.handle_request(Request::new(6, "step", json!({"unit":"frames", "count":3}))));
    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(interrupted["count"], 1);
    assert_eq!(bridge.events.len(), 1);
    bridge.qmp.assert_drained();
}

#[test]
fn immediate_watchpoint_stop_is_consumed_before_the_next_qmp_poll() {
    let temp = tempfile::tempdir().unwrap();
    let stop_observed = Rc::new(Cell::new(false));
    let qmp = FakeQmp::new(vec![
        ("query-status", machine(false)),
        ("xemu-emucap-status", extension(300, false, 0, false)),
        ("xemu-emucap-status", extension(300, false, 0, false)),
        ("xemu-emucap-arm-frame-step", json!({})),
        ("xemu-emucap-status", extension(300, true, 3, false)),
        ("query-status", json!({"running":false, "status":"debug"})),
        ("xemu-emucap-cancel-frame-step", json!({})),
    ])
    .require_stop_before_call(4, Rc::clone(&stop_observed));
    let mut bridge = bridge(
        qmp,
        frame_step_gdb("T05watch:80001000;thread:01;").mark_stop_observed(stop_observed),
        temp.path(),
    );

    let interrupted = result(bridge.handle_request(Request::new(
        61,
        "step",
        json!({"unit":"frames", "count":3}),
    )));

    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(interrupted["count"], 0);
    assert_eq!(bridge.events[0]["watch_address"], 0x8000_1000u64);
    bridge.qmp.assert_drained();
}

#[test]
fn watchpoint_preempts_instruction_step_without_a_followup_gdb_command() {
    let temp = tempfile::tempdir().unwrap();
    let registers = i386_register_packet(0x1000);
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(300, false, 0, false)),
        ]),
        FakeGdb::with_replies(vec![
            ("g", &registers),
            ("s", "T05thread:01;watch:80002000;"),
        ]),
        temp.path(),
    );

    let interrupted = result(bridge.handle_request(Request::new(
        65,
        "step",
        json!({"unit":"instructions", "count":5}),
    )));

    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(interrupted["count"], 1);
    assert_eq!(interrupted["requested"], 5);
    assert_eq!(bridge.events[0]["watch_address"], 0x8000_2000u64);
    assert_eq!(bridge.gdb.calls, ["g", "s"]);
    bridge.qmp.assert_drained();
}

#[test]
fn exec_breakpoint_preempts_instruction_loop_at_the_resulting_pc() {
    let temp = tempfile::tempdir().unwrap();
    let before = i386_register_packet(0x1000);
    let hit = i386_register_packet(0x1234);
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(300, false, 0, false)),
            ("xemu-emucap-status", extension(300, false, 0, false)),
        ]),
        FakeGdb::with_replies(vec![("g", &before), ("s", "T05thread:01;"), ("g", &hit)]),
        temp.path(),
    );
    bridge.breakpoints.insert(
        1,
        XemuBreakpoint {
            kind: "exec".into(),
            memory_type: "cpu".into(),
            start: 0x1234,
            end: 0x1234,
            absolute: 0x1234,
            length: 1,
            ztype: 0,
        },
    );

    let interrupted = result(bridge.handle_request(Request::new(
        66,
        "step",
        json!({"unit":"instructions", "count":5}),
    )));

    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(interrupted["count"], 1);
    assert_eq!(bridge.events[0]["breakpoint_id"], 1);
    assert_eq!(bridge.events[0]["pc"], 0x1234);
    assert_eq!(
        bridge.events[0]["processor_observation"],
        interrupted["processor_observation"]
    );
    assert_eq!(
        interrupted["processor_observation"]["clock"]["value"],
        36900
    );
    assert_eq!(bridge.gdb.calls, ["g", "s", "g"]);
    bridge.qmp.assert_drained();
}

#[test]
fn screenshot_accepts_only_the_request_bound_managed_png() {
    let temp = tempfile::tempdir().unwrap();
    let filename = "emucap-00000000000000000001.png";
    let file = std::fs::File::create(temp.path().join(filename)).unwrap();
    let mut encoder = png::Encoder::new(file, 2, 1);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[255, 0, 0, 0, 255, 0]).unwrap();
    writer.finish().unwrap();

    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("xemu-emucap-request-screenshot", json!({})),
            (
                "xemu-emucap-screenshot-status",
                json!({"request-id":1, "state":"completed", "filename":filename}),
            ),
            ("xemu-emucap-status", extension(77, false, 0, false)),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let screenshot = result(bridge.handle_request(Request::new(7, "screenshot", json!({}))));
    assert_eq!(screenshot["width"], 2);
    assert_eq!(screenshot["height"], 1);
    assert_eq!(screenshot["frame"], 77);
    assert!(!temp.path().join(filename).exists());
    bridge.qmp.assert_drained();
}

#[test]
fn i386_register_packet_is_exposed_with_named_fields() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    for value in 0u32..16 {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            ("xemu-emucap-status", extension(3, false, 0, false)),
        ]),
        FakeGdb::with_replies(vec![("g", &hex::encode(bytes))]),
        temp.path(),
    );
    let state = result(bridge.handle_request(Request::new(8, "get_state", json!({}))));
    assert_eq!(state["state"]["cpu.eax"], 0);
    assert_eq!(state["state"]["cpu.eip"], 8);
    assert_eq!(state["processor_observation"]["clock"]["value"], 369);
    assert_eq!(
        state["processor_observation"]["cs"],
        state["state"]["cpu.cs"]
    );
}

#[test]
fn frozen_instruction_count_rejects_missing_or_negative_native_counters() {
    for (field, invalid) in [("instructions", Value::Null), ("virtual-ns", json!(-1))] {
        let temp = tempfile::tempdir().unwrap();
        let mut native = extension(0, false, 0, false);
        native[field] = invalid;
        let registers = i386_register_packet(0x700);
        let mut bridge = bridge(
            FakeQmp::new(vec![
                ("query-status", machine(false)),
                ("xemu-emucap-status", native),
            ]),
            FakeGdb::with_replies(vec![("g", &registers)]),
            temp.path(),
        );
        let response = bridge.handle_request(Request::new(8, "get_state", json!({})));
        assert!(!response.ok);
        assert!(response.error.unwrap().message.contains(field));
        bridge.qmp.assert_drained();
    }
}

#[test]
fn disassemble_decodes_target_i386_bytes_without_host_monitor_support() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = vec![0x90, 0xc3];
    bytes.resize(30, 0);
    let mut bridge = bridge(
        FakeQmp::new(vec![("query-status", machine(false))]),
        FakeGdb::with_replies(vec![
            ("Qqemu.PhyMemMode:1", "OK"),
            ("m0,1e", &hex::encode(bytes)),
            ("Qqemu.PhyMemMode:0", "OK"),
        ]),
        temp.path(),
    );
    let value = result(bridge.handle_request(Request::new(
        9,
        "disassemble",
        json!({"memory_type":"main", "address":0, "count":2}),
    )));
    assert_eq!(value["instructions"][0]["text"], "nop");
    assert_eq!(value["instructions"][1]["text"], "ret");
    assert_eq!(value["instructions"][0]["bytes"], "90");
    assert_eq!(
        bridge.gdb.calls,
        ["Qqemu.PhyMemMode:1", "m0,1e", "Qqemu.PhyMemMode:0"]
    );
}

#[test]
fn main_memory_reads_physical_ram_and_restores_virtual_mode() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![("query-status", machine(false))]),
        FakeGdb::with_replies(vec![
            ("Qqemu.PhyMemMode:1", "OK"),
            ("m20,4", "deadbeef"),
            ("Qqemu.PhyMemMode:0", "OK"),
        ]),
        temp.path(),
    );

    let value = result(bridge.handle_request(Request::new(
        63,
        "read_memory",
        json!({"memory_type":"main", "address":0x20, "length":4}),
    )));

    assert_eq!(value["hex"], "deadbeef");
    assert_eq!(value["address"], 0x20);
    assert_eq!(
        bridge.gdb.calls,
        ["Qqemu.PhyMemMode:1", "m20,4", "Qqemu.PhyMemMode:0"]
    );
}

#[test]
fn failed_main_memory_read_still_restores_virtual_mode() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![("query-status", machine(false))]),
        FakeGdb::with_replies(vec![
            ("Qqemu.PhyMemMode:1", "OK"),
            ("m0,4", "E14"),
            ("Qqemu.PhyMemMode:0", "OK"),
        ]),
        temp.path(),
    );

    let response = bridge.handle_request(Request::new(
        64,
        "read_memory",
        json!({"memory_type":"main", "address":0, "length":4}),
    ));

    assert!(!response.ok);
    assert_eq!(
        bridge.gdb.calls,
        ["Qqemu.PhyMemMode:1", "m0,4", "Qqemu.PhyMemMode:0"]
    );
}

#[test]
fn disassemble_defaults_to_the_cpu_virtual_address_view() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = vec![0x90, 0xc3];
    bytes.resize(30, 0);
    let mut bridge = bridge(
        FakeQmp::new(vec![("query-status", machine(false))]),
        FakeGdb::with_replies(vec![("m10e3a4,1e", &hex::encode(bytes))]),
        temp.path(),
    );

    let value = result(bridge.handle_request(Request::new(
        62,
        "disassemble",
        json!({"address":0x10e3a4, "count":2}),
    )));

    assert_eq!(value["memory_type"], "cpu");
    assert_eq!(value["instructions"][0]["addr"], 0x10e3a4u64);
    assert_eq!(value["instructions"][0]["text"], "nop");
}

#[test]
fn disassemble_caps_lookahead_at_the_cpu_address_space_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = vec![0x90, 0xc3];
    bytes.resize(16, 0);
    let mut bridge = bridge(
        FakeQmp::new(vec![("query-status", machine(false))]),
        FakeGdb::with_replies(vec![("mfffffff0,10", &hex::encode(bytes))]),
        temp.path(),
    );

    let value = result(bridge.handle_request(Request::new(
        65,
        "disassemble",
        json!({"address":0xfffffff0u64, "count":2}),
    )));

    assert_eq!(value["instructions"][0]["addr"], 0xfffffff0u64);
    assert_eq!(value["instructions"][0]["text"], "nop");
    assert_eq!(value["instructions"][1]["text"], "ret");
    assert_eq!(bridge.gdb.calls, ["mfffffff0,10"]);
}

#[test]
fn debug_runstate_queries_one_gdb_stop_and_does_not_duplicate_it() {
    let temp = tempfile::tempdir().unwrap();
    let mut registers = Vec::new();
    for value in 0u32..16 {
        registers.extend_from_slice(&value.to_le_bytes());
    }
    let mut gdb = FakeGdb::with_replies(vec![("g", &hex::encode(registers))]);
    gdb.asynchronous
        .extend([Ok(None), Ok(Some("T05thread:01;".into())), Ok(None)]);
    let mut bridge = bridge(
        FakeQmp::new(vec![
            (
                "xemu-emucap-pacing",
                json!({"transaction-version":1,"previous-percent":100,"previous-revision":1,"start-frame-boundary":5,"percent":100,"revision":1,"frame-boundary":5,"clock-profile":XemuClockProfile::candidate(0).unwrap()}),
            ),
            (
                "xemu-emucap-pacing",
                json!({"transaction-version":1,"previous-percent":100,"previous-revision":1,"start-frame-boundary":5,"percent":50,"revision":2,"frame-boundary":5,"clock-profile":XemuClockProfile::candidate(0).unwrap()}),
            ),
            ("query-status", machine(false)),
            ("query-status", json!({"running":false, "status":"debug"})),
            ("query-status", json!({"running":false, "status":"debug"})),
        ]),
        gdb,
        temp.path(),
    );
    let changed = bridge
        .execution_speed(&json!({"mode":"limited","percent":50}))
        .unwrap();
    assert_eq!(changed["state"], "frozen");
    let first = result(bridge.handle_request(Request::new(10, "poll_events", json!({}))));
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    assert_eq!(first["events"][0]["signal"], "05");

    let second = result(bridge.handle_request(Request::new(11, "poll_events", json!({}))));
    assert!(second["events"].as_array().unwrap().is_empty());
    assert_eq!(bridge.gdb.calls, ["g"]);
}

#[test]
fn frame_step_at_the_host_budget_stops_and_reports_the_reached_frames() {
    let temp = tempfile::tempdir().unwrap();
    let mut gdb = FakeGdb::empty();
    gdb.asynchronous.push_back(Ok(None));
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("xemu-emucap-status", extension(401, true, 59, false)),
            ("query-status", machine(false)),
            ("xemu-emucap-cancel-frame-step", json!({})),
        ]),
        gdb,
        temp.path(),
    );
    let expired = crate::live::temporal::OperationDeadline::after(Duration::ZERO);
    let interrupted = bridge.wait_frame_step(60, 400, expired).unwrap();
    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(interrupted["reason"], "host_deadline");
    assert_eq!(interrupted["completed"], 1);
    assert_eq!(interrupted["state"], "frozen");
    bridge.qmp.assert_drained();
}

#[test]
fn execution_speed_applies_and_reads_back_the_native_policy() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            (
                "xemu-emucap-pacing",
                json!({"transaction-version":1,"previous-percent":100,"previous-revision":0,"start-frame-boundary":5,"percent":100,"revision":0, "frame-boundary":5, "clock-profile":XemuClockProfile::candidate(0).unwrap()}),
            ),
            (
                "xemu-emucap-pacing",
                json!({"transaction-version":1,"previous-percent":100,"previous-revision":0,"start-frame-boundary":5,"percent":50,"revision":1, "frame-boundary":5, "clock-profile":XemuClockProfile::candidate(0).unwrap()}),
            ),
            ("query-status", machine(true)),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let changed = result(bridge.handle_request(Request::new(
        120,
        "execution_speed",
        json!({"mode":"limited", "percent":50}),
    )));
    assert_eq!(changed["status"], "completed");
    assert_eq!(changed["state"], "running");
    assert_eq!(changed["previous"]["percent"], 100);
    assert_eq!(changed["execution_speed"]["mode"], "limited");
    assert_eq!(changed["execution_speed"]["percent"], 50);
    assert_eq!(
        bridge.qmp.calls[1].1.as_ref().unwrap(),
        &json!({"percent": 50})
    );
    bridge.qmp.assert_drained();
}

#[test]
fn memory_batch_reads_at_one_frozen_native_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = bridge(
        FakeQmp::new(vec![
            ("query-status", machine(false)),
            (
                "xemu-emucap-read-memory-batch",
                json!({"frame-boundary":7, "virtual-ns":116_666_662u64, "reads":["deadbeef", "00"]}),
            ),
            ("query-status", machine(true)),
        ]),
        FakeGdb::empty(),
        temp.path(),
    );
    let batch = result(bridge.handle_request(Request::new(
        121,
        "read_memory_batch",
        json!({"ranges":[
            {"memory_type":"main", "address":0x1000, "length":4},
            {"memory_type":"main", "address":0x20, "length":1},
        ]}),
    )));
    assert_eq!(batch["reads"][0]["hex"], "deadbeef");
    assert_eq!(batch["reads"][1]["address"], 0x20);
    assert_eq!(batch["boundary"]["stop_epoch"], "f7#s0");
    assert_eq!(batch["total_bytes"], 5);
    assert_eq!(
        bridge.qmp.calls[1].1.as_ref().unwrap()["ranges"][0],
        json!({"address":0x1000, "length":4})
    );

    let running = bridge.handle_request(Request::new(
        122,
        "read_memory_batch",
        json!({"ranges":[{"memory_type":"main", "address":0, "length":4}]}),
    ));
    assert!(!running.ok);
    bridge.qmp.assert_drained();
}

#[test]
fn pacing_mutation_failure_closes_control_without_stale_rollback() {
    for failure_at in 1..=2 {
        let temp = tempfile::tempdir().unwrap();
        let mut qmp = FakeQmp::new(vec![
            (
                "xemu-emucap-pacing",
                json!({"transaction-version":1,"previous-percent":100,"previous-revision":0,"start-frame-boundary":5,"percent":100,"revision":0,"frame-boundary":5, "clock-profile":XemuClockProfile::candidate(0).unwrap()}),
            ),
            (
                "xemu-emucap-pacing",
                json!({"transaction-version":1,"previous-percent":100,"previous-revision":0,"start-frame-boundary":5,"percent":50,"revision":1,"frame-boundary":5, "clock-profile":XemuClockProfile::candidate(0).unwrap()}),
            ),
            ("query-status", machine(false)),
        ]);
        qmp.replies.truncate(failure_at + 1);
        qmp.replies[failure_at].1 = Err(QmpError::Io(std::io::Error::other("injected failure")));
        let mut bridge = bridge(qmp, FakeGdb::empty(), temp.path());
        let response = bridge.handle_request(Request::new(
            130,
            "execution_speed",
            json!({"mode":"limited","percent":50}),
        ));
        assert!(!response.ok);
        assert!(response
            .error
            .unwrap()
            .message
            .contains("pre-command observation"));
        assert!(bridge.backend_terminal());
        assert!(
            !bridge
                .handle_request(Request::new(131, "resume", json!({})))
                .ok
        );
        bridge.qmp.assert_drained();
    }
}

#[test]
fn batch_rejects_malformed_native_payload_without_partial_publication() {
    let cases = [
        json!({"frame-boundary":7,"virtual-ns":10,"reads":["aa","zzzz"]}),
        json!({"frame-boundary":7,"virtual-ns":10,"reads":["aa","bbb"]}),
        json!({"frame-boundary":7,"virtual-ns":10,"reads":["aa","bb"]}),
        json!({"frame-boundary":7,"virtual-ns":10,"reads":["aa"]}),
        json!({"frame-boundary":7,"virtual-ns":10,"reads":["aa","bbbb","cc"]}),
        json!({"frame-boundary":7,"virtual-ns":10,"reads":["bbbb","aa"]}),
        json!({"frame-boundary":7,"virtual-ns":10,"reads":["aa",null]}),
        json!({"virtual-ns":10,"reads":["aa","bbbb"]}),
        json!({"frame-boundary":7,"virtual-ns":-1,"reads":["aa","bbbb"]}),
    ];
    for bad in cases {
        let temp = tempfile::tempdir().unwrap();
        let mut bridge = bridge(
            FakeQmp::new(vec![
                ("query-status", machine(false)),
                ("xemu-emucap-read-memory-batch", bad.clone()),
                ("query-status", machine(false)),
                (
                    "xemu-emucap-read-memory-batch",
                    json!({"frame-boundary":7,"virtual-ns":10,"reads":["cc","ddee"]}),
                ),
            ]),
            FakeGdb::empty(),
            temp.path(),
        );
        let ranges = json!({"ranges":[
            {"memory_type":"main","address":0,"length":1},
            {"memory_type":"main","address":16,"length":2}
        ]});
        let rejected =
            bridge.handle_request(Request::new(132, "read_memory_batch", ranges.clone()));
        assert!(!rejected.ok, "accepted {bad}");
        assert!(rejected.result.is_none(), "partial publication for {bad}");
        // A fully consumed, correlated QMP reply does not leave a pending wire response.
        let next = result(bridge.handle_request(Request::new(133, "read_memory_batch", ranges)));
        assert_eq!(next["reads"][0]["hex"], "cc");
        assert_eq!(next["reads"][1]["hex"], "ddee");
        bridge.qmp.assert_drained();
    }
}

#[test]
fn deadline_race_consumes_breakpoint_stop_before_qmp_and_preserves_its_reason() {
    let temp = tempfile::tempdir().unwrap();
    let observed = Rc::new(Cell::new(false));
    let mut gdb = FakeGdb::empty().mark_stop_observed(Rc::clone(&observed));
    gdb.receive_replies
        .push_back(Ok("T05watch:80001000;".into()));
    let qmp = FakeQmp::new(vec![
        ("xemu-emucap-status", extension(401, true, 59, false)),
        ("query-status", json!({"running":false,"status":"debug"})),
        ("xemu-emucap-cancel-frame-step", json!({})),
    ])
    .require_stop_before_call(0, observed);
    let mut bridge = bridge(qmp, gdb, temp.path());
    let expired = crate::live::temporal::OperationDeadline::after(Duration::ZERO);
    let reply = bridge.wait_frame_step(60, 400, expired).unwrap();
    assert_eq!(reply["reason"], "debugger_stop");
    assert_eq!(bridge.events[0]["watch_address"], 0x80001000u64);
    bridge.qmp.assert_drained();
}

#[test]
fn clock_profile_admission_binds_every_candidate_to_its_generation() {
    for shift in 0..=3 {
        let temp = tempfile::tempdir().unwrap();
        let profile = XemuClockProfile::candidate(shift).unwrap();
        let mut reply = extension(0, false, 0, false);
        reply["clock-profile"] = serde_json::to_value(&profile).unwrap();
        let mut bridge = bridge(
            FakeQmp::new(vec![("xemu-emucap-status", reply)]),
            FakeGdb::empty(),
            temp.path(),
        );
        bridge.state_environment.clock_profile = profile;
        bridge.extension_status().unwrap();
        assert!(!bridge.control_unverified);
        bridge.qmp.assert_drained();
    }
    for value in ["", "-1", "4", "auto", "1.5", "256"] {
        assert!(qualification_shift(Some(value)).is_err());
    }
    assert_eq!(qualification_shift(None).unwrap(), 3);
}

#[test]
fn incompatible_clock_profiles_stop_control_before_state_mutation() {
    let mut variants = vec![Value::Null, json!({})];
    let valid = serde_json::to_value(XemuClockProfile::candidate(0).unwrap()).unwrap();
    let mut missing_rtc = valid.clone();
    missing_rtc.as_object_mut().unwrap().remove("rtc-clock");
    variants.push(missing_rtc);
    for (field, value) in [
        ("scheduler", json!("adaptive-icount")),
        ("instruction-ns", json!(2)),
        ("multi-thread", json!(true)),
        ("sleep", json!(true)),
        ("align", json!(true)),
        ("devices", json!("host-clock")),
        ("rtc-clock", json!("host")),
        ("rtc-clock", Value::Null),
        ("instruction-ns", json!("1")),
    ] {
        let mut changed = valid.clone();
        changed[field] = value;
        variants.push(changed);
    }
    for operation in ["save_state", "load_state"] {
        for profile in &variants {
            let temp = tempfile::tempdir().unwrap();
            let mut reply = extension(0, false, 0, false);
            reply["clock-profile"] = profile.clone();
            if profile.is_null() {
                reply.as_object_mut().unwrap().remove("clock-profile");
            }
            let mut bridge = bridge(
                FakeQmp::new(vec![
                    ("query-status", machine(false)),
                    ("xemu-emucap-status", reply),
                ]),
                FakeGdb::empty(),
                temp.path(),
            );
            let response = bridge.handle_request(Request::new(
                900,
                operation,
                json!({"path":temp.path().join("unread-state.json")}),
            ));
            assert!(response.error.is_some());
            assert!(bridge.control_unverified);
            assert_eq!(bridge.qmp.calls.len(), 2);
            bridge.qmp.assert_drained();
        }
    }
}

#[test]
fn speed_profile_drift_is_rejected_before_set_or_after_unverified_mutation() {
    for drift_after_set in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let reply = |shift, percent| {
            json!({"transaction-version":1,"previous-percent":100,"previous-revision":0,"start-frame-boundary":0,"percent":percent,"revision":0,"frame-boundary":0,
            "clock-profile":XemuClockProfile::candidate(shift).unwrap()})
        };
        let replies = if drift_after_set {
            vec![
                ("xemu-emucap-pacing", reply(0, 100)),
                ("xemu-emucap-pacing", reply(1, 50)),
            ]
        } else {
            vec![("xemu-emucap-pacing", reply(1, 100))]
        };
        let mut bridge = bridge(FakeQmp::new(replies), FakeGdb::empty(), temp.path());
        let response = bridge.handle_request(Request::new(
            901,
            "execution_speed",
            json!({"mode":"limited","percent":50}),
        ));
        assert!(response.error.is_some());
        assert!(bridge.control_unverified);
        assert!(bridge.qmp.calls[0].1.is_none());
        if drift_after_set {
            assert_eq!(bridge.qmp.calls[1].1, Some(json!({"percent":50})));
        }
        bridge.qmp.assert_drained();
    }
}

#[test]
fn pacing_confirmation_rejects_native_noop_clamp_and_override() {
    for percent in [100, 25, 0, 1001, 50] {
        let temp = tempfile::tempdir().unwrap();
        let reply = |percent, revision| {
            json!({"transaction-version":1,"previous-percent":100,"previous-revision":if percent == 100 {revision} else {revision-1},"start-frame-boundary":5,"percent":percent,"revision":revision,
            "frame-boundary":5,"clock-profile":XemuClockProfile::candidate(0).unwrap()})
        };
        let mut replies = vec![
            ("xemu-emucap-pacing", reply(100, 1)),
            ("xemu-emucap-pacing", reply(percent, 2)),
        ];
        if percent <= 1000 {
            replies.push(("query-status", machine(false)));
        }
        let qmp = FakeQmp::new(replies);
        let mut bridge = bridge(qmp, FakeGdb::empty(), temp.path());
        let response = bridge.handle_request(Request::new(
            901,
            "execution_speed",
            json!({"mode":"limited","percent":50}),
        ));
        assert_eq!(response.ok, percent == 50, "{percent}");
        assert_eq!(bridge.backend_terminal(), percent != 50, "{percent}");
        assert_eq!(bridge.qmp.calls[1].1, Some(json!({"percent":50})));
        if percent != 50 {
            assert!(response.result.is_none());
            let calls = bridge.qmp.calls.len();
            assert!(
                !bridge
                    .handle_request(Request::new(902, "resume", json!({})))
                    .ok
            );
            assert_eq!(bridge.qmp.calls.len(), calls);
        }
        bridge.qmp.assert_drained();
    }
}

#[test]
fn pacing_rejects_unverified_qmp_execution_state() {
    for status in [
        json!({}),
        json!({"running":null,"status":"debug"}),
        json!({"running":"false","status":"debug"}),
        json!({"running":false}),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let policy = |percent| {
            json!({"transaction-version":1,"previous-percent":100,"previous-revision":if percent == 100 {1} else {0},"start-frame-boundary":5,"percent":percent,"revision":1,
            "frame-boundary":5,"clock-profile":XemuClockProfile::candidate(0).unwrap()})
        };
        let qmp = FakeQmp::new(vec![
            ("xemu-emucap-pacing", policy(100)),
            ("xemu-emucap-pacing", policy(50)),
            ("query-status", status),
        ]);
        let mut host = bridge(qmp, FakeGdb::empty(), temp.path());
        let response = host.handle_request(Request::new(
            1,
            "execution_speed",
            json!({"mode":"limited","percent":50}),
        ));
        assert!(!response.ok && response.result.is_none());
        assert!(host.backend_terminal());
        let calls = host.qmp.calls.len();
        assert!(!host.handle_request(Request::new(2, "resume", json!({}))).ok);
        assert_eq!(host.qmp.calls.len(), calls);
        host.qmp.assert_drained();
    }
}

fn transaction_policy(percent: u64, previous: u64, revision: u64) -> Value {
    json!({"transaction-version":1,"percent":percent,
        "previous-percent":previous,"previous-revision":revision,
        "revision":revision.wrapping_add(u64::from(percent != previous)),
        "start-frame-boundary":5,"frame-boundary":5,
        "clock-profile":XemuClockProfile::candidate(0).unwrap()})
}

#[test]
fn pacing_previous_belongs_to_native_transaction() {
    let temp = tempfile::tempdir().unwrap();
    let qmp = FakeQmp::new(vec![
        ("xemu-emucap-pacing", transaction_policy(100, 100, 1)),
        ("xemu-emucap-pacing", transaction_policy(50, 250, 9)),
        ("query-status", machine(false)),
    ]);
    let mut host = bridge(qmp, FakeGdb::empty(), temp.path());
    let changed = result(host.handle_request(Request::new(
        1,
        "execution_speed",
        json!({"mode":"limited","percent":50}),
    )));
    assert_eq!(changed["previous"]["percent"], 250);
    assert_eq!(changed["previous"]["policy_revision"], "9");
    assert_eq!(changed["execution_speed"]["policy_revision"], "10");
    host.qmp.assert_drained();
}

#[test]
fn pacing_feature_version_is_admitted_before_mutation() {
    for version in [Value::Null, json!(0), json!(2), json!("1")] {
        let temp = tempfile::tempdir().unwrap();
        let mut probe = transaction_policy(100, 100, 0);
        probe["transaction-version"] = version;
        let mut host = bridge(
            FakeQmp::new(vec![("xemu-emucap-pacing", probe)]),
            FakeGdb::empty(),
            temp.path(),
        );
        assert!(
            !host
                .handle_request(Request::new(
                    1,
                    "execution_speed",
                    json!({"mode":"limited","percent":50})
                ))
                .ok
        );
        assert!(!host.backend_terminal());
        assert_eq!(host.qmp.calls.len(), 1);
        assert!(host.qmp.calls[0].1.is_none());
        host.qmp.assert_drained();
    }
}

#[test]
fn pacing_malformed_transaction_retires_control() {
    for (key, value) in [
        ("transaction-version", json!(2)),
        ("previous-percent", json!(1001)),
        ("previous-revision", json!(10)),
        ("revision", json!(0)),
        ("start-frame-boundary", json!(6)),
        ("frame-boundary", Value::Null),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut transaction = transaction_policy(50, 250, 9);
        transaction[key] = value;
        let mut host = bridge(
            FakeQmp::new(vec![
                ("xemu-emucap-pacing", transaction_policy(100, 100, 0)),
                ("xemu-emucap-pacing", transaction),
            ]),
            FakeGdb::empty(),
            temp.path(),
        );
        let response = host.handle_request(Request::new(
            1,
            "execution_speed",
            json!({"mode":"limited","percent":50}),
        ));
        assert!(!response.ok);
        assert!(response
            .error
            .unwrap()
            .message
            .contains("native_result=Some"));
        assert!(host.backend_terminal());
        assert_eq!(host.qmp.calls.len(), 2);
        host.qmp.assert_drained();
    }
}

#[test]
fn batch_epochs_separate_same_clock_load_dispatch() {
    // Reset and load pass through the same pre-effect dispatcher retirement.
    assert!(!observation::OBSERVATION_METHODS.contains(&"reset"));
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("epoch.json");
    save_state_container(temp.path(), &path);
    let mut replies = Vec::new();
    for load in [false, true] {
        if load {
            replies.extend(load_state_replies(temp.path(), 7));
        }
        for _ in 0..2 {
            replies.push(("query-status", machine(false)));
            replies.push((
                "xemu-emucap-read-memory-batch",
                json!({"frame-boundary":7,"virtual-ns":100,"reads":["aa"]}),
            ));
        }
    }
    let registers = hex::encode([0u8; 64]);
    let mut host = state_bridge(
        FakeQmp::new(replies),
        FakeGdb::with_replies(vec![("g", &registers)]),
        temp.path(),
    );
    let mut previous = None;
    for load in [false, true] {
        if load {
            let r = host.handle_request(Request::new(1, "load_state", json!({"path":path})));
            assert!(r.ok, "{:?}", r.error);
        }
        let mut current = None;
        for _ in 0..2 {
            let r = host.handle_request(Request::new(
                2,
                "read_memory_batch",
                json!({"ranges":[{"memory_type":"main","address":0,"length":1}]}),
            ));
            assert!(r.ok, "{:?}", r.error);
            let b = r.result.unwrap()["boundary"].clone();
            assert_eq!(b["clocks"][0]["value"], 7);
            if let Some(ref old) = current {
                assert_eq!(old, &b);
            }
            current = Some(b);
        }
        if let Some(old) = previous {
            assert_ne!(Some(old), current);
        }
        previous = current;
    }
    host.qmp.assert_drained();
}

#[test]
fn completed_requests_consume_qmp_notifications_but_keep_debug_stop_evidence() {
    let root = tempfile::tempdir().unwrap();
    let qmp = FakeQmp::new(vec![
        ("query-status", json!({"running":false,"status":"paused"})),
        ("xemu-emucap-status", extension(1, false, 0, false)),
    ]);
    let mut bridge = bridge(qmp, FakeGdb::empty(), root.path());
    bridge.qmp.pending_events = vec![json!({"event":"STOP"})];
    bridge.events.push(json!({"type":"stop","signal":"05"}));
    result(bridge.handle_request(Request::new(1, "status", json!({}))));
    assert!(bridge.qmp.pending_events.is_empty());
    assert_eq!(bridge.events.len(), 1);
}

#[test]
fn endless_async_stops_retire_control_and_preserve_first_stop() {
    let root = tempfile::tempdir().unwrap();
    let mut gdb = FakeGdb::empty();
    gdb.asynchronous
        .extend((0..1025).map(|_| Ok(Some("S05".into()))));
    let mut bridge = bridge(FakeQmp::new(vec![]), gdb, root.path());
    assert!(bridge.gdb_command("g").is_err());
    assert!(bridge.backend_terminal());
    assert_eq!(bridge.events.len(), 1);
    assert!(bridge.gdb.calls.is_empty());
}

#[test]
fn overwriting_a_copied_container_never_deletes_its_original_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let original = root.path().join("original.json");
    let copied = root.path().join("copy.json");
    save_state_container(root.path(), &original);
    std::fs::copy(&original, &copied).unwrap();
    let original_bytes = std::fs::read(&original).unwrap();
    // The save fixture accepts only creation/publication operations. Any attempt
    // to delete the old copied tag fails as an unexpected native command.
    save_state_container(root.path(), &copied);
    assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
    let old: Value = serde_json::from_slice(&original_bytes).unwrap();
    let new: Value = serde_json::from_slice(&std::fs::read(&copied).unwrap()).unwrap();
    assert_ne!(
        old["storage"]["snapshot_tag"],
        new["storage"]["snapshot_tag"]
    );
    save_state_container(root.path(), &original);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&copied).unwrap()).unwrap(),
        new
    );
}

#[test]
fn xbox_device_observations_bound_overwrite_and_epoch_relations() {
    let sample = |seq| [seq, 0, 0, 11, 200, 1, 201, 0xc00, 0, 8, 0, 0x40, 4, 1];
    let rows: Vec<_> = (45..301).map(sample).collect();
    let valid = device_events::snapshot(&json!([9, 1, 45, 301, rows]).to_string(), 9).unwrap();
    assert_eq!(valid["overwritten"], 44);
    assert_eq!(valid["events"][0]["last_cpu_dispatch"]["ordinal"], 199);
    assert_eq!(valid["events"][255]["sequence"], 300);
    assert!(device_events::snapshot(&json!([9, 1, 45, 301, []]).to_string(), 9).is_err());
    assert!(device_events::snapshot(&json!([9, 1, 45, 301, rows]).to_string(), 10).is_err());
    let stale = [300, 1, 299, 11, 200, 1, 201, 0xc00, 0, 0, 0x100, 2, 4, 8];
    assert!(device_events::snapshot(&json!([10, 300, 300, 301, [stale]]).to_string(), 10).is_err());
}
