use std::collections::VecDeque;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::gdb_rsp::{GdbResult, GdbTransport};
use crate::live::protocol::Request;

#[derive(Default)]
struct FakeGdb {
    replies: VecDeque<String>,
    async_packets: VecDeque<String>,
    async_after_send: Option<(String, String)>,
    sent: Vec<String>,
    timeout: Duration,
    timeout_changes: Vec<Duration>,
    write_state_fixture: bool,
    write_dasm_fixture: bool,
    write_oversized_dasm_fixture: bool,
    /// Reply to the host feature probe, answered outside the reply queue. Empty models a host
    /// without the batch/pacing bindings.
    features: String,
}

impl FakeGdb {
    fn with(replies: &[&str]) -> Self {
        Self {
            replies: replies.iter().map(|v| (*v).into()).collect(),
            async_packets: VecDeque::new(),
            async_after_send: None,
            sent: Vec::new(),
            timeout: Duration::from_secs(5),
            timeout_changes: Vec::new(),
            write_state_fixture: false,
            write_dasm_fixture: false,
            write_oversized_dasm_fixture: false,
            features: String::new(),
        }
    }

    fn with_state_save(replies: &[&str]) -> Self {
        let mut gdb = Self::with(replies);
        gdb.write_state_fixture = true;
        gdb.features = "settled_state_io,native_raster_state".into();
        gdb
    }

    fn with_state_io(mut self) -> Self {
        self.features = "settled_state_io,native_raster_state".into();
        self
    }

    fn with_async(mut self, packets: &[&str]) -> Self {
        self.async_packets = packets.iter().map(|value| (*value).into()).collect();
        self
    }

    fn with_dasm(mut self) -> Self {
        self.write_dasm_fixture = true;
        self
    }

    fn with_oversized_dasm(mut self) -> Self {
        self.write_oversized_dasm_fixture = true;
        self
    }
}

impl GdbTransport for FakeGdb {
    fn send(&mut self, payload: &str) -> GdbResult<String> {
        self.sent.push(payload.into());
        if self
            .async_after_send
            .as_ref()
            .is_some_and(|(trigger, _)| trigger == payload)
        {
            let (_, stop) = self.async_after_send.take().unwrap();
            self.async_packets.push_back(stop);
        }
        if payload == "qEmucap,features" {
            return Ok(self.features.clone());
        }
        if self.write_state_fixture {
            if let Some(encoded) = payload.strip_prefix("qEmucap,savesync,") {
                if let Ok(bytes) = hex::decode(encoded) {
                    if let Ok(path) = String::from_utf8(bytes) {
                        std::fs::write(path, b"MAMESAVE-fixture").unwrap();
                    }
                }
            }
        }
        if self.write_dasm_fixture || self.write_oversized_dasm_fixture {
            if let Some(encoded) = payload.strip_prefix("qEmucap,dasm,") {
                let decoded = hex::decode(encoded)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .unwrap();
                let path = decoded.split('|').next().unwrap();
                let bytes = if self.write_oversized_dasm_fixture {
                    vec![b'x'; MAX_DASM_OUTPUT_BYTES as usize + 1]
                } else {
                    b"000100: 4e 71 nop\n000102: 4e 75 rts\n".to_vec()
                };
                std::fs::write(path, bytes).unwrap();
            }
        }
        Ok(self.replies.pop_front().unwrap_or_default())
    }

    fn send_no_reply(&mut self, payload: &str) -> GdbResult<()> {
        self.sent.push(payload.into());
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        self.sent.push("interrupt".into());
        Ok(self.replies.pop_front().unwrap_or_else(|| "S05".into()))
    }

    fn get_timeout(&self) -> GdbResult<Duration> {
        Ok(self.timeout)
    }

    fn set_timeout(&mut self, timeout: Duration) -> GdbResult<()> {
        self.timeout = timeout;
        self.timeout_changes.push(timeout);
        Ok(())
    }

    fn recv_nonblocking(&mut self) -> GdbResult<Option<String>> {
        Ok(self.async_packets.pop_front())
    }
}

fn request(id: u64, method: &str, params: Value) -> Request {
    Request::new(id, method, params)
}

#[test]
fn rejects_ambiguous_neogeo_system() {
    let result = NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo");
    assert!(matches!(result, Err(BridgeError::BadParams(_))));
}

#[test]
fn hello_advertises_only_proven_initial_surface() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    let response = bridge.handle_request(request(1, "hello", json!({})));
    let value = response.result.unwrap();
    assert_eq!(value["system"], "neogeo_mvs");
    assert_eq!(value["memory_types"], json!(["ram"]));
    assert_eq!(value["breakpoint_kinds"][0]["kind"], "exec");
    assert_eq!(value["breakpoint_kinds"][0]["range_mode"], "exact");
    assert_eq!(value["breakpoint_kinds"][0]["memory_type_used"], false);
    assert_eq!(value["breakpoint_kinds"][1]["kind"], "read");
    assert_eq!(value["breakpoint_kinds"][1]["snapshot"], true);
    for method in [
        "set_breakpoint",
        "clear_breakpoint",
        "list_breakpoints",
        "clear_all_breakpoints",
        "poll_events",
        "disassemble",
        "call_stack",
    ] {
        assert!(
            value["methods"]
                .as_array()
                .unwrap()
                .iter()
                .any(|advertised| advertised == method),
            "{method} was not advertised"
        );
    }
    assert_eq!(
        value["execution_limits"]["frame"]["max_count"],
        max_sync_frame_count()
    );
    assert_eq!(value["contracts"]["catalog"], crate::contracts::CATALOG_ID);
    assert_eq!(
        value["contracts"]["active_exceptions"],
        json!(ACTIVE_EXCEPTIONS)
    );
    let advertisement = crate::contracts::advertisement_from_hello(&value);
    let methods = METHODS
        .iter()
        .map(|method| (*method).to_string())
        .collect::<Vec<_>>();
    let status = crate::contracts::validate_advertisement(
        &advertisement,
        Some("mame-neogeo-rust-gdb"),
        Some("neogeo_mvs"),
        &methods,
    );
    assert_eq!(status.state, "validated", "{:?}", status.errors);
}

#[test]
fn native_call_stack_is_frozen_bounded_and_innermost_first() {
    let gdb = FakeGdb::with(&["STACK|1000|10ff00|1|0|2|200,400,206,10fefc|400,800,406,10fef8"]);
    let mut bridge = NeoGeoBridge::new(gdb, GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    bridge.frozen = true;
    let response = bridge.handle_request(request(1, "call_stack", json!({"cpu":"m68000"})));
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["depth"], 3);
    assert_eq!(result["frames"][0]["pc"], 0x1000);
    assert_eq!(result["frames"][1]["pc"], 0x400);
    assert_eq!(result["frames"][1]["target"], 0x800);
    assert_eq!(result["frames"][2]["pc"], 0x200);
    assert_eq!(result["order"], "innermost_to_outermost");
    assert_eq!(result["complete_since_reset"], true);
    assert_eq!(result["truncated"], false);
    assert_eq!(bridge.gdb.sent, vec!["qEmucap,callstack"]);
}

#[test]
fn native_call_stack_rejects_running_or_secondary_cpu_before_backend_calls() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_cd").unwrap();
    let running = bridge.handle_request(request(1, "call_stack", json!({})));
    assert_eq!(running.error.unwrap().kind, "bad_state");
    bridge.frozen = true;
    let secondary = bridge.handle_request(request(2, "call_stack", json!({"cpu":"z80"})));
    assert_eq!(secondary.error.unwrap().kind, "bad_params");
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn native_call_stack_rejects_malformed_or_inconsistent_backend_payloads() {
    for payload in [
        "not-a-stack",
        "STACK|1000|10ff00|1|0|2|200,400,206,10fefc",
        "STACK|1000|10ff00|maybe|0|0",
    ] {
        let mut bridge = NeoGeoBridge::new(
            FakeGdb::with(&[payload]),
            GdbBridgeEnv::default(),
            "neogeo_aes",
        )
        .unwrap();
        bridge.frozen = true;
        let response = bridge.handle_request(request(1, "call_stack", json!({})));
        assert_eq!(response.error.unwrap().kind, "emulator_error");
    }
}

#[test]
fn breakpoint_subset_rejects_before_backend_mutation() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    for params in [
        json!({"kind":"access", "start":0x100, "end":0x100, "pause_on_hit":true}),
        json!({"kind":"exec", "start":0x100, "end":0x102, "pause_on_hit":true}),
        json!({"kind":"exec", "start":0x100, "end":0x100, "pause_on_hit":false}),
        json!({"kind":"read", "memory_type":"ram", "start":0xffff, "end":0x10000, "pause_on_hit":true}),
        json!({"kind":"write", "memory_type":"cpu", "start":0, "end":0, "pause_on_hit":true}),
    ] {
        let response = bridge.handle_request(request(20, "set_breakpoint", params));
        assert!(!response.ok);
        assert!(matches!(
            response.error.unwrap().kind.as_str(),
            "bad_params" | "unsupported"
        ));
    }
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn breakpoint_hit_is_published_once_and_rearmed_under_the_public_id() {
    let mut regs = Vec::new();
    for value in 0..REG_NAMES.len() as u32 {
        regs.extend_from_slice(&value.to_le_bytes());
    }
    let stop = format!("T05hwbreak:00010000;idx:4;seq:1;regs:{}", hex::encode(regs));
    let gdb = FakeGdb::with(&["BP:4", "BP:5"]).with_async(&[&stop]);
    let mut bridge = NeoGeoBridge::new(gdb, GdbBridgeEnv::default(), "neogeo_mvs").unwrap();

    let armed = bridge.handle_request(request(
        1,
        "set_breakpoint",
        json!({"kind":"exec", "start":0x100, "end":0x100, "pause_on_hit":true}),
    ));
    assert_eq!(armed.result.unwrap()["id"], 1);

    let first = bridge
        .handle_request(request(2, "poll_events", json!({})))
        .result
        .unwrap();
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    let event = &first["events"][0];
    assert_eq!(event["type"], "breakpoint_hit");
    assert_eq!(event["id"], 1);
    assert_eq!(event["kind"], "exec");
    assert_eq!(event["address"], 0x100);
    assert_eq!(event["hit_seq"], 1);
    assert_eq!(event["regs"]["pc"], 17);
    assert_eq!(event["rearmed"], true);
    assert_eq!(event["backend_id_after"], 5);

    let second = bridge
        .handle_request(request(3, "poll_events", json!({})))
        .result
        .unwrap();
    assert!(second["events"].as_array().unwrap().is_empty());

    let listed = bridge
        .handle_request(request(4, "list_breakpoints", json!({})))
        .result
        .unwrap();
    assert_eq!(listed["breakpoints"][0]["id"], 1);
    assert_eq!(listed["breakpoints"][0]["arm_state"], "armed");
    assert_eq!(listed["breakpoints"][0]["backend_id"], 5);

    let spec = hex::encode("0|100|1|1|");
    assert_eq!(
        bridge.gdb.sent,
        vec![
            format!("qEmucap,setpoint,{spec}"),
            format!("qEmucap,setpoint,{spec}"),
        ]
    );
}

#[test]
fn breakpoint_id_exhaustion_precedes_neogeo_native_mutation() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    bridge.next_breakpoint_id = u64::MAX;
    assert!(bridge
        .set_breakpoint(&json!({"kind":"exec","start":0x100}))
        .unwrap_err()
        .to_string()
        .contains("id space exhausted"));
    assert!(bridge.gdb.sent.is_empty());
    assert!(bridge.breakpoints.is_empty());
    assert_eq!(bridge.next_breakpoint_id, u64::MAX);
}

#[test]
fn breakpoint_stop_requires_the_plugin_callback_sequence() {
    let mut regs = Vec::new();
    for value in 0..REG_NAMES.len() as u32 {
        regs.extend_from_slice(&value.to_le_bytes());
    }
    let stop = format!("T05hwbreak:00010000;idx:4;regs:{}", hex::encode(regs));
    let gdb = FakeGdb::with(&["BP:4"]).with_async(&[&stop]);
    let mut bridge = NeoGeoBridge::new(gdb, GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    bridge
        .handle_request(request(
            1,
            "set_breakpoint",
            json!({"kind":"exec", "start":0x100, "pause_on_hit":true}),
        ))
        .result
        .unwrap();

    let response = bridge.handle_request(request(2, "poll_events", json!({})));
    assert!(!response.ok);
    assert!(response
        .error
        .unwrap()
        .message
        .contains("invalid Neo Geo breakpoint stop packet"));
}

#[test]
fn clear_breakpoint_keeps_the_public_record_when_native_clear_fails() {
    let gdb = FakeGdb::with(&["BP:4", "E00"]);
    let mut bridge = NeoGeoBridge::new(gdb, GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    bridge
        .handle_request(request(
            1,
            "set_breakpoint",
            json!({"kind":"exec", "start":0x100, "pause_on_hit":true}),
        ))
        .result
        .unwrap();

    let clear = bridge.handle_request(request(2, "clear_breakpoint", json!({"id":1})));
    assert!(!clear.ok);
    let listed = bridge
        .handle_request(request(3, "list_breakpoints", json!({})))
        .result
        .unwrap();
    assert_eq!(listed["breakpoints"][0]["id"], 1);
    assert_eq!(listed["breakpoints"][0]["backend_id"], 4);
}

#[test]
fn breakpoint_interrupts_frame_advance_and_leaves_the_machine_frozen() {
    let mut regs = Vec::new();
    for value in 0..REG_NAMES.len() as u32 {
        regs.extend_from_slice(&value.to_le_bytes());
    }
    let stop = format!("T05hwbreak:00010000;idx:4;seq:1;regs:{}", hex::encode(regs));
    let gdb = FakeGdb::with(&["BP:4", "10", &stop, "BP:5"]);
    let mut bridge = NeoGeoBridge::new(gdb, GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    bridge
        .handle_request(request(
            1,
            "set_breakpoint",
            json!({"kind":"exec", "start":0x100, "end":0x100, "pause_on_hit":true}),
        ))
        .result
        .unwrap();

    let result = bridge
        .handle_request(request(2, "run_frames", json!({"n":3})))
        .result
        .unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["reason"], "breakpoint");
    assert_eq!(result["breakpoint_id"], 1);
    assert_eq!(result["state"], "frozen");
    assert!(bridge.frozen);

    let events = bridge
        .handle_request(request(3, "poll_events", json!({})))
        .result
        .unwrap();
    assert_eq!(events["events"].as_array().unwrap().len(), 1);
    assert_eq!(events["events"][0]["id"], 1);
}

#[test]
fn disassemble_uses_the_mame_decoder_in_the_adapter_home() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["OK"]).with_dasm(),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    let result = bridge
        .handle_request(request(
            1,
            "disassemble",
            json!({"address":0x100, "count":2}),
        ))
        .result
        .unwrap();
    assert_eq!(result["instructions"][0]["addr"], 0x100);
    assert_eq!(result["instructions"][0]["bytes"], "4e71");
    assert_eq!(result["instructions"][0]["length"], 2);
    assert_eq!(result["instructions"][0]["text"], "nop");
    assert_eq!(result["instructions"][1]["text"], "rts");

    let encoded = bridge.gdb.sent[0].strip_prefix("qEmucap,dasm,").unwrap();
    let spec = String::from_utf8(hex::decode(encoded).unwrap()).unwrap();
    let path = PathBuf::from(spec.split('|').next().unwrap());
    assert!(path.starts_with(&bridge.adapter_home));
    assert!(
        !path.exists(),
        "temporary disassembly output must be removed"
    );
}

#[test]
fn disassemble_rejects_unsafe_paths_before_backend_mutation() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    bridge.adapter_home = PathBuf::from("/tmp/emucap-unsafe\"path");

    let response = bridge.handle_request(request(
        1,
        "disassemble",
        json!({"address":0x100, "count":2}),
    ));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_state");
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn disassemble_rejects_oversized_backend_output_and_removes_it() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["OK"]).with_oversized_dasm(),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    let response = bridge.handle_request(request(
        1,
        "disassemble",
        json!({"address":0x100, "count":2}),
    ));
    assert!(!response.ok);
    assert!(response.error.unwrap().message.contains("output exceeds"));
    let encoded = bridge.gdb.sent[0].strip_prefix("qEmucap,dasm,").unwrap();
    let spec = String::from_utf8(hex::decode(encoded).unwrap()).unwrap();
    let path = PathBuf::from(spec.split('|').next().unwrap());
    assert!(
        !path.exists(),
        "the current request artifact must be removed"
    );
}

#[test]
fn aes_hello_advertises_state_files_and_console_inputs() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::default().with_state_io(),
        GdbBridgeEnv::default(),
        "neogeo_aes",
    )
    .unwrap();
    let response = bridge.handle_request(request(1, "hello", json!({})));
    let value = response.result.unwrap();
    assert_eq!(value["system"], "neogeo_aes");
    assert_eq!(value["region_sizes"]["ram"], MVS_RAM_SIZE);
    assert_eq!(value["capability_notes"]["initial_scope"], "aes");
    assert_eq!(
        value["capability_notes"]["state_restore"]["supported"],
        true
    );
    assert_eq!(
        value["capability_notes"]["state_restore"]["admitted_halt_kinds"],
        json!(["settled_scheduler"])
    );
    let methods = value["methods"].as_array().unwrap();
    assert!(methods.iter().any(|method| method == "save_state"));
    assert!(methods.iter().any(|method| method == "load_state"));
    assert!(value["input_buttons"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|button| button == "select"));
    assert!(!value["input_buttons"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|button| button == "coin"));
    let advertisement = crate::contracts::advertisement_from_hello(&value);
    let methods = METHODS
        .iter()
        .map(|method| (*method).to_string())
        .collect::<Vec<_>>();
    let status = crate::contracts::validate_advertisement(
        &advertisement,
        Some("mame-neogeo-rust-gdb"),
        Some("neogeo_aes"),
        &methods,
    );
    assert_eq!(status.state, "validated", "{:?}", status.errors);
}

#[test]
fn cd_hello_advertises_the_cd_profile_with_native_state_files() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::default().with_state_io(),
        GdbBridgeEnv::default(),
        "neogeo_cd",
    )
    .unwrap();
    let response = bridge.handle_request(request(1, "hello", json!({})));
    let value = response.result.unwrap();
    assert_eq!(value["system"], "neogeo_cd");
    assert_eq!(value["region_sizes"]["ram"], CD_RAM_SIZE);
    assert_eq!(value["capability_notes"]["initial_scope"], "cdz");
    // The pinned MAME patch registers the CD controller state and marks CDZ save-capable.
    assert_eq!(
        value["capability_notes"]["state_restore"]["supported"],
        true
    );
    let methods = value["methods"].as_array().unwrap();
    assert!(methods.iter().any(|method| method == "save_state"));
    assert!(methods.iter().any(|method| method == "load_state"));
    assert!(value["input_buttons"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|button| button == "select"));
    assert!(!value["input_buttons"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|button| button == "coin"));
    let advertisement = crate::contracts::advertisement_from_hello(&value);
    let methods = METHODS
        .iter()
        .map(|method| (*method).to_string())
        .collect::<Vec<_>>();
    let status = crate::contracts::validate_advertisement(
        &advertisement,
        Some("mame-neogeo-rust-gdb"),
        Some("neogeo_cd"),
        &methods,
    );
    assert_eq!(status.state, "validated", "{:?}", status.errors);
}

#[test]
fn memory_access_requires_freeze_and_checks_cross_boundary() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    let running = bridge.handle_request(request(
        1,
        "read_memory",
        json!({"memory_type":"ram", "address":0, "length":1}),
    ));
    assert_eq!(running.error.unwrap().kind, "bad_state");

    let write_running = bridge.handle_request(request(
        2,
        "write_memory",
        json!({"memory_type":"ram", "address":0, "hex":"00"}),
    ));
    assert_eq!(write_running.error.unwrap().kind, "bad_state");

    bridge.frozen = true;
    let boundary = bridge.handle_request(request(
        3,
        "read_memory",
        json!({"memory_type":"ram", "address":0xffff, "length":2}),
    ));
    assert_eq!(boundary.error.unwrap().kind, "bad_params");

    let oversized = bridge.handle_request(request(
        4,
        "read_memory",
        json!({"memory_type":"ram", "address":0, "length":0x4001}),
    ));
    assert_eq!(oversized.error.unwrap().kind, "bad_params");
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn chunked_writes_preserve_each_neogeo_ram_profile_and_data_alias() {
    for (profile, base, start, length) in [
        ("neogeo_mvs", 0x100000, 0x23, 0x4001usize),
        ("neogeo_aes", 0x100000, 0, 0x10000),
        ("neogeo_cd", 0, 0, 0x200000),
    ] {
        let data: Vec<u8> = (0..length).map(|index| (index % 251) as u8).collect();
        let mut bridge = NeoGeoBridge::new(
            FakeGdb::with(&vec!["OK"; length.div_ceil(0x4000)]),
            GdbBridgeEnv::default(),
            profile,
        )
        .unwrap();
        bridge.frozen = true;
        let response = bridge.handle_request(request(
            1,
            "write_memory",
            json!({"address":start, "data":hex::encode_upper(&data)}),
        ));
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(response.result.unwrap()["written"], length);
        let mut restored = Vec::new();
        for packet in &bridge.gdb.sent {
            let (header, raw) = packet.strip_prefix('M').unwrap().split_once(':').unwrap();
            let (address, count) = header.split_once(',').unwrap();
            let address = usize::from_str_radix(address, 16).unwrap();
            let count = usize::from_str_radix(count, 16).unwrap();
            let chunk = hex::decode(raw).unwrap();
            assert_eq!(address, base + start + restored.len());
            assert!((1..=0x4000).contains(&count));
            assert_eq!(count, chunk.len());
            restored.extend(chunk);
        }
        assert_eq!(restored, data);
        assert!(bridge.frozen);
    }
}

#[test]
fn chunked_memory_write_stops_after_backend_failure() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["OK", "E00"]),
        GdbBridgeEnv::default(),
        "neogeo_cd",
    )
    .unwrap();
    bridge.frozen = true;
    let response = bridge.handle_request(request(
        1,
        "write_memory",
        json!({"address":0, "hex":"ab".repeat(0x8001)}),
    ));
    assert!(!response.ok);
    assert!(response.result.is_none());
    assert_eq!(response.error.unwrap().kind, "emulator_error");
    assert_eq!(bridge.gdb.sent.len(), 2);
    assert!(bridge.frozen);
}

#[test]
fn memory_write_preflights_full_payload_before_first_chunk() {
    for (start, raw) in [
        (0, String::new()),
        (0x1fc000, "aa".repeat(0x4001)),
        (0, "ag".into()),
    ] {
        let mut bridge =
            NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_cd").unwrap();
        bridge.frozen = true;
        let response = bridge.handle_request(request(
            1,
            "write_memory",
            json!({"address":start, "hex":raw}),
        ));
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert!(
            bridge.gdb.sent.is_empty(),
            "reject the whole request before any chunk"
        );
    }
}

#[test]
fn aes_uses_mvs_ram_with_console_only_input() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["aa"]),
        GdbBridgeEnv::default(),
        "neogeo_aes",
    )
    .unwrap();
    bridge.frozen = true;
    let last_byte = bridge.handle_request(request(
        1,
        "read_memory",
        json!({"memory_type":"ram", "address":0xffff, "length":1}),
    ));
    assert!(last_byte.ok, "{:?}", last_byte.error);
    assert_eq!(bridge.gdb.sent, vec!["m10ffff,1"]);

    let crossing = bridge.handle_request(request(
        2,
        "read_memory",
        json!({"memory_type":"ram", "address":0xffff, "length":2}),
    ));
    assert_eq!(crossing.error.unwrap().kind, "bad_params");
    let coin = bridge.handle_request(request(3, "set_input", json!({"buttons":["coin"]})));
    assert_eq!(coin.error.unwrap().kind, "bad_params");
    assert_eq!(bridge.gdb.sent, vec!["m10ffff,1"]);
}

#[test]
fn cd_ram_uses_the_two_megabyte_zero_based_profile() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::with(&["aa"]), GdbBridgeEnv::default(), "neogeo_cd").unwrap();
    bridge.frozen = true;
    let last_byte = bridge.handle_request(request(
        1,
        "read_memory",
        json!({"memory_type":"ram", "address":0x1f_ffff, "length":1}),
    ));
    assert!(last_byte.ok, "{:?}", last_byte.error);
    assert_eq!(bridge.gdb.sent, vec!["m1fffff,1"]);

    let crossing = bridge.handle_request(request(
        2,
        "read_memory",
        json!({"memory_type":"ram", "address":0x1f_ffff, "length":2}),
    ));
    assert_eq!(crossing.error.unwrap().kind, "bad_params");
    assert_eq!(bridge.gdb.sent, vec!["m1fffff,1"]);
}

#[test]
fn cd_rejects_mvs_only_input_before_backend_mutation() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_cd").unwrap();
    let coin = bridge.handle_request(request(2, "set_input", json!({"buttons":["coin"]})));
    assert_eq!(coin.error.unwrap().kind, "bad_params");
    assert!(bridge.gdb.sent.is_empty());

    bridge.gdb.replies.push_back("OK".into());
    let select = bridge.handle_request(request(3, "set_input", json!({"buttons":["select"]})));
    assert!(select.ok, "{:?}", select.error);
    assert_eq!(bridge.gdb.sent, vec!["qEmucap,setinput,73656c656374"]);
}

#[test]
fn cd_rom_info_hashes_the_complete_cue_graph() {
    let dir = tempfile::tempdir().unwrap();
    let cue = dir.path().join("disc.cue");
    let track = dir.path().join("track01.bin");
    std::fs::write(&track, b"track-one").unwrap();
    std::fs::write(&cue, "FILE \"track01.bin\" BINARY\nTRACK 01 MODE1/2352\n").unwrap();
    let env = GdbBridgeEnv {
        content: Some(cue.clone()),
        ..GdbBridgeEnv::default()
    };
    let mut bridge = NeoGeoBridge::new(FakeGdb::default(), env, "neogeo_cd").unwrap();
    let before = bridge
        .handle_request(request(1, "get_rom_info", json!({})))
        .result
        .unwrap();
    assert_eq!(before["identity"]["kind"], "cue_graph_v1");
    assert_eq!(before["identity"]["files"].as_array().unwrap().len(), 2);

    std::fs::write(&track, b"track-two").unwrap();
    let after = bridge
        .handle_request(request(2, "get_rom_info", json!({})))
        .result
        .unwrap();
    assert_ne!(before["sha1"], after["sha1"]);
}

#[test]
fn state_read_requires_freeze() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    let response = bridge.handle_request(request(1, "get_state", json!({})));
    assert_eq!(response.error.unwrap().kind, "bad_state");
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn native_state_methods_require_freeze_before_backend_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sta");
    std::fs::write(&path, b"MAMESAVE-fixture").unwrap();
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    let save = bridge.handle_request(request(
        1,
        "save_state",
        json!({"path":path.display().to_string()}),
    ));
    assert_eq!(save.error.unwrap().kind, "bad_state");
    let load = bridge.handle_request(request(
        2,
        "load_state",
        json!({"path":path.display().to_string()}),
    ));
    assert_eq!(load.error.unwrap().kind, "bad_state");
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn native_save_waits_for_backend_completion_and_publishes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state with spaces.sta");
    std::fs::write(&path, b"prior-state").unwrap();
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with_state_save(&["STATE:completed", "42"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    bridge.frozen = true;
    let response = bridge.handle_request(request(
        1,
        "save_state",
        json!({"path":path.display().to_string()}),
    ));
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(response.result.unwrap()["state"], "frozen");
    assert_eq!(std::fs::read(&path).unwrap(), b"MAMESAVE-fixture");
    assert_eq!(
        bridge.gdb.timeout_changes,
        vec![STATE_OPERATION_TIMEOUT, Duration::from_secs(5)]
    );
    assert!(bridge.gdb.sent[1].starts_with("qEmucap,savesync,"));
    assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".emucap-neogeo-state-")
    }));
}

#[test]
fn native_load_waits_for_post_load_completion_and_stays_frozen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sta");
    std::fs::write(&path, b"MAMESAVE-fixture").unwrap();
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["STATE:completed", "7"]).with_state_io(),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    bridge.frozen = true;
    let response = bridge.handle_request(request(
        1,
        "load_state",
        json!({"path":path.display().to_string()}),
    ));
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["state"], "frozen");
    assert!(bridge.frozen);
    assert_eq!(
        bridge.gdb.timeout_changes,
        vec![STATE_OPERATION_TIMEOUT, Duration::from_secs(5)]
    );
    assert!(bridge.gdb.sent[1].starts_with("qEmucap,loadsync,"));
}

#[test]
fn parses_m68000_register_packet_as_plugin_little_endian_words() {
    let mut bytes = Vec::new();
    for value in 0..REG_NAMES.len() as u32 {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&[&hex::encode(bytes), "42"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    bridge.frozen = true;
    let response = bridge.handle_request(request(1, "get_state", json!({})));
    let value = response.result.unwrap();
    assert_eq!(value["M68K"]["d0"], 0);
    assert_eq!(value["M68K"]["pc"], 17);
    assert_eq!(value["frame"], 42);
}

#[test]
fn input_rejects_unknown_button_before_backend_mutation() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    let response = bridge.handle_request(request(1, "set_input", json!({"buttons":["menu"]})));
    assert_eq!(response.error.unwrap().kind, "bad_params");
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn input_constraints_reject_before_backend_mutation() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    let port = bridge.handle_request(request(1, "set_input", json!({"port":1, "buttons":["a"]})));
    assert_eq!(port.error.unwrap().kind, "bad_params");

    let pulse = bridge.handle_request(request(
        2,
        "press_buttons",
        json!({"buttons":["a"], "frames":121}),
    ));
    assert_eq!(pulse.error.unwrap().kind, "bad_params");
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn empty_input_explicitly_returns_native_control() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["OK"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    let response = bridge.handle_request(request(1, "set_input", json!({"buttons":[]})));
    assert!(response.ok);
    assert_eq!(response.result.unwrap()["mode"], "native");
    assert_eq!(bridge.gdb.sent, vec!["qEmucap,setinput,"]);
}

#[test]
fn secondary_cpu_requests_are_rejected_before_backend_mutation() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    let response = bridge.handle_request(request(
        1,
        "step_instructions",
        json!({"cpu":"z80", "count":1}),
    ));
    assert_eq!(response.error.unwrap().kind, "bad_params");

    let pause = bridge.handle_request(request(2, "pause", json!({"cpu":"z80"})));
    assert_eq!(pause.error.unwrap().kind, "bad_params");

    let resume = bridge.handle_request(request(3, "resume", json!({"cpu":"z80"})));
    assert_eq!(resume.error.unwrap().kind, "bad_params");
    assert!(bridge.gdb.sent.is_empty());
}

#[test]
fn reset_waits_for_the_machine_reset_notifier() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["OK:1"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    let response = bridge.handle_request(request(1, "reset", json!({})));
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(
        response.result.unwrap(),
        json!({
            "status":"completed",
            "reset":"completed",
            "state":"running",
            "reset_seq":1,
        })
    );
    assert_eq!(
        bridge.gdb.sent,
        vec![format!("qEmucap,resetsync,{}", hex::encode("1"))]
    );
    assert!(!bridge.frozen);
}

#[test]
fn reset_rejects_a_stale_notifier_sequence() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["OK:0"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    let response = bridge.handle_request(request(1, "reset", json!({})));
    assert!(!response.ok);
    assert!(response
        .error
        .unwrap()
        .message
        .contains("expected sequence 1"));
}

#[test]
fn reset_preserves_verified_native_breakpoint_identity() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["BP:4", "OK:1"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    bridge
        .handle_request(request(
            1,
            "set_breakpoint",
            json!({"kind":"exec", "start":0x100, "pause_on_hit":true}),
        ))
        .result
        .unwrap();
    bridge
        .handle_request(request(2, "reset", json!({})))
        .result
        .unwrap();
    let listed = bridge
        .handle_request(request(3, "list_breakpoints", json!({})))
        .result
        .unwrap();
    assert_eq!(listed["breakpoints"][0]["backend_id"], 4);
    assert_eq!(listed["breakpoints"][0]["arm_state"], "armed");
}

#[test]
fn reset_verification_failure_marks_public_breakpoints_failed() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["BP:4", "E0E:1"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    bridge
        .handle_request(request(
            1,
            "set_breakpoint",
            json!({"kind":"exec", "start":0x100, "pause_on_hit":true}),
        ))
        .result
        .unwrap();
    let reset = bridge.handle_request(request(2, "reset", json!({})));
    assert!(!reset.ok);
    let listed = bridge
        .handle_request(request(3, "list_breakpoints", json!({})))
        .result
        .unwrap();
    assert_eq!(listed["breakpoints"][0]["backend_id"], Value::Null);
    assert_eq!(listed["breakpoints"][0]["arm_state"], "failed");
    assert!(listed["breakpoints"][0]["arm_error"]
        .as_str()
        .unwrap()
        .contains("reset could not verify"));
}

#[test]
fn one_instruction_step_stays_frozen() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["S05"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    bridge.frozen = true;
    let response = bridge.handle_request(request(
        1,
        "step",
        json!({"unit":"instructions", "count":1}),
    ));
    assert!(response.ok);
    assert_eq!(bridge.gdb.sent, vec!["s"]);
    assert!(bridge.frozen);
}

#[test]
fn long_frame_advance_gets_a_bounded_timeout_and_restores_it() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["10", "OK", "410"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    let response = bridge.handle_request(request(1, "run_frames", json!({"frames":400})));
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(response.result.unwrap()["frame"], 410);
    assert_eq!(
        bridge.gdb.timeout_changes,
        vec![Duration::from_secs(205), Duration::from_secs(5)]
    );
    assert_eq!(bridge.gdb.timeout, Duration::from_secs(5));
}

#[test]
fn run_frames_accepts_a_terminal_overshoot_and_reports_it() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["10", "OK", "72"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    let response = bridge.handle_request(request(1, "run_frames", json!({"frames":60})));
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["count"], 60);
    assert_eq!(result["frames_observed_min"], 60);
    assert_eq!(result["frame_counter_delta"], 62);
    assert_eq!(result["frame_counter_continuous"], true);
    assert_eq!(result["state"], "running");
}

#[test]
fn exact_frame_step_requires_the_declared_screen_counter_delta() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["10", "OK", "12"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    bridge.frozen = true;
    let completed = bridge.handle_request(request(1, "step", json!({"unit":"frames", "count":2})));
    assert!(completed.ok, "{:?}", completed.error);
    assert_eq!(completed.result.unwrap()["frame_counter_delta"], 2);
    assert!(bridge.frozen);

    bridge.gdb.replies = ["12", "OK", "13"].into_iter().map(str::to_owned).collect();
    let mismatch = bridge.handle_request(request(2, "step", json!({"unit":"frames", "count":2})));
    assert!(!mismatch.ok);
    assert_eq!(mismatch.error.unwrap().kind, "emulator_error");
    assert!(bridge.frozen);
}

#[test]
fn frame_advance_accepts_a_screen_counter_reset_after_terminal_ack() {
    let mut bridge = NeoGeoBridge::new(
        FakeGdb::with(&["100", "OK", "4"]),
        GdbBridgeEnv::default(),
        "neogeo_mvs",
    )
    .unwrap();
    let response = bridge.handle_request(request(1, "run_frames", json!({"frames":60})));
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["frames_observed_min"], 60);
    assert_eq!(result["frame_counter_delta"], Value::Null);
    assert_eq!(result["frame_counter_continuous"], false);
}

#[test]
fn oversized_frame_advance_is_rejected_before_backend_mutation() {
    let mut bridge =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    bridge.frozen = true;
    let response = bridge.handle_request(request(
        1,
        "step",
        json!({"unit":"frames", "count":max_sync_frame_count() + 1}),
    ));
    assert_eq!(response.error.unwrap().kind, "bad_params");
    assert!(bridge.gdb.sent.is_empty());
    assert!(bridge.gdb.timeout_changes.is_empty());
}

fn featured(system: &str, replies: &[&str]) -> NeoGeoBridge<FakeGdb> {
    let mut gdb = FakeGdb::with(replies);
    gdb.features = "peek_block,throttle_wait_hook,fastforward_readback,validated_pacing".into();
    let mut bridge = NeoGeoBridge::new(gdb, GdbBridgeEnv::default(), system).unwrap();
    bridge.frozen = true;
    bridge
}

#[test]
fn capable_host_pairs_batch_and_pacing_methods_with_capabilities() {
    let mut bridge = featured("neogeo_cd", &[]);
    let hello = bridge.hello().unwrap();
    let methods: Vec<String> = serde_json::from_value(hello["methods"].clone()).unwrap();
    let types: Vec<String> = serde_json::from_value(hello["memory_types"].clone()).unwrap();
    let features =
        crate::live::link::FeatureCapabilities::from_hello(&hello, &methods, &types).unwrap();
    assert_eq!(
        features.memory_batch.unwrap().windows[0].length,
        CD_RAM_SIZE
    );
    assert!(features.execution_speed.is_some());
    let mut plain =
        NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), "neogeo_mvs").unwrap();
    let hello = plain.hello().unwrap();
    assert!(hello.get("memory_batch_capability").is_none());
    assert!(!hello["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "execution_speed"));
}

#[test]
fn mvs_batch_offsets_ram_and_rejects_partial_payloads() {
    let mut bridge = featured("neogeo_mvs", &["OK|2@1.500000000000000000|30|0102,ff"]);
    let value = bridge
        .read_memory_batch(
            &json!({"ranges":[{"memory_type":"ram","address":16,"length":2},
            {"memory_type":"ram","address":0xffff,"length":1}]}),
        )
        .unwrap();
    assert_eq!(
        bridge.gdb.sent.last().unwrap(),
        &format!("qEmucap,peekbatch,{}", hex::encode("100010:2,10ffff:1"))
    );
    assert_eq!(value["reads"][1]["hex"], "ff");
    let mut bridge = featured("neogeo_mvs", &["OK|2@1.5|30|0102"]);
    assert!(bridge
        .read_memory_batch(
            &json!({"ranges":[{"memory_type":"ram","address":16,"length":2},
            {"memory_type":"ram","address":0,"length":1}]})
        )
        .is_err());
    bridge.frozen = false;
    assert!(bridge
        .read_memory_batch(&json!({"ranges":[{"memory_type":"ram","address":0,"length":1}]}))
        .is_err());
}

#[test]
fn slow_neogeo_step_reports_the_host_deadline_with_partial_progress() {
    let mut bridge = featured(
        "neogeo_mvs",
        &["100", "3|1|10|1.0|0|0|0.016896", "OK", "DEADLINE:7", "107"],
    );
    let value = bridge.frame_step(300, true).unwrap();
    assert_eq!(value["reason"], "host_deadline");
    assert_eq!(value["completed"], 7);
    assert_eq!(value["state"], "frozen");
    assert!(bridge
        .gdb
        .sent
        .contains(&format!("qEmucap,opdeadline,{}", hex::encode("245000"))));
}

#[test]
fn older_pacing_host_keeps_frame_and_input_deadlines_without_speed_control() {
    for method in ["run_frames", "press_buttons"] {
        let replies = if method == "run_frames" {
            vec!["100", "3|1|1|1.0|0|0|0.016896", "OK", "OK", "101"]
        } else {
            vec!["3|1|1|1.0|0|0|0.016896", "OK", "OK"]
        };
        let mut bridge = featured("neogeo_mvs", &replies);
        bridge.gdb.features =
            "throttle_wait_hook,fastforward_readback,operation_deadline_v1".into();
        assert!(!bridge.advertised_methods().contains(&"execution_speed"));
        let response =
            bridge.handle_request(request(1, method, json!({"frames":1,"buttons":["a"]})));
        assert!(response.error.is_none(), "{method}: {:?}", response.error);
        assert_eq!(response.result.unwrap()["status"], "completed");
        assert!(bridge
            .gdb
            .sent
            .iter()
            .any(|s| s.starts_with("qEmucap,opdeadline,")));
        assert!(bridge.gdb.timeout_changes[0] > Duration::from_secs(17));
        assert_eq!(bridge.gdb.timeout, Duration::from_secs(5));
        assert!(bridge.gdb.replies.is_empty());
    }
}

#[test]
fn deadline_only_host_keeps_a_native_deadline_without_pacing_readback() {
    let mut bridge = featured("neogeo_aes", &["OK"]);
    bridge.gdb.features = "operation_deadline_v1".into();
    let timeout = bridge.frame_wait_timeout(1).unwrap();
    assert_eq!(timeout, Duration::from_millis(10500));
    assert_eq!(
        bridge.gdb.sent.last().unwrap(),
        &format!("qEmucap,opdeadline,{}", hex::encode("5500"))
    );
    assert!(!bridge.gdb.sent.iter().any(|s| s == "qEmucap,pacing"));
}

#[test]
fn state_io_requires_native_capability_before_dispatch() {
    for features in ["", "settled_state_io", "native_raster_state"] {
        let gdb = FakeGdb {
            features: features.into(),
            ..FakeGdb::default()
        };
        let mut bridge = NeoGeoBridge::new(gdb, GdbBridgeEnv::default(), "neogeo_aes").unwrap();
        let hello = bridge.hello().unwrap();
        assert_eq!(
            hello["capability_notes"]["state_restore"]["supported"],
            false
        );
        assert!(!hello["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "save_state" || m == "load_state"));
        assert!(bridge
            .state_lua_cmd("loadsync", Path::new("unused.sta"))
            .is_err());
        assert_eq!(bridge.gdb.sent, vec!["qEmucap,features"]);
    }
}

#[test]
fn state_io_rejections_preserve_control_but_uncertain_restore_is_terminal() {
    for (reply, kind, terminal) in [
        ("STATE:unsafe_halt", "unsafe_halt", false),
        ("STATE:open_failed", "emulator_error", false),
        ("STATE:rollback_capture_failed", "emulator_error", false),
        ("STATE:load_failed_rolled_back", "emulator_error", false),
        ("STATE:load_failed_unverified", "emulator_error", true),
        ("OK", "emulator_error", true),
        ("STATE:unknown", "emulator_error", true),
    ] {
        let mut bridge = NeoGeoBridge::new(
            FakeGdb::with(&[reply]).with_state_io(),
            GdbBridgeEnv::default(),
            "neogeo_aes",
        )
        .unwrap();
        bridge.frozen = true;
        let error = bridge
            .state_lua_cmd("loadsync", Path::new("fixture.sta"))
            .unwrap_err();
        assert_eq!(error_kind(&error), kind, "{reply}");
        assert_eq!(bridge.backend_terminal(), terminal, "{reply}");
        assert_eq!(bridge.gdb.timeout, Duration::from_secs(5));
        if terminal {
            let dispatched = bridge.gdb.sent.len();
            assert!(!bridge.handle_request(request(7, "resume", json!({}))).ok);
            assert_eq!(bridge.gdb.sent.len(), dispatched);
        }
    }
}

#[test]
fn memory_batches_advertise_each_supported_pause_owner() {
    for native_state_io in [false, true] {
        let gdb = FakeGdb {
            features: if native_state_io {
                "peek_block,settled_state_io"
            } else {
                "peek_block"
            }
            .into(),
            ..FakeGdb::default()
        };
        let mut bridge = NeoGeoBridge::new(gdb, GdbBridgeEnv::default(), "neogeo_aes").unwrap();
        let hello = bridge.hello().unwrap();
        let kinds = hello["memory_batch_capability"]["halt_kinds"]
            .as_array()
            .unwrap();
        assert!(kinds
            .iter()
            .any(|kind| kind == "debugger_stop_and_machine_pause"));
        assert_eq!(
            kinds.iter().any(|kind| kind == "settled_scheduler"),
            native_state_io
        );
    }
}

#[test]
fn native_batch_rejection_publishes_no_partial_result() {
    for system in ["neogeo_aes", "neogeo_mvs", "neogeo_cd"] {
        for bad in [
            "OK|2@1.5|30|0102",
            "OK|2@1.5|30|0102,zz",
            "OK|2@1.5|30|0102,ff,00",
        ] {
            let mut bridge = featured(system, &[bad, "OK|2@1.5|30|aabb,cc"]);
            let params = json!({"ranges":[
                {"memory_type":"ram","address":16,"length":2},
                {"memory_type":"ram","address":0,"length":1}
            ]});
            let rejected =
                bridge.handle_request(Request::new(901, "read_memory_batch", params.clone()));
            assert!(!rejected.ok && rejected.result.is_none(), "{system}: {bad}");
            let next = bridge.handle_request(Request::new(902, "read_memory_batch", params));
            assert!(next.ok, "{:?}", next.error);
            let value = next.result.unwrap();
            assert_eq!(value["reads"][0]["hex"], "aabb");
            assert_eq!(value["reads"][1]["hex"], "cc");
        }
    }
}

#[test]
fn unverified_pacing_transaction_retires_control() {
    for bad in [
        "broken",
        "E77",
        "1|1|1000|1.0|0|0|0.1;broken;1@2.0|9;1@2.0|9",
    ] {
        let mut bridge = featured("neogeo_aes", &[bad]);
        let reply = bridge.handle_request(Request::new(
            901,
            "execution_speed",
            json!({"mode":"limited","percent":50}),
        ));
        assert!(!reply.ok && reply.result.is_none(), "{bad}");
        assert!(bridge.backend_terminal(), "{bad}");
    }
}

#[test]
fn pacing_preserves_breakpoint_arriving_before_or_during_transaction() {
    for system in ["neogeo_aes", "neogeo_mvs", "neogeo_cd"] {
        for (pending_before, boundary_after) in
            [(true, "1@2.0|9"), (false, "1@2.0|9"), (false, "2@2.1|10")]
        {
            let transaction = format!(
                "1|1|1000|1.0|0|0|0.017734;2|1|500|1.0|0|0|0.017734;1@2.0|9;{boundary_after}"
            );
            let mut bridge = if pending_before {
                featured(system, &["BP:4", "BP:5", &transaction])
            } else {
                featured(system, &["BP:4", &transaction, "BP:5"])
            };
            let armed = bridge.handle_request(request(
                1,
                "set_breakpoint",
                json!({"kind":"exec","start":0x100,"end":0x100,"pause_on_hit":true}),
            ));
            assert_eq!(armed.result.unwrap()["id"], 1);
            let regs: Vec<u8> = (0..REG_NAMES.len() as u32)
                .flat_map(u32::to_le_bytes)
                .collect();
            bridge.gdb.async_after_send = Some((
                format!("qEmucap,setpacing,{}", hex::encode("limited|500")),
                format!("T05hwbreak:00010000;idx:4;seq:1;regs:{}", hex::encode(regs)),
            ));
            if pending_before {
                let (_, stop) = bridge.gdb.async_after_send.take().unwrap();
                bridge.gdb.async_packets.push_back(stop);
            }
            bridge.frozen = false;
            let value = bridge
                .execution_speed(&json!({"mode":"limited","percent":50}))
                .unwrap();
            assert_eq!(value["state"], "frozen", "{system}");
            assert_eq!(value["execution_speed"]["percent"], 50);
            let events = bridge
                .handle_request(request(2, "poll_events", json!({})))
                .result
                .unwrap();
            assert_eq!(events["events"].as_array().unwrap().len(), 1);
            let event = &events["events"][0];
            assert_eq!(event["id"], 1);
            assert_eq!(event["address"], 0x100);
            assert_eq!(event["rearmed"], true);
            assert!(bridge.gdb.replies.is_empty());
            assert!(bridge.gdb.async_packets.is_empty());
            assert!(!bridge
                .gdb
                .sent
                .iter()
                .any(|s| matches!(s.as_str(), "c" | "s" | "interrupt")));
        }
    }
}

#[test]
fn pacing_retires_control_when_the_concurrent_stop_cannot_be_attributed() {
    let mut bridge = featured(
        "neogeo_aes",
        &["1|1|1000|1.0|0|0|0.017734;2|1|500|1.0|0|0|0.017734;1@2.0|9;1@2.0|9"],
    );
    bridge.frozen = false;
    bridge.gdb.async_after_send = Some((
        format!("qEmucap,setpacing,{}", hex::encode("limited|500")),
        "T05hwbreak:00010000;idx:999;seq:1;".into(),
    ));
    assert!(bridge
        .execution_speed(&json!({"mode":"limited","percent":50}))
        .is_err());
    assert!(bridge.backend_terminal());
    let dispatched = bridge.gdb.sent.len();
    assert!(!bridge.handle_request(request(3, "resume", json!({}))).ok);
    assert_eq!(bridge.gdb.sent.len(), dispatched);
}

#[test]
fn batch_rejection_precedes_native_dispatch() {
    for system in ["neogeo_mvs", "neogeo_aes", "neogeo_cd"] {
        let mut bridge =
            NeoGeoBridge::new(FakeGdb::default(), GdbBridgeEnv::default(), system).unwrap();
        bridge.frozen = true;
        let before = bridge.gdb.sent.clone();
        let good = json!({"memory_type":"ram","address":0,"length":1});
        let invalid = [
            json!({"memory_type":"ram","address":0,"length":0}),
            json!({"memory_type":"ram","address":-1,"length":1}),
            json!({"memory_type":"ram","address":u64::MAX,"length":2}),
            json!({"memory_type":"ram","address":0,"length":65536}),
            json!({"memory_type":"device","address":0,"length":1}),
        ];
        let mut requests: Vec<Value> = invalid
            .into_iter()
            .map(|last| json!([good, last]))
            .collect();
        requests.push(json!([]));
        requests.push(Value::Array(vec![good; 65]));
        for ranges in requests {
            assert!(matches!(
                bridge.read_memory_batch(&json!({"ranges":ranges})),
                Err(BridgeError::BadParams(_))
            ));
            assert_eq!(bridge.gdb.sent, before);
            assert!(bridge.frozen);
        }
    }
}
