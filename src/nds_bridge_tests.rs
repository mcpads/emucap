use super::*;
use crate::gdb_rsp::GdbError;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct FakeGdb {
    replies: VecDeque<(String, String)>,
    calls: Vec<String>,
    nonblocking: VecDeque<String>,
    /// When set, `interrupt()` returns an error — models a core whose pause (SIGINT) fails.
    fail_interrupt: bool,
    /// When set, `recv_nonblocking()` returns an error — models a drain-stops socket failure.
    fail_nonblocking: bool,
    nonblocking_delay: usize,
    interrupts: usize,
    /// Stop packets that become readable only after the next continue packet. This models a
    /// breakpoint reached by resumed execution without pretending the stop existed beforehand.
    nonblocking_after_continue: VecDeque<String>,
}

impl FakeGdb {
    fn with(replies: &[(&str, &str)]) -> Self {
        Self {
            replies: replies
                .iter()
                .map(|(a, b)| ((*a).into(), (*b).into()))
                .collect(),
            ..Default::default()
        }
    }

    pub(super) fn from_pairs(replies: Vec<(String, String)>) -> Self {
        Self {
            replies: replies.into_iter().collect(),
            ..Default::default()
        }
    }
}

impl GdbTransport for FakeGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> Result<String, GdbError> {
        // Status reads pacing on every call; answer it outside the scripted exchange.
        if payload == "qEmucap,pacing"
            && self.replies.front().is_none_or(|(next, _)| next != payload)
        {
            return Ok("64,0,1,0".into());
        }
        if payload == "qEmucap,rateInfo"
            && self.replies.front().is_none_or(|(next, _)| next != payload)
        {
            return Ok("1;64,0,1,0".into());
        }
        self.calls.push(payload.into());
        let Some((expected, reply)) = self.replies.pop_front() else {
            return Err(GdbError::Emulator(format!(
                "unexpected fake GDB call: {payload}"
            )));
        };
        assert_eq!(payload, expected);
        Ok(reply)
    }

    fn send_no_reply(&mut self, payload: &str) -> Result<(), GdbError> {
        self.calls.push(payload.into());
        if payload == "c" || payload.starts_with("QEmucap,framestep:") {
            self.nonblocking
                .append(&mut self.nonblocking_after_continue);
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<String, GdbError> {
        self.interrupts += 1;
        if self.fail_interrupt {
            return Err(GdbError::Emulator("fake interrupt failure".into()));
        }
        // A real interrupt reads the next packet off the socket: a pending stop is consumed here
        // (the loss the pause fix drains first). Otherwise the stub answers our SIGINT (S02).
        Ok(self.nonblocking.pop_front().unwrap_or_else(|| "S02".into()))
    }

    fn recv_nonblocking(&mut self) -> Result<Option<String>, GdbError> {
        if self.fail_nonblocking {
            return Err(GdbError::Emulator("fake nonblocking failure".into()));
        }
        if self.nonblocking_delay > 0 {
            self.nonblocking_delay -= 1;
            return Ok(None);
        }
        Ok(self.nonblocking.pop_front())
    }
}

/// Build a 168-byte DeSmuME ARM `g` packet with the given r-registers and CPSR.
fn arm_regs_hex(regs: &[(usize, u32)], cpsr: u32) -> String {
    let mut bytes = vec![0u8; 168];
    for i in 0..16 {
        let value = regs
            .iter()
            .find(|(idx, _)| *idx == i)
            .map(|(_, v)| *v)
            .unwrap_or(0);
        bytes[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes[164..168].copy_from_slice(&cpsr.to_le_bytes());
    hex::encode(bytes)
}

fn bridge_arm9_only(replies: &[(&str, &str)]) -> NdsBridge<FakeGdb> {
    NdsBridge::new(FakeGdb::with(replies), None, GdbBridgeEnv::default())
}

#[test]
fn looks_like_stray_stop_distinguishes_stops_from_base64() {
    // 실 stop 패킷: 스샷/디스어셈 base64 응답으로 오독되면 padding 에러를 내던 것들.
    assert!(looks_like_stray_stop("S05")); // "S"+2hex(정확히 3자) — base64로 디코드 시 길이 3 → padding 에러
    assert!(looks_like_stray_stop("S00"));
    assert!(looks_like_stray_stop("T05thread:1;0d:0000;")); // T-stop은 ';'/':'를 포함(base64엔 없는 문자)
    assert!(looks_like_stray_stop("T0b20:0102;"));
    // 실 base64 응답(길고 [A-Za-z0-9+/=]만): S/T로 시작해도 stop으로 오분류하면 안 된다.
    assert!(!looks_like_stray_stop("SGVsbG8=")); // "S..."로 시작하는 base64
    assert!(!looks_like_stray_stop("TWFuIGlzIGRpc3Rpbmd1aXNoZWQ=")); // "T..."지만 ';'/':' 없음
    assert!(!looks_like_stray_stop("iVBORw0KGgoAAAANSUhEUg==")); // 일반 PNG base64
    assert!(!looks_like_stray_stop("S0")); // 짧지만 "S"+2hex 형식 아님
}

#[test]
fn hello_advertises_only_tier1_truths() {
    let mut bridge = NdsBridge::new(
        FakeGdb::with(&[("?", "S05")]),
        Some(FakeGdb::with(&[("?", "S05")])),
        GdbBridgeEnv {
            name: Some("nds".into()),
            ..Default::default()
        },
    );
    let response = bridge.handle_request(Request::new(1, "hello", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["adapter"], "desmume-nds-rust-gdb");
    assert_eq!(result["system"], "nds");
    assert_eq!(result["memory_types"], json!(["main", "arm9", "arm7"]));
    assert_eq!(result["breakpoint_kinds"][0]["kind"], "exec");
    assert_eq!(result["breakpoint_kinds"][0]["range_mode"], "exact");
    assert_eq!(result["breakpoint_kinds"][0]["snapshot"], false);
    assert_eq!(
        result["execution_limits"]["max_sync_advance_count"],
        crate::live::temporal::MAX_SYNC_ADVANCE_COUNT
    );
    assert_eq!(
        result["execution_limits"]["max_sync_operation_ms"],
        crate::live::temporal::MAX_SYNC_OPERATION_TIME.as_millis() as u64
    );

    let methods = result["methods"].as_array().unwrap();
    for wanted in [
        "read_memory",
        "get_state",
        "set_breakpoint",
        "poll_events",
        "step",
        "step_instructions",
        "screenshot",
        "set_input",
        "press_buttons",
        "save_state",
        "load_state",
        "disassemble",
        "call_stack",
        "reset",
    ] {
        assert!(methods.iter().any(|m| m == wanted), "missing {wanted}");
    }
    for forbidden in ["run_frames", "probe", "set_trace", "watch_register"] {
        assert!(
            !methods.iter().any(|m| m == forbidden),
            "should not advertise {forbidden}"
        );
    }

    let caps = &result["capability_notes"];
    assert_eq!(caps["screenshot"], true);
    assert_eq!(caps["input"], true);
    assert_eq!(caps["frame_step"], true);
    assert_eq!(caps["frame_step_clock"], "nds_vblank_start_complete");
    assert_eq!(caps["breakpoints"], true);
    assert_eq!(caps["state_restore"], true);
    assert_eq!(caps["disassemble"], true);
    assert_eq!(caps["call_stack"], true);
    assert_eq!(caps["step_units"], json!(["frames", "instructions"]));

    let contracts = &result["contracts"];
    assert_eq!(contracts["catalog"], crate::contracts::CATALOG_ID);
    assert_eq!(
        contracts["active_exceptions"],
        json!([
            "nds.execution.frame-step-vblank",
            "nds.call-stack.best-effort",
            "nds.input-hold.port-zero-only",
            "nds.input-pulse.constraints",
            "nds.input-touch.constraints"
        ])
    );
    assert!(contracts.get("authority").is_none());
    let advertised_methods: Vec<String> = methods
        .iter()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect();
    let contract_status = crate::contracts::validate_advertisement(
        &crate::contracts::advertisement_from_hello(&result),
        result["adapter"].as_str(),
        result["system"].as_str(),
        &advertised_methods,
    );
    assert_eq!(
        contract_status.state, "validated",
        "{:?}",
        contract_status.errors
    );
}

#[test]
fn frame_step_completes_on_exact_shared_vblank_count_without_queuing_its_own_stop() {
    let mut arm9 = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,framestepstatus", "completed:a,d,3,3"),
    ]);
    arm9.nonblocking_after_continue.push_back("S05".into());
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());

    let response =
        bridge.handle_request(Request::new(1, "step", json!({"frames": 3, "cpu": "arm9"})));
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["unit"], "frames");
    assert_eq!(result["count"], 3);
    assert_eq!(result["start_frame"], 10);
    assert_eq!(result["end_frame"], 13);
    assert_eq!(result["state"], "frozen");
    assert!(bridge.arm9.frozen);
    assert!(bridge.arm7.as_ref().unwrap().frozen);
    assert!(bridge.arm9.events.is_empty());
    assert_eq!(
        bridge.arm9.gdb.calls,
        vec![
            "?".to_string(),
            "QEmucap,framestep:3".to_string(),
            "qEmucap,framestepstatus".to_string(),
        ]
    );
}

#[test]
fn arm7_breakpoint_preempts_shared_frame_step_and_remains_reportable() {
    let arm9 = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,framestepstatus", "interrupted:20,21,4,1"),
    ]);
    let mut arm7 = FakeGdb::with(&[("?", "S05")]);
    arm7.nonblocking.push_back("S05".into());
    arm7.nonblocking_delay = 1;
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());

    let response = bridge.handle_request(Request::new(
        1,
        "step",
        json!({"unit":"frames", "count":4, "cpu":"both"}),
    ));
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["count"], 1);
    assert_eq!(result["requested"], 4);
    assert_eq!(result["stop_cpu"], "arm7");
    assert_eq!(bridge.arm7.as_ref().unwrap().events.len(), 1);
    assert_eq!(bridge.arm7.as_ref().unwrap().events[0]["cpu"], "arm7");
}

#[test]
fn frame_step_requires_both_stop_channels_and_rejects_secondary_cpu_scope() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let missing_arm7 =
        bridge.handle_request(Request::new(1, "step", json!({"unit":"frames", "count":1})));
    assert!(!missing_arm7.ok);
    assert!(missing_arm7
        .error
        .unwrap()
        .message
        .contains("requires both ARM9 and ARM7"));

    let mut bridge = NdsBridge::new(
        FakeGdb::with(&[("?", "S05")]),
        Some(FakeGdb::with(&[("?", "S05")])),
        GdbBridgeEnv::default(),
    );
    let per_cpu = bridge.handle_request(Request::new(
        2,
        "step",
        json!({"unit":"frames", "count":1, "cpu":"arm7"}),
    ));
    assert!(!per_cpu.ok);
    assert_eq!(per_cpu.error.unwrap().kind, "bad_params");
}

#[test]
fn hello_omits_arm7_memory_type_when_arm7_absent() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response = bridge.handle_request(Request::new(1, "hello", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["memory_types"], json!(["main", "arm9"]));
    assert_eq!(result["cpus"], json!(["arm9"]));
}

#[test]
fn read_memory_maps_main_region_to_absolute_arm9_address() {
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("m2000000,4", "deadbeef")]);
    let response = bridge.handle_request(Request::new(
        2,
        "read_memory",
        json!({"memory_type": "main", "address": 0, "length": 4}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["hex"], "deadbeef");
    assert_eq!(result["cpu"], "arm9");
}

#[test]
fn write_memory_sends_m_packet_on_routed_cpu() {
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("M2000000,2:aabb", "OK")]);
    let response = bridge.handle_request(Request::new(
        3,
        "write_memory",
        json!({"memory_type": "main", "address": "0x0", "hex": "aabb"}),
    ));
    assert_eq!(response.result.unwrap()["written"], 2);
}

#[test]
fn get_state_decodes_arm_register_packet_little_endian() {
    let regs = arm_regs_hex(
        &[
            (0, 0x0000_0011),
            (13, 0x0380_0000),
            (14, 0x0200_1000),
            (15, 0x0200_0800),
        ],
        0x6000_00DF,
    );
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("g", &regs)]);
    let response = bridge.handle_request(Request::new(4, "get_state", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["cpu"], "arm9");
    let state = &result["state"];
    assert_eq!(state["cpu.r0"], 0x11);
    assert_eq!(state["cpu.r15"], 0x0200_0800);
    assert_eq!(state["cpu.pc"], 0x0200_0800);
    assert_eq!(state["cpu.sp"], 0x0380_0000);
    assert_eq!(state["cpu.lr"], 0x0200_1000);
    assert_eq!(state["cpu.cpsr"], 0x6000_00DF);
}

#[test]
fn set_breakpoint_sends_z0_and_tracks_id() {
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("Z0,2000100,4", "OK")]);
    let set = bridge.handle_request(Request::new(
        5,
        "set_breakpoint",
        json!({"memory_type": "main", "address": 0x100}),
    ));
    let set = set.result.unwrap();
    assert_eq!(set["id"], 1);
    assert_eq!(set["address"], 0x0200_0100);
    assert_eq!(set["cpu"], "arm9");

    let list = bridge.handle_request(Request::new(6, "list_breakpoints", json!({})));
    assert_eq!(
        list.result.unwrap()["breakpoints"],
        json!([{
            "id": 1,
            "cpu": "arm9",
            "kind": "exec",
            "address": 0x0200_0100,
            "hardware": false,
        }])
    );
}

#[test]
fn arm7_memory_type_routes_to_arm7_connection() {
    // ARM9 only handles the handshake; the read must land on the ARM7 stub.
    let arm9 = FakeGdb::with(&[("?", "S05")]);
    let arm7 = FakeGdb::with(&[("?", "S05"), ("m3800000,4", "cafef00d")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        7,
        "read_memory",
        json!({"memory_type": "arm7", "address": 0x0380_0000, "length": 4}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["hex"], "cafef00d");
    assert_eq!(result["cpu"], "arm7");
    // ARM9 stub saw only the handshake.
    assert_eq!(bridge.arm9.gdb.calls, vec!["?".to_string()]);
}

#[test]
fn arm7_memory_type_errors_when_arm7_not_attached() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response = bridge.handle_request(Request::new(
        8,
        "read_memory",
        json!({"memory_type": "arm7", "address": 0, "length": 4}),
    ));
    assert!(!response.ok);
    assert!(response.error.unwrap().message.contains("ARM7"));
}

#[test]
fn step_instructions_single_steps_then_reports_pc() {
    let regs = arm_regs_hex(&[(15, 0x0200_0004)], 0);
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("s", "S05"), ("g", &regs)]);
    let response = bridge.handle_request(Request::new(9, "step_instructions", json!({"count": 1})));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["unit"], "instructions");
    assert_eq!(result["count"], 1);
    assert_eq!(result["pc"], 0x0200_0004);
    assert_eq!(
        bridge
            .arm9
            .gdb
            .calls
            .iter()
            .filter(|c| c.as_str() == "s")
            .count(),
        1
    );
}

#[test]
fn negotiated_instruction_steps_require_decoder_evidence_on_every_acknowledgement() {
    let mut bridge = bridge_arm9_only(&[
        ("?", "S05"),
        ("s", "T05emucap:dispatch,0,1,0,2000000,4,e2800001,;"),
        ("s", "S05"),
    ]);
    bridge.instruction_stops = true;
    let response = bridge.handle_request(Request::new(9, "step_instructions", json!({"count": 3})));
    assert!(response
        .error
        .unwrap()
        .message
        .contains("after 1 verified steps"));
    assert_eq!(
        bridge
            .arm9
            .gdb
            .calls
            .iter()
            .filter(|call| *call == "s")
            .count(),
        2
    );
}

#[test]
fn step_instructions_rejects_over_sync_cap_before_backend_calls() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    bridge.arm9.gdb.calls.clear();
    let response = bridge.handle_request(Request::new(
        9,
        "step_instructions",
        json!({"count": crate::live::temporal::MAX_SYNC_ADVANCE_COUNT + 1}),
    ));

    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
    assert!(bridge.arm9.gdb.calls.is_empty());
}

#[test]
fn step_method_treats_frames_with_instructions_unit_as_instruction_count() {
    // Older hosts may send `{frames:N, unit:"instructions"}` to wire `step`.
    // That must run as an instruction step, not be rejected as a frame step.
    let regs = arm_regs_hex(&[(15, 0x0200_0008)], 0);
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("s", "S05"), ("g", &regs)]);
    let response = bridge.handle_request(Request::new(
        9,
        "step",
        json!({"frames": 1, "unit": "instructions"}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["count"], 1);
    assert_eq!(
        bridge
            .arm9
            .gdb
            .calls
            .iter()
            .filter(|c| c.as_str() == "s")
            .count(),
        1
    );
}

#[test]
fn is_interrupt_stop_matches_sigint_only() {
    assert!(is_interrupt_stop("S02")); // SIGINT = our pause
    assert!(is_interrupt_stop("T02thread:1;")); // T-form SIGINT
    assert!(!is_interrupt_stop("S05")); // SIGTRAP = breakpoint, reportable
    assert!(!is_interrupt_stop("T05thread:1;"));
    assert!(!is_interrupt_stop("OK"));
}

#[test]
fn note_stop_drops_sigint_keeps_sigtrap() {
    // with_frozen pauses on every data command; those SIGINT (S02) stops must not flood the
    // poll_events queue and bury a real breakpoint hit (S05).
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    bridge.arm9.note_stop("S02".into());
    assert!(
        bridge.arm9.events.is_empty(),
        "SIGINT (S02) must not enter the event queue"
    );
    bridge.arm9.note_stop("S05".into());
    assert_eq!(
        bridge.arm9.events.len(),
        1,
        "SIGTRAP (S05) breakpoint stop must be reported"
    );
}

#[test]
fn reset_while_running_halts_core_without_resuming() {
    // reset's contract is state:"frozen" — it must leave the core actually halted. If ARM9 is
    // running, reset must NOT resume it (send_cmd's with_frozen would) while still claiming
    // frozen; that mismatch sends the next command to a running stub and desyncs. Assert no `c`
    // (resume) is emitted and the reported state matches reality.
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("QEmucap,reset", "OK")]);
    bridge.arm9.frozen = false; // simulate a running core (e.g. HITL resume-both)
    let response = bridge.handle_request(Request::new(9, "reset", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["state"], "frozen");
    assert!(
        bridge.arm9.frozen,
        "ARM9 must actually be halted after reset"
    );
    assert!(
        !bridge.arm9.gdb.calls.iter().any(|c| c == "c"),
        "reset must not resume the core; calls = {:?}",
        bridge.arm9.gdb.calls
    );
}

#[test]
fn reset_while_both_running_stops_scheduler_through_arm9_only() {
    let arm9 = FakeGdb::with(&[("?", "S05"), ("QEmucap,reset", "OK")]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    bridge.arm9.frozen = false;
    bridge.arm7.as_mut().unwrap().frozen = false;

    let response = bridge.handle_request(Request::new(9, "reset", json!({})));
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(response.result.unwrap()["state"], "frozen");
    assert!(bridge.arm9.frozen);
    let arm7 = bridge.arm7.as_ref().unwrap();
    assert!(arm7.frozen);
    assert_eq!(
        arm7.gdb.calls,
        vec!["?".to_string()],
        "global reset must not issue a second-core interrupt"
    );
}

#[test]
fn reset_from_frozen_completes_without_resuming() {
    // The normal path (already frozen) must still work and never emit a resume.
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("QEmucap,reset", "OK")]);
    let response = bridge.handle_request(Request::new(9, "reset", json!({})));
    assert_eq!(response.result.unwrap()["state"], "frozen");
    assert!(bridge.arm9.frozen);
    assert!(!bridge.arm9.gdb.calls.iter().any(|c| c == "c"));
}

#[test]
fn read_memory_rejects_out_of_range_main_offset() {
    // main is 4 MB; without the bound, route() wraps a past-the-end offset into unrelated DS bus
    // space via absolute addressing. Reject instead.
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let r = bridge.handle_request(Request::new(
        1,
        "read_memory",
        json!({"memory_type": "main", "address": 0x0040_0000, "length": 4}),
    ));
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().kind, "bad_params");
}

#[test]
fn read_memory_rejects_length_over_cap() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let r = bridge.handle_request(Request::new(
        1,
        "read_memory",
        json!({"memory_type": "arm9", "address": 0, "length": 0x30_0000}),
    ));
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().kind, "bad_params");
}

#[test]
fn read_memory_accepts_in_range_main() {
    // main+0 for 4 bytes maps to the ARM9 bus at 0x0200_0000 and reaches the stub.
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("m2000000,4", "aabbccdd")]);
    let r = bridge.handle_request(Request::new(
        1,
        "read_memory",
        json!({"memory_type": "main", "address": 0, "length": 4}),
    ));
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.result.unwrap()["hex"], "aabbccdd");
}

#[test]
fn pending_breakpoint_stop_survives_a_data_command() {
    // Scope: a breakpoint hits while the bridge still believes the core is running; the data
    // command's with_frozen pause must not swallow the pending S05, so poll_events still reports
    // it. Register/state correctness at the stop is out of scope here — the fake stub's `g` reply
    // is static and can't model the core advancing past the breakpoint; the live core owns
    // that transition.
    let regs = arm_regs_hex(&[(15, 0x0200_0000)], 0);
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("g", &regs)]);
    bridge.arm9.frozen = false; // bridge believes the core is running
    bridge.arm9.gdb.nonblocking.push_back("S05".into()); // a breakpoint hit is pending
    let _ = bridge.handle_request(Request::new(1, "get_state", json!({})));
    let events = bridge
        .handle_request(Request::new(2, "poll_events", json!({})))
        .result
        .unwrap();
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["signal"] == "05"),
        "pending breakpoint hit was lost: {events:?}"
    );
}

#[test]
fn poll_events_bad_filter_does_not_drop_buffered_hit() {
    // A malformed `breakpoint_id` filter must be rejected BEFORE poll_events drains the stop
    // sockets or `mem::take`s the queues: otherwise the `?` early-return drops every just-drained
    // and previously-held event forever. Here a breakpoint hit is already buffered; a bad filter
    // must error without consuming it, and the hit must surface on the next valid poll.
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    bridge.events.push(json!({
        "type": "breakpoint_hit",
        "signal": "05",
        "id": 7,
    }));
    let bad = bridge.handle_request(Request::new(
        1,
        "poll_events",
        json!({"breakpoint_id": "abc"}),
    ));
    assert!(!bad.ok, "malformed breakpoint_id must be rejected");
    assert_eq!(bad.error.unwrap().kind, "bad_params");
    let good = bridge
        .handle_request(Request::new(2, "poll_events", json!({})))
        .result
        .unwrap();
    assert!(
        good["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == 7 && e["signal"] == "05"),
        "buffered breakpoint hit was lost by the bad-filter poll: {good:?}"
    );
}

#[test]
fn pending_breakpoint_stop_leaves_core_halted_after_data_command() {
    // A real exec-breakpoint stop (S05) is pending on the socket while the bridge still believes
    // the core is running. A data command's with_frozen pause drains that stop (preserving the
    // event) but must NOT auto-resume past it: the bridge only caused the pause when it injected
    // an interrupt, not when a real stop was drained. So the core stays halted, no `c` is sent,
    // and enrichment reads the true stopped PC (0x0200_0000) — matching the exec breakpoint.
    let regs = arm_regs_hex(&[(15, 0x0200_0000)], 0);
    let mut bridge = bridge_arm9_only(&[
        ("?", "S05"),
        ("Z0,2000000,4", "OK"),
        ("g", &regs),
        ("g", &regs), // enrich_event re-reads regs at poll time
    ]);
    let set = bridge.handle_request(Request::new(
        1,
        "set_breakpoint",
        json!({"cpu": "arm9", "address": "0x2000000", "kind": "exec"}),
    ));
    let bp_id = set.result.unwrap()["id"].as_u64().unwrap();
    bridge.arm9.frozen = false; // bridge believes the core is running
    bridge.arm9.gdb.nonblocking.push_back("S05".into()); // a breakpoint hit is pending

    let _ = bridge.handle_request(Request::new(2, "get_state", json!({})));
    assert!(
        bridge.arm9.frozen,
        "core must stay halted at the breakpoint, not be resumed past it"
    );
    assert!(
        !bridge.arm9.gdb.calls.iter().any(|c| c == "c"),
        "no continue may be sent after draining a real breakpoint stop: {:?}",
        bridge.arm9.gdb.calls
    );

    let events = bridge
        .handle_request(Request::new(3, "poll_events", json!({})))
        .result
        .unwrap();
    let arr = events["events"].as_array().unwrap();
    let hit = arr
        .iter()
        .find(|e| e["signal"] == "05")
        .expect("pending breakpoint hit was lost");
    // State stays consistent: the halted PC still matches the breakpoint, so it is attributed.
    assert_eq!(hit["type"], "breakpoint_hit");
    assert_eq!(hit["breakpoint_id"], bp_id);
    assert_eq!(hit["address"], 0x0200_0000);
}

#[test]
fn data_command_resumes_running_core_when_no_stop_was_pending() {
    // Non-regression for the pause-fix: when the bridge itself injects the pause (no real stop
    // is pending), with_frozen must still resume the core afterwards so it keeps running.
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("m2000000,4", "aabbccdd")]);
    bridge.arm9.frozen = false; // running, nothing pending
    let r = bridge.handle_request(Request::new(
        1,
        "read_memory",
        json!({"memory_type": "main", "address": 0, "length": 4}),
    ));
    assert!(r.ok, "{:?}", r.error);
    assert!(
        !bridge.arm9.frozen,
        "core the bridge paused itself must be resumed back to running"
    );
    assert!(
        bridge.arm9.gdb.calls.iter().any(|c| c == "c"),
        "a bridge-injected pause must be undone with a continue: {:?}",
        bridge.arm9.gdb.calls
    );
}

#[test]
fn unsupported_method_returns_unsupported_error_kind() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    for method in ["run_frames", "probe", "set_trace", "watch_register"] {
        let response = bridge.handle_request(Request::new(10, method, json!({})));
        assert!(!response.ok, "{method} should fail");
        let error = response.error.unwrap();
        assert_eq!(error.kind, "unsupported", "{method} kind");
        assert!(error.message.contains("unsupported on nds"), "{method} msg");
    }
}

#[test]
fn screenshot_sends_query_and_returns_png_base64() {
    let png = b"\x89PNG\r\n\x1a\nDESMUME-TEST-BYTES";
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("qEmucap,ss", b64.as_str())]);
    let response = bridge.handle_request(Request::new(1, "screenshot", json!({})));
    assert!(response.ok, "screenshot failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["png_base64"], b64);
    assert_eq!(result["format"], "png");
    assert_eq!(result["width"], 256);
    assert_eq!(result["height"], 384);
    assert!(bridge.arm9.gdb.calls.iter().any(|c| c == "qEmucap,ss"));
}

#[test]
fn screenshot_rejects_non_png_reply() {
    let b64 = base64::engine::general_purpose::STANDARD.encode(b"not a png");
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("qEmucap,ss", b64.as_str())]);
    let response = bridge.handle_request(Request::new(1, "screenshot", json!({})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "emulator_error");
}

#[test]
fn set_input_sends_mask_for_a_and_b() {
    // a=bit0, b=bit1 -> 0b11 = 0x3
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("QEmucap,input:3", "OK")]);
    let response =
        bridge.handle_request(Request::new(1, "set_input", json!({"buttons": ["a", "b"]})));
    assert!(response.ok, "set_input failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["buttons"], json!(["a", "b"]));
    assert_eq!(result["cpu"], "arm9");
}

#[test]
fn set_input_maps_shoulder_and_dpad_bits() {
    // left=bit5 (0x20), r shoulder=bit8 (0x100), start=bit3 (0x8) -> 0x128
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("QEmucap,input:128", "OK")]);
    let response = bridge.handle_request(Request::new(
        1,
        "set_input",
        json!({"buttons": ["left", "r", "start"]}),
    ));
    assert!(response.ok, "set_input failed: {:?}", response.error);
}

#[test]
fn set_input_empty_releases_with_zero_mask() {
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("QEmucap,input:0", "OK")]);
    let response = bridge.handle_request(Request::new(1, "set_input", json!({"buttons": []})));
    assert!(response.ok, "release failed: {:?}", response.error);
}

#[test]
fn zero_remaining_override_is_reported_as_native_input() {
    assert_eq!(
        override_status_json(Some(0)),
        json!({
            "observable": true,
            "engaged": false,
            "mode": "native",
            "remaining_frames": 0,
        })
    );
}

#[test]
fn input_methods_reject_nonzero_port_before_gdb_mutation() {
    for (method, params) in [
        ("set_input", json!({"port": 1, "buttons": ["a"]})),
        (
            "press_buttons",
            json!({"port": 1, "buttons": ["a"], "frames": 1}),
        ),
        ("touch", json!({"port": 1, "x": 10, "y": 20})),
    ] {
        let mut bridge = bridge_arm9_only(&[("?", "S05")]);
        let response = bridge.handle_request(Request::new(1, method, params));
        assert!(!response.ok, "{method} must reject port 1");
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert_eq!(
            bridge.arm9.gdb.calls,
            ["?"],
            "{method} mutated the emulator before rejecting the port"
        );
    }
}

#[test]
fn press_buttons_encodes_mask_and_frames() {
    // a=bit0 -> mask 1, frames 3 -> "QEmucap,input:1,3"
    let mut bridge = bridge_arm9_only(&[
        ("?", "S05"),
        ("QEmucap,input:1,3", "OK"),
        ("qEmucap,inputstatus", "2"),
        ("qEmucap,inputstatus", "0"),
    ]);
    let response = bridge.handle_request(Request::new(
        1,
        "press_buttons",
        json!({"buttons": ["a"], "frames": 3}),
    ));
    assert!(response.ok, "press failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["frames"], 3);
    assert_eq!(result["frames_elapsed"], 3);
    assert_eq!(result["buttons"], json!(["a"]));
    assert_eq!(result["override_engaged"], false);
    assert!(!bridge.arm9.frozen, "frozen press must atomically resume");
}

#[test]
fn press_buttons_requires_a_button() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response = bridge.handle_request(Request::new(1, "press_buttons", json!({"buttons": []})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
}

#[test]
fn unknown_button_is_rejected() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response =
        bridge.handle_request(Request::new(1, "set_input", json!({"buttons": ["turbo"]})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
}

#[test]
fn touch_sends_hex_coords() {
    // x=128 (0x80), y=96 (0x60), no frames -> hold "QEmucap,touch:80,60"
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("QEmucap,touch:80,60", "OK")]);
    let response = bridge.handle_request(Request::new(1, "touch", json!({"x": 128, "y": 96})));
    assert!(response.ok, "touch failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["x"], 128);
    assert_eq!(result["y"], 96);
}

#[test]
fn touch_with_frames_is_a_tap() {
    // x=10 (0xa), y=20 (0x14), frames=5 -> "QEmucap,touch:a,14,5"
    let mut bridge = bridge_arm9_only(&[
        ("?", "S05"),
        ("QEmucap,touch:a,14,5", "OK"),
        ("qEmucap,touchstatus", "0"),
    ]);
    let response = bridge.handle_request(Request::new(
        1,
        "touch",
        json!({"x": 10, "y": 20, "frames": 5}),
    ));
    assert!(response.ok, "touch failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["frames"], 5);
    assert_eq!(result["override_engaged"], false);
}

#[test]
fn timed_input_interruption_releases_override_before_reply() {
    let mut bridge = bridge_arm9_only(&[
        ("?", "S05"),
        ("QEmucap,input:1,3", "OK"),
        ("qEmucap,inputstatus", "2"),
        ("QEmucap,input:0", "OK"),
    ]);
    // The request starts frozen, arms input, then resumes. A real stop waiting at the first
    // terminal-status poll must halt the core and force a release before interrupted returns.
    bridge
        .arm9
        .gdb
        .nonblocking_after_continue
        .push_back("S05".into());
    let response = bridge.handle_request(Request::new(
        1,
        "press_buttons",
        json!({"buttons": ["a"], "frames": 3}),
    ));
    assert!(
        response.ok,
        "interruption should be a terminal result: {:?}",
        response.error
    );
    let result = response.result.unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["reason"], "breakpoint");
    assert_eq!(result["frames_elapsed"], 1);
    assert_eq!(result["override_engaged"], false);
    assert!(bridge.arm9.frozen);
    assert!(bridge
        .arm9
        .gdb
        .calls
        .iter()
        .any(|call| call == "QEmucap,input:0"));
}

#[test]
fn timed_input_release_and_stop_same_poll_reports_interrupted() {
    let mut bridge = bridge_arm9_only(&[
        ("?", "S05"),
        ("QEmucap,input:1,3", "OK"),
        ("qEmucap,inputstatus", "0"),
        ("QEmucap,input:0", "OK"),
    ]);
    bridge
        .arm9
        .gdb
        .nonblocking_after_continue
        .push_back("S05".into());

    let response = bridge.handle_request(Request::new(
        1,
        "press_buttons",
        json!({"buttons": ["a"], "frames": 3}),
    ));

    assert!(response.ok, "same-frame stop is a terminal interruption");
    let result = response.result.unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["frames_elapsed"], 3);
    assert_eq!(result["state"], "frozen");
    assert_eq!(result["override_engaged"], false);
    assert!(bridge.arm9.frozen);
}

#[test]
fn timed_input_over_sync_bound_is_rejected_before_arming() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response = bridge.handle_request(Request::new(
        1,
        "press_buttons",
        json!({"buttons": ["a"], "frames": MAX_SYNC_TIMED_INPUT_FRAMES + 1}),
    ));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
    assert!(!bridge
        .arm9
        .gdb
        .calls
        .iter()
        .any(|call| call.starts_with("QEmucap,input:")));
}

#[test]
fn touch_release_lifts() {
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("QEmucap,touch:release", "OK")]);
    let response = bridge.handle_request(Request::new(1, "touch", json!({"release": true})));
    assert!(response.ok, "touch release failed: {:?}", response.error);
    assert_eq!(response.result.unwrap()["released"], true);
}

#[test]
fn touch_out_of_range_is_rejected() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response = bridge.handle_request(Request::new(1, "touch", json!({"x": 300, "y": 96})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
}

#[test]
fn touch_requires_coords() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response = bridge.handle_request(Request::new(1, "touch", json!({"y": 96})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
}

#[test]
fn unknown_method_uses_unknown_method_kind() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response = bridge.handle_request(Request::new(11, "not_a_method", json!({})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "unknown_method");
}

#[test]
fn write_memory_accepts_desmume_empty_reply() {
    // DeSmuME performs the write but answers `M` with an empty packet, not "OK".
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("M2100000,4:deadbeef", "")]);
    let response = bridge.handle_request(Request::new(
        1,
        "write_memory",
        json!({"memory_type": "main", "address": 0x100000, "hex": "deadbeef"}),
    ));
    assert!(
        response.ok,
        "empty M reply is success: {:?}",
        response.error
    );
    assert_eq!(response.result.unwrap()["written"], json!(4));
}

#[test]
fn write_memory_rejects_error_reply() {
    // A real error code (bad address) is still an error, not silently accepted.
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("M2100000,4:deadbeef", "E02")]);
    let response = bridge.handle_request(Request::new(
        1,
        "write_memory",
        json!({"memory_type": "main", "address": 0x100000, "hex": "deadbeef"}),
    ));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "emulator_error");
}

#[test]
fn resume_uses_one_arm9_packet_and_marks_the_shared_scheduler_running() {
    // One ARM9 `c` packet resumes DeSmuME's global scheduler. The fork synchronizes ARM7's stub
    // state without requiring a second packet, so both bridge-visible CPU states must change.
    let mut bridge = NdsBridge::new(
        FakeGdb::with(&[("?", "S05")]),
        Some(FakeGdb::with(&[("?", "S05")])),
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(1, "resume", json!({})));
    assert!(response.ok);
    let cpus = response.result.unwrap()["cpus"].clone();
    assert_eq!(cpus.get("arm9").and_then(|v| v.as_str()), Some("running"));
    assert_eq!(cpus.get("arm7").and_then(|v| v.as_str()), Some("running"));
    assert_eq!(
        bridge.arm7.as_ref().unwrap().gdb.calls,
        vec!["?".to_string()],
        "the sibling endpoint must not receive a second continue packet"
    );
}

#[test]
fn pause_uses_one_arm9_interrupt_and_marks_the_shared_scheduler_frozen() {
    // Pausing ARM9 stops global execution. The fork silently synchronizes ARM7's stub state, and
    // the bridge must not send a second interrupt that cannot run after the scheduler has stopped.
    let mut bridge = NdsBridge::new(
        FakeGdb::with(&[("?", "S05")]),
        Some(FakeGdb::with(&[("?", "S05")])),
        GdbBridgeEnv::default(),
    );
    bridge.arm9.frozen = false;
    bridge.arm7.as_mut().unwrap().frozen = false;
    let response = bridge.handle_request(Request::new(1, "pause", json!({})));
    assert!(response.ok, "{:?}", response.error);
    let cpus = response.result.unwrap()["cpus"].clone();
    assert_eq!(cpus.get("arm9").and_then(Value::as_str), Some("frozen"));
    assert_eq!(cpus.get("arm7").and_then(Value::as_str), Some("frozen"));
    assert!(bridge.arm9.frozen);
    let arm7 = bridge.arm7.as_ref().unwrap();
    assert!(arm7.frozen);
    assert_eq!(
        arm7.gdb.calls,
        vec!["?".to_string()],
        "the sibling endpoint must not receive a second interrupt"
    );

    let status = bridge
        .handle_request(Request::new(2, "status", json!({})))
        .result
        .unwrap();
    assert_eq!(status["state"], "frozen");
    assert_eq!(status["cpus"]["arm7"]["state"], "frozen");
}

#[test]
fn pause_drains_a_sibling_breakpoint_before_issuing_an_interrupt() {
    // ARM7 can hit a breakpoint between requests. Its stop packet proves the shared scheduler is
    // already frozen; a second ARM9 interrupt would wait forever on a stopped target.
    let arm9 = FakeGdb::with(&[("?", "S05")]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    bridge.arm9.frozen = false;
    let arm7 = bridge.arm7.as_mut().unwrap();
    arm7.frozen = false;
    arm7.gdb
        .nonblocking
        .push_back("T05hwbreak:03800000;".into());

    let response = bridge.handle_request(Request::new(3, "pause", json!({})));
    assert!(response.ok, "{:?}", response.error);
    assert!(bridge.arm9.frozen);
    let arm7 = bridge.arm7.as_ref().unwrap();
    assert!(arm7.frozen);
    assert_eq!(
        bridge.arm9.gdb.interrupts, 0,
        "an already-stopped scheduler must not receive another interrupt"
    );
    assert_eq!(arm7.events.len(), 1, "the ARM7 breakpoint must be retained");
}

#[test]
fn resume_drains_a_sibling_breakpoint_then_restarts_the_scheduler_once() {
    let arm9 = FakeGdb::with(&[("?", "S05")]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    bridge.arm9.frozen = false;
    let arm7 = bridge.arm7.as_mut().unwrap();
    arm7.frozen = false;
    arm7.gdb
        .nonblocking
        .push_back("T05hwbreak:03800000;".into());

    let response = bridge.handle_request(Request::new(4, "resume", json!({})));
    assert!(response.ok, "{:?}", response.error);
    assert!(!bridge.arm9.frozen);
    let arm7 = bridge.arm7.as_ref().unwrap();
    assert!(!arm7.frozen);
    assert_eq!(
        bridge
            .arm9
            .gdb
            .calls
            .iter()
            .filter(|call| call.as_str() == "c")
            .count(),
        1
    );
    assert_eq!(arm7.events.len(), 1, "the ARM7 breakpoint must be retained");
}

#[test]
fn resume_both_is_a_single_packet_shared_scheduler_alias() {
    let mut bridge = NdsBridge::new(
        FakeGdb::with(&[("?", "S05")]),
        Some(FakeGdb::with(&[("?", "S05")])),
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(1, "resume", json!({"cpu": "both"})));
    assert!(response.ok);
    let cpus = response.result.unwrap()["cpus"].clone();
    assert_eq!(cpus.get("arm9").and_then(|v| v.as_str()), Some("running"));
    assert_eq!(cpus.get("arm7").and_then(|v| v.as_str()), Some("running"));
    assert_eq!(
        bridge.arm7.as_ref().unwrap().gdb.calls,
        vec!["?".to_string()]
    );
}

#[test]
fn save_state_sends_hex_encoded_savestate_command() {
    let path = "/tmp/s.dsv";
    let cmd = format!("QEmucap,savestate:{}", hex::encode(path));
    let mut bridge = bridge_arm9_only(&[("?", "S05"), (cmd.as_str(), "OK")]);
    let response = bridge.handle_request(Request::new(1, "save_state", json!({ "path": path })));
    assert!(response.ok, "save_state failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["path"], path);
    assert_eq!(result["status"], "completed");
    assert!(bridge.arm9.gdb.calls.iter().any(|c| c == &cmd));
}

#[test]
fn reset_sends_reset_command_and_reports_frozen() {
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("QEmucap,reset", "OK")]);
    let response = bridge.handle_request(Request::new(1, "reset", json!({})));
    assert!(response.ok, "reset failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["state"], "frozen");
    assert!(bridge.arm9.gdb.calls.iter().any(|c| c == "QEmucap,reset"));
}

#[test]
fn load_state_sends_hex_encoded_loadstate_command() {
    let path = "/tmp/s.dsv";
    let cmd = format!("QEmucap,loadstate:{}", hex::encode(path));
    let mut bridge = bridge_arm9_only(&[("?", "S05"), (cmd.as_str(), "OK")]);
    let response = bridge.handle_request(Request::new(1, "load_state", json!({ "path": path })));
    assert!(response.ok, "load_state failed: {:?}", response.error);
    assert_eq!(response.result.unwrap()["status"], "completed");
}

#[test]
fn save_state_surfaces_emulator_error_on_e01() {
    let path = "/bad/s.dsv";
    let cmd = format!("QEmucap,savestate:{}", hex::encode(path));
    let mut bridge = bridge_arm9_only(&[("?", "S05"), (cmd.as_str(), "E01")]);
    let response = bridge.handle_request(Request::new(1, "save_state", json!({ "path": path })));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "emulator_error");
}

#[test]
fn disassemble_sends_query_and_parses_little_endian_bytes() {
    // Fork emits "<addr>|<opcode-value-hex>|<text>" per line, base64-encoded.
    let block = "2000000|e3a00001|mov r0, #1\n2000004|e12fff1e|bx lr\n";
    let b64 = base64::engine::general_purpose::STANDARD.encode(block);
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("qEmucap,disasm:2000000,2", b64.as_str())]);
    let response = bridge.handle_request(Request::new(
        1,
        "disassemble",
        json!({ "address": 0x0200_0000u64, "count": 2 }),
    ));
    assert!(response.ok, "disassemble failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["cpu"], "arm9");
    let insns = result["instructions"].as_array().unwrap();
    assert_eq!(insns.len(), 2);
    assert_eq!(insns[0]["addr"], 0x0200_0000u64);
    assert_eq!(insns[0]["text"], "mov r0, #1");
    // e3a00001 in memory is little-endian: 01 00 a0 e3.
    assert_eq!(insns[0]["bytes"], "0100a0e3");
    assert_eq!(insns[1]["addr"], 0x0200_0004u64);
    assert_eq!(insns[1]["text"], "bx lr");
    assert_eq!(insns[1]["bytes"], "1eff2fe1");
}

#[test]
fn disassemble_passes_thumb_mode_to_fork() {
    let block = "2000000|2001|movs r0, #1\n";
    let b64 = base64::engine::general_purpose::STANDARD.encode(block);
    let mut bridge =
        bridge_arm9_only(&[("?", "S05"), ("qEmucap,disasm:2000000,1,t", b64.as_str())]);
    let response = bridge.handle_request(Request::new(
        1,
        "disassemble",
        json!({ "address": 0x0200_0000u64, "count": 1, "mode": "thumb" }),
    ));
    assert!(
        response.ok,
        "disassemble thumb failed: {:?}",
        response.error
    );
    let result = response.result.unwrap();
    assert_eq!(result["mode"], "thumb");
    // 2001 in memory little-endian: 01 20.
    assert_eq!(result["instructions"][0]["bytes"], "0120");
}

#[test]
fn call_stack_walks_lr_then_fp_chain_over_g_and_m() {
    // pc/lr in main RAM (code region); sp/fp in WRAM. One valid frame-pointer frame,
    // then a saved lr outside code space terminates the walk.
    let regs = arm_regs_hex(
        &[
            (11, 0x0300_0100), // fp
            (13, 0x0300_0000), // sp (stack top)
            (14, 0x0200_0200), // lr
            (15, 0x0200_0100), // pc
        ],
        0,
    );
    let mut bridge = bridge_arm9_only(&[
        ("?", "S05"),
        ("g", &regs),
        // iter 1: [fp-4]=saved lr=0x02000300, [fp-12]=saved fp=0x03000200
        ("m30000fc,4", "00030002"),
        ("m30000f4,4", "00020003"),
        // iter 2: [fp-4]=saved lr=0 (out of code region -> stop), [fp-12]=0
        ("m30001fc,4", "00000000"),
        ("m30001f4,4", "00000000"),
    ]);
    let response = bridge.handle_request(Request::new(1, "call_stack", json!({})));
    assert!(response.ok, "call_stack failed: {:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["cpu"], "arm9");
    assert_eq!(result["method"], "lr+fp-walk (best-effort)");
    let frames = result["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 3, "pc + lr + one fp-walk frame");
    assert_eq!(frames[0]["pc"], 0x0200_0100u64);
    assert_eq!(frames[0]["kind"], "pc");
    assert_eq!(frames[1]["pc"], 0x0200_0200u64);
    assert_eq!(frames[1]["kind"], "lr");
    assert_eq!(frames[2]["pc"], 0x0200_0300u64);
    assert_eq!(frames[2]["kind"], "fp-walk");
}

#[test]
fn call_stack_without_frame_pointer_returns_pc_and_lr_only() {
    // r11 = 0 (no frame pointer) -> walk contributes nothing; only pc + lr frames.
    let regs = arm_regs_hex(&[(14, 0x0200_0200), (15, 0x0200_0100)], 0);
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("g", &regs)]);
    let response = bridge.handle_request(Request::new(1, "call_stack", json!({})));
    assert!(response.ok, "call_stack failed: {:?}", response.error);
    let frames = response.result.unwrap()["frames"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["kind"], "pc");
    assert_eq!(frames[1]["kind"], "lr");
}

#[test]
fn opcode_hex_to_le_bytes_reverses_byte_order() {
    assert_eq!(opcode_hex_to_le_bytes("e3a00001"), "0100a0e3");
    assert_eq!(opcode_hex_to_le_bytes("2001"), "0120");
}

#[test]
fn find_pattern_scans_main_region_with_match_limit() {
    // main+0 maps to the ARM9 bus at 0x0200_0000. "aa00" occurs at rel offsets 0,2,4,6;
    // max_matches=2 keeps [0,2] and marks the scan truncated.
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("m2000000,8", "aa00aa00aa00aa00")]);
    let response = bridge.handle_request(Request::new(
        7,
        "find_pattern",
        json!({"memory_type":"main","start":0,"length":8,"hex":"aa00","max_matches":2}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["matches"], json!([0, 2]));
    assert_eq!(result["count"], 2);
    assert_eq!(result["truncated_matches"], true);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["cpu"], "arm9");
}

#[test]
fn find_pattern_absent_returns_no_matches() {
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("m2000000,8", "1122334455667788")]);
    let response = bridge.handle_request(Request::new(
        8,
        "find_pattern",
        json!({"memory_type":"main","start":0,"length":8,"hex":"aa00"}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["matches"], json!([]));
    assert_eq!(result["count"], 0);
    assert_eq!(result["truncated"], false);
}

#[test]
fn find_pattern_offsets_are_region_relative_to_start() {
    // start=4 within main reads from 0x0200_0004; the pattern sits at buffer offset 2, so the
    // reported match is start(4)+2 = 6 — a region-relative offset, matching the pc98 shape.
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("m2000004,4", "0000aa00")]);
    let response = bridge.handle_request(Request::new(
        9,
        "find_pattern",
        json!({"memory_type":"main","start":4,"length":4,"hex":"aa00"}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["matches"], json!([6]));
    assert_eq!(result["count"], 1);
}

#[test]
fn dump_memory_writes_regions_under_requested_directory() {
    // Feed a full zero read for every dumpable region, then assert the .bin sizes, the
    // regions.json manifest keys, and the returned region count.
    let mut replies = vec![("?".to_string(), "S05".to_string())];
    let dump_regions: Vec<NdsRegion> = MEMORY_REGIONS
        .iter()
        .copied()
        .filter(|r| r.dumpable && r.cpu == CpuId::Arm9)
        .collect();
    for region in &dump_regions {
        let mut offset = 0usize;
        while offset < region.size as usize {
            let chunk = MAX_READ_CHUNK.min(region.size as usize - offset);
            replies.push((
                format!("m{:x},{:x}", region.base as usize + offset, chunk),
                "00".repeat(chunk),
            ));
            offset += chunk;
        }
    }
    let mut bridge = bridge_arm9_only_pairs(replies);
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("dump");
    let response = bridge.handle_request(Request::new(
        12,
        "dump_memory",
        json!({"path": out.to_str().unwrap()}),
    ));
    assert!(response.ok, "dump failed: {:?}", response.error);
    assert_eq!(response.result.unwrap()["regions"], dump_regions.len());

    let regions: Value =
        serde_json::from_slice(&std::fs::read(out.join("regions.json")).unwrap()).unwrap();
    let regions = regions.as_array().unwrap();
    assert_eq!(regions.len(), dump_regions.len());
    let main_meta = regions.iter().find(|r| r["name"] == "main").unwrap();
    assert_eq!(main_meta["memory_type"], "main");
    assert_eq!(main_meta["base_address"], 0x0200_0000u64);
    assert_eq!(main_meta["size"], 0x0040_0000u64);
    assert_eq!(
        std::fs::metadata(out.join("main.bin")).unwrap().len(),
        memory_region("main").unwrap().size
    );
}

#[test]
fn dump_memory_short_read_fails_without_partial_bin() {
    // A stub read that returns fewer bytes than requested must abort the dump cleanly: no
    // partial main.bin, no leftover temp, and no regions.json — the length check catches it
    // before anything is placed on disk.
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("m2000000,2000", "00")]); // 1 byte, want MAX_READ_CHUNK
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("dump");
    let response = bridge.handle_request(Request::new(
        13,
        "dump_memory",
        json!({"path": out.to_str().unwrap()}),
    ));
    assert!(!response.ok, "short read must fail the dump");
    assert_eq!(response.error.unwrap().kind, "emulator_error");
    assert!(
        !out.join("main.bin").exists(),
        "a short read must not leave a partial main.bin"
    );
    assert!(
        !out.join(".main.bin.partial").exists(),
        "the temp file must not be left behind"
    );
    assert!(
        !out.join("regions.json").exists(),
        "regions.json must not be written when a region read fails"
    );
}

#[test]
fn shared_read_stops_scheduler_once_and_restores_both_running_states() {
    // Both CPU endpoints are logically running, but one ARM9 interrupt stops DeSmuME's shared
    // scheduler. ARM7 must not receive a second interrupt/continue while the scheduler is stopped.
    let arm9 = FakeGdb::with(&[("?", "S05"), ("m2000000,8", "1122334455667788")]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    bridge.arm9.frozen = false; // HITL both-running
    bridge.arm7.as_mut().unwrap().frozen = false;
    let resp = bridge.handle_request(Request::new(
        1,
        "find_pattern",
        json!({"memory_type": "main", "start": 0, "length": 8, "hex": "aa"}),
    ));
    assert!(resp.ok, "{:?}", resp.error);
    let a7 = bridge.arm7.as_ref().unwrap();
    assert_eq!(
        a7.gdb.calls,
        vec!["?".to_string()],
        "ARM7 must not receive a redundant interrupt/continue: {:?}",
        a7.gdb.calls
    );
    assert!(
        !a7.frozen,
        "ARM7 must be restored to running after the read"
    );
    assert!(
        !bridge.arm9.frozen,
        "ARM9 must be restored to running after the read"
    );
}

#[test]
fn shared_read_while_frozen_does_not_resume_the_scheduler() {
    // Both endpoints start frozen. A bulk read must not spuriously resume the shared scheduler.
    let arm9 = FakeGdb::with(&[("?", "S05"), ("m2000000,8", "1122334455667788")]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    let resp = bridge.handle_request(Request::new(
        2,
        "find_pattern",
        json!({"memory_type": "main", "start": 0, "length": 8, "hex": "aa"}),
    ));
    assert!(resp.ok, "{:?}", resp.error);
    let a7 = bridge.arm7.as_ref().unwrap();
    assert!(bridge.arm9.frozen, "ARM9 must remain frozen");
    assert!(a7.frozen, "ARM7 must remain frozen");
    assert!(
        !a7.gdb.calls.iter().any(|c| c == "c"),
        "an already-frozen ARM7 must not be resumed by a shared read: {:?}",
        a7.gdb.calls
    );
}

#[test]
fn step_on_running_core_stays_halted_and_labeled_frozen() {
    // Stepping a running core must end with the core actually halted AND labeled frozen —
    // consistently. The old path let send_cmd's with_frozen auto-resume ("c") after each `s`,
    // re-running the core while step set frozen=true, so the next command hit a running stub and
    // desynced. Assert: no `c` (resume) is emitted and the core is labeled frozen.
    let regs = arm_regs_hex(&[(15, 0x0200_0004)], 0);
    let mut bridge = bridge_arm9_only(&[("?", "S05"), ("s", "S05"), ("g", &regs)]);
    bridge.arm9.frozen = false; // running (e.g. HITL resume-both)
    let response = bridge.handle_request(Request::new(9, "step_instructions", json!({"count": 1})));
    assert!(response.ok, "{:?}", response.error);
    assert!(
        bridge.arm9.frozen,
        "a stepped core must be labeled frozen (matching its real halted state)"
    );
    assert!(
        !bridge.arm9.gdb.calls.iter().any(|c| c == "c"),
        "stepping must not resume (re-run) the core: {:?}",
        bridge.arm9.gdb.calls
    );
    assert_eq!(
        bridge
            .arm9
            .gdb
            .calls
            .iter()
            .filter(|c| c.as_str() == "s")
            .count(),
        1
    );
}

#[test]
fn write_memory_chunks_large_write_into_buffer_sized_packets() {
    // A write larger than the stub's input buffer must be split into MAX_WRITE_CHUNK packets, not
    // sent as one oversized `M` packet that DeSmuME silently drops (lost write + stall). Here a
    // write just over one chunk produces exactly two `M` packets, each within the buffer.
    let size = MAX_WRITE_CHUNK + 0x10;
    let hexstr = "ab".repeat(size);
    let hex1 = "ab".repeat(MAX_WRITE_CHUNK);
    let hex2 = "ab".repeat(0x10);
    let addr2 = 0x0200_0000usize + MAX_WRITE_CHUNK;
    let mut bridge = bridge_arm9_only_pairs(vec![
        ("?".into(), "S05".into()),
        (
            format!("M2000000,{:x}:{hex1}", MAX_WRITE_CHUNK),
            "OK".into(),
        ),
        (format!("M{addr2:x},10:{hex2}"), "OK".into()),
    ]);
    let response = bridge.handle_request(Request::new(
        3,
        "write_memory",
        json!({"memory_type": "main", "address": "0x0", "hex": hexstr}),
    ));
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(response.result.unwrap()["written"], size);
    let m_calls: Vec<&String> = bridge
        .arm9
        .gdb
        .calls
        .iter()
        .filter(|c| c.starts_with('M'))
        .collect();
    assert_eq!(
        m_calls.len(),
        2,
        "an over-chunk write must be split into 2 M packets, got {}",
        m_calls.len()
    );
    // Every emitted packet (payload + $..#cc framing) must fit the stub's input buffer.
    for c in &m_calls {
        assert!(
            c.len() + 4 <= GDBSTUB_BUFMAX,
            "M packet ({} bytes) must fit the stub input buffer",
            c.len()
        );
    }
}

#[test]
fn shared_main_write_uses_one_global_scheduler_stop() {
    // A Main RAM write pauses the routed ARM9 endpoint. That stops DeSmuME's shared scheduler, so
    // the ARM7 endpoint must not receive a second interrupt while global execution is stopped.
    let size = MAX_WRITE_CHUNK + 0x10;
    let hexstr = "ab".repeat(size);
    let hex1 = "ab".repeat(MAX_WRITE_CHUNK);
    let hex2 = "ab".repeat(0x10);
    let addr2 = 0x0200_0000usize + MAX_WRITE_CHUNK;
    let arm9 = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        (
            format!("M2000000,{:x}:{hex1}", MAX_WRITE_CHUNK),
            "OK".into(),
        ),
        (format!("M{addr2:x},10:{hex2}"), "OK".into()),
    ]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    bridge.arm9.frozen = false; // HITL both-running
    bridge.arm7.as_mut().unwrap().frozen = false;
    let response = bridge.handle_request(Request::new(
        1,
        "write_memory",
        json!({"memory_type": "main", "address": "0x0", "hex": hexstr}),
    ));
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(response.result.unwrap()["written"], size);

    // ARM7's debugger state stays running; global execution was guarded by ARM9's scheduler stop.
    let a7 = bridge.arm7.as_ref().unwrap();
    assert!(
        !a7.frozen,
        "a running ARM7 must remain logically running across a shared-Main write"
    );
    assert_eq!(
        a7.gdb.calls,
        vec!["?".to_string()],
        "a shared-Main write must not issue a second-core interrupt/continue: {:?}",
        a7.gdb.calls
    );

    // The write still lands as 2 M packets on the routed ARM9, which is restored to running.
    let m_calls: Vec<&String> = bridge
        .arm9
        .gdb
        .calls
        .iter()
        .filter(|c| c.starts_with('M'))
        .collect();
    assert_eq!(
        m_calls.len(),
        2,
        "the chunked write must reach ARM9 as 2 M packets: {m_calls:?}"
    );
    assert!(
        !bridge.arm9.frozen,
        "ARM9 must be restored to running after the write"
    );
    assert!(
        bridge.arm9.gdb.calls.iter().any(|c| c == "c"),
        "ARM9 frozen for the write must be resumed after: {:?}",
        bridge.arm9.gdb.calls
    );
}

#[test]
fn shared_read_does_not_phantom_freeze_arm7_when_stale_sigint_drains_after_resume() {
    // A shared bulk read stops the scheduler through ARM9 only. If a delayed SIGINT nevertheless
    // surfaces on ARM7's socket, it must not flip the logically-running ARM7 to "frozen".
    // note_stop keys `frozen` off reportable stops only (S05), never our SIGINT (S02); the pause/
    // resume bookkeeping owns frozen explicitly. Before that fix, this stale S02 pinned ARM7
    // "frozen" (pc pinned) even though the core was running — the exact live shared-write symptom.
    let arm9 = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        // find_pattern reads the 8-byte window as one m-chunk on ARM9.
        ("m2000000,8".into(), "1122334455667788".into()),
    ]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    bridge.arm9.frozen = false; // HITL both-running (resume cpu="both")
    bridge.arm7.as_mut().unwrap().frozen = false;

    let r = bridge.handle_request(Request::new(
        1,
        "find_pattern",
        json!({"memory_type": "main", "start": 0, "length": 8, "hex": "55"}),
    ));
    assert!(r.ok, "{:?}", r.error);
    // The shared read leaves ARM7's endpoint untouched and logically running.
    let a7 = bridge.arm7.as_ref().unwrap();
    assert_eq!(
        a7.gdb.calls,
        vec!["?".to_string()],
        "shared read must not interrupt ARM7: {:?}",
        a7.gdb.calls
    );
    assert!(
        !a7.frozen,
        "ARM7 must be running right after the shared read"
    );

    // A stale SIGINT now surfaces on ARM7's socket and is drained by the next status. It must not
    // re-freeze the resumed core (note_stop drops S02 and never sets frozen from it).
    bridge
        .arm7
        .as_mut()
        .unwrap()
        .gdb
        .nonblocking
        .push_back("S02".into());
    let st = bridge
        .handle_request(Request::new(2, "status", json!({})))
        .result
        .unwrap();
    assert_eq!(
        st["cpus"]["arm7"]["state"], "running",
        "a stale SIGINT must not phantom-freeze a resumed ARM7: {st}"
    );
    assert_eq!(st["cpus"]["arm9"]["state"], "running", "{st}");
    assert_eq!(st["state"], "running", "{st}");
}

#[test]
fn routed_write_uses_one_endpoint_and_restores_running_state() {
    // A per-core write uses the routed ARM9 endpoint to stop and restart the shared scheduler.
    // ARM7's socket is intentionally untouched; both bridge states remain running afterwards.
    let arm9 = FakeGdb::with(&[("?", "S05"), ("M2000000,4:deadbeef", "OK")]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    bridge.arm9.frozen = false; // both running
    bridge.arm7.as_mut().unwrap().frozen = false;
    let response = bridge.handle_request(Request::new(
        1,
        "write_memory",
        json!({"memory_type": "arm9", "address": 0x0200_0000u64, "hex": "deadbeef"}),
    ));
    assert!(response.ok, "{:?}", response.error);
    let a7 = bridge.arm7.as_ref().unwrap();
    assert!(!a7.frozen, "ARM7 must be labeled running after the write");
    assert_eq!(
        a7.gdb.calls,
        vec!["?".to_string()],
        "a non-shared write must not touch ARM7 (no pause/resume): {:?}",
        a7.gdb.calls
    );
}

#[test]
fn write_memory_rejects_length_over_cap() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let hexstr = "00".repeat(MAX_WRITE_LEN + 1);
    let r = bridge.handle_request(Request::new(
        1,
        "write_memory",
        json!({"memory_type": "arm9", "address": 0, "hex": hexstr}),
    ));
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().kind, "bad_params");
}

#[test]
fn poll_events_preserves_arm9_events_when_arm7_drain_errors() {
    // poll_events drains ARM9 then ARM7. If the ARM7 drain errors, the ARM9 hits already drained
    // must not be discarded — they stay queued and surface on the next poll. Regression for a
    // harvest-into-local between the drains that dropped ARM9 events on an ARM7 socket error.
    let regs = arm_regs_hex(&[(15, 0x0200_0000)], 0);
    let arm9 = FakeGdb::with(&[("?", "S05"), ("g", &regs)]);
    let arm7 = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
    bridge.arm9.gdb.nonblocking.push_back("S05".into()); // an ARM9 breakpoint hit is pending
    bridge.arm7.as_mut().unwrap().gdb.fail_nonblocking = true; // the ARM7 drain will error

    let first = bridge.handle_request(Request::new(1, "poll_events", json!({})));
    assert!(!first.ok, "an ARM7 drain error must surface");

    // The ARM9 hit was drained before the ARM7 error; it must not be lost.
    bridge.arm7.as_mut().unwrap().gdb.fail_nonblocking = false;
    let second = bridge.handle_request(Request::new(2, "poll_events", json!({})));
    assert!(second.ok, "{:?}", second.error);
    let events = second.result.unwrap();
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["signal"] == "05"),
        "the ARM9 breakpoint hit drained before the ARM7 error was lost: {events:?}"
    );
}

fn bridge_arm9_only_pairs(replies: Vec<(String, String)>) -> NdsBridge<FakeGdb> {
    NdsBridge::new(FakeGdb::from_pairs(replies), None, GdbBridgeEnv::default())
}

#[test]
fn gdb_backend_and_stream_errors_keep_distinct_protocol_kinds() {
    let mut bridge = bridge_arm9_only(&[("?", "S05")]);
    let response = bridge.handle_request(Request::new(99, "get_state", json!({})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "emulator_error");

    let stream_error = NdsBridgeError::Gdb(GdbError::Io(std::io::Error::new(
        std::io::ErrorKind::ConnectionReset,
        "fake reset",
    )));
    assert_eq!(error_kind(&stream_error), "bridge_error");
}

#[test]
fn native_memory_batch_reads_discontinuous_ram_once() {
    let mut host = NdsBridge::new(
        FakeGdb::with(&[("?", "S05"), ("qEmucap,batch:10,2;0,1", "7,7b:0102ff")]),
        None,
        GdbBridgeEnv::default(),
    );
    let reply = host
        .read_memory_batch(&json!({"ranges":[
            {"memory_type":"main","address":16,"length":2},
            {"memory_type":"main","address":0,"length":1}
        ]}))
        .unwrap();
    assert_eq!(reply["reads"][0]["hex"], "0102");
    assert_eq!(reply["reads"][1]["hex"], "ff");
    assert_eq!(host.arm9.gdb.calls, ["?", "qEmucap,batch:10,2;0,1"]);
}

#[test]
fn native_memory_batch_rejects_malformed_reply_and_closes_control() {
    for native in [
        "7,7b:0102",
        "7,7b:0102f",
        "7,7b:0102fg",
        "7,7b:0102ffff",
        "7,7b:",
        "7:0102ff",
        "z,7b:0102ff",
        "7,-1:0102ff",
        "7,7b:0102ff:00",
    ] {
        let mut host = NdsBridge::new(
            FakeGdb::with(&[("?", "S05"), ("qEmucap,batch:10,2;0,1", native)]),
            None,
            GdbBridgeEnv::default(),
        );
        let result = host.read_memory_batch(&json!({"ranges":[
            {"memory_type":"main","address":16,"length":2},
            {"memory_type":"main","address":0,"length":1}
        ]}));
        assert!(result.is_err(), "accepted {native}");
        assert!(host.backend_terminal(), "control reusable after {native}");
        assert_eq!(host.arm9.gdb.calls, ["?", "qEmucap,batch:10,2;0,1"]);
    }
}

#[test]
fn pacing_setter_failure_closes_control_without_blind_rollback() {
    let mut host = NdsBridge::new(
        FakeGdb::with(&[("?", "S05"), ("QEmucap,rate:32", "E03")]),
        None,
        GdbBridgeEnv::default(),
    );
    assert!(host
        .execution_speed(&json!({"mode":"limited","percent":50}))
        .unwrap_err()
        .to_string()
        .contains("unverified"));
    assert!(host.backend_terminal());
}

#[test]
fn pacing_confirmation_rejects_native_noop_clamp_and_override() {
    for (after, healthy) in [
        ("broken", false),
        ("64,0,2,0", false),
        ("19,0,2,0", false),
        ("32,1,2,0", false),
        ("32,0,2,0", true),
    ] {
        let mut host = NdsBridge::new(
            FakeGdb::with(&[
                ("?", "S05"),
                ("qEmucap,rateInfo", "1;64,0,1,0"),
                ("QEmucap,rate:32", &format!("1;64,0,1,0;{after}")),
            ]),
            None,
            GdbBridgeEnv::default(),
        );
        let response = host.handle_request(Request::new(
            901,
            "execution_speed",
            json!({"mode":"limited","percent":50}),
        ));
        assert_eq!(response.ok, healthy, "{after}");
        assert_eq!(host.backend_terminal(), !healthy, "{after}");
        assert!(host.arm9.gdb.replies.is_empty());
        if !healthy {
            assert!(response.result.is_none());
            // The executable maps backend_terminal to BridgeReply::terminate_with;
            // NdsBridge itself does not own the socket server's next-request loop.
            assert_eq!(host.arm9.gdb.calls.len(), 3);
        }
    }
}

#[test]
fn pacing_preserves_arm7_breakpoint_arriving_before_or_during_set() {
    for delay in [0, 1] {
        let regs = arm_regs_hex(&[(15, 0x0380_0000)], 0);
        let arm9 = FakeGdb::with(&[
            ("?", "S05"),
            ("qEmucap,rateInfo", "1;64,0,1,0"),
            ("QEmucap,rate:32", "1;64,0,1,0;32,0,2,0"),
        ]);
        let arm7 = FakeGdb::with(&[("?", "S05"), ("Z0,3800000,4", "OK"), ("g", &regs)]);
        let mut host = NdsBridge::new(arm9, Some(arm7), GdbBridgeEnv::default());
        let set = host.handle_request(Request::new(1, "set_breakpoint",
            json!({"kind":"exec","cpu":"arm7","memory_type":"arm7","start":0x0380_0000,"end":0x0380_0000,"pause_on_hit":true})));
        let id = set.result.unwrap()["id"].clone();
        host.set_scheduler_frozen(false);
        let arm7 = host.arm7.as_mut().unwrap();
        arm7.gdb.nonblocking.push_back("S05".into());
        arm7.gdb.nonblocking_delay = delay;
        let response = host.handle_request(Request::new(
            2,
            "execution_speed",
            json!({"mode":"limited","percent":50}),
        ));
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(
            response.result.unwrap()["state"],
            "frozen",
            "stop delay {delay}"
        );
        assert!(host.arm9.frozen && host.arm7.as_ref().unwrap().frozen);
        let events = host
            .handle_request(Request::new(3, "poll_events", json!({})))
            .result
            .unwrap();
        let hit = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["breakpoint_id"] == id)
            .expect("ARM7 hit retained");
        assert_eq!(hit["cpu"], "arm7");
        assert_eq!(hit["address"], 0x0380_0000);
        for cpu in [&host.arm9, host.arm7.as_ref().unwrap()] {
            assert_eq!(cpu.gdb.interrupts, 0);
            assert!(!cpu.gdb.calls.iter().any(|call| call == "c" || call == "s"));
            assert!(cpu.gdb.replies.is_empty());
        }
    }
}

#[test]
fn pacing_previous_is_native_transaction_value_not_probe() {
    let mut host = NdsBridge::new(
        FakeGdb::with(&[
            ("?", "S05"),
            ("qEmucap,rateInfo", "1;64,0,1,0"),
            ("QEmucap,rate:32", "1;fa,0,8,5;32,0,9,5"),
        ]),
        None,
        GdbBridgeEnv::default(),
    );
    let reply = host
        .execution_speed(&json!({"mode":"limited","percent":50}))
        .unwrap();
    assert_eq!(reply["previous"]["percent"], 250);
    assert_eq!(reply["previous"]["policy_revision"], "8");
    assert_eq!(reply["frame"], 5);
}

#[test]
fn pacing_old_host_rejected_before_mutation() {
    let mut host = NdsBridge::new(
        FakeGdb::with(&[("?", "S05"), ("qEmucap,rateInfo", "")]),
        None,
        GdbBridgeEnv::default(),
    );
    assert!(matches!(
        host.execution_speed(&json!({"mode":"limited","percent":50})),
        Err(NdsBridgeError::Unsupported(_))
    ));
    assert!(!host.backend_terminal());
    assert_eq!(host.arm9.gdb.calls, ["?", "qEmucap,rateInfo"]);
}

#[test]
fn pacing_transaction_identity_fields_are_required_after_set() {
    for raw in [
        "OK",
        "2;64,0,1,0;32,0,2,0",
        "1;broken;32,0,2,0",
        "1;64,0,1,0;32,0,1,0",
        "1;64,0,1,0;32,0,2,0;extra",
    ] {
        let mut host = NdsBridge::new(
            FakeGdb::with(&[
                ("?", "S05"),
                ("qEmucap,rateInfo", "1;64,0,1,0"),
                ("QEmucap,rate:32", raw),
            ]),
            None,
            GdbBridgeEnv::default(),
        );
        let error = host
            .execution_speed(&json!({"mode":"limited","percent":50}))
            .unwrap_err();
        assert!(host.backend_terminal(), "{raw}");
        assert!(error.to_string().contains("native transaction"));
        assert_eq!(host.arm9.gdb.calls.len(), 3);
    }
}

#[test]
fn status_transport_failure_cannot_publish_cached_frozen_state() {
    struct StatusFailure {
        fail_at: &'static str,
        transport_error: bool,
        calls: Vec<String>,
    }
    impl GdbTransport for StatusFailure {
        fn send_with_timeout(
            &mut self,
            payload: &str,
            budget: Duration,
        ) -> crate::gdb_rsp::GdbResult<String> {
            assert!(!budget.is_zero());
            self.send(payload)
        }

        fn recv_reply_with_timeout(
            &mut self,
            budget: Duration,
        ) -> crate::gdb_rsp::GdbResult<String> {
            assert!(!budget.is_zero());
            self.recv_reply()
        }

        fn recv_nonblocking_with_timeout(
            &mut self,
            budget: Duration,
        ) -> crate::gdb_rsp::GdbResult<Option<String>> {
            assert!(!budget.is_zero());
            self.recv_nonblocking()
        }

        fn send(&mut self, packet: &str) -> Result<String, GdbError> {
            self.calls.push(packet.into());
            if packet == "?" {
                return Ok("S05".into());
            }
            if packet == self.fail_at {
                return if self.transport_error {
                    Err(GdbError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "status park query timed out",
                    )))
                } else {
                    Ok("E01".into())
                };
            }
            Ok(if packet == "qEmucap,pacing" {
                "64,0,1,7"
            } else {
                "0"
            }
            .into())
        }
        fn send_no_reply(&mut self, _: &str) -> Result<(), GdbError> {
            panic!("status must not resume")
        }
        fn interrupt(&mut self) -> Result<String, GdbError> {
            panic!("status must not interrupt")
        }
    }
    for (index, packet) in [
        "qEmucap,inputstatus",
        "qEmucap,touchstatus",
        "qEmucap,pacing",
    ]
    .iter()
    .enumerate()
    {
        for transport_error in [false, true] {
            let wire = StatusFailure {
                fail_at: packet,
                transport_error,
                calls: Vec::new(),
            };
            let mut bridge = NdsBridge::new(wire, None, GdbBridgeEnv::default());
            let reply = bridge.handle_request(Request::new(1, "status", json!({})));
            assert_eq!(reply.ok, !transport_error);
            assert_eq!(bridge.backend_terminal(), transport_error);
            if transport_error {
                assert!(reply.result.is_none());
                assert!(reply
                    .error
                    .unwrap()
                    .message
                    .contains("status park query timed out"));
                assert_eq!(
                    bridge.arm9.gdb.calls.len(),
                    index + 2,
                    "must preserve the first timeout without issuing more native queries"
                );
            } else {
                assert_eq!(
                    reply.result.unwrap()["state"],
                    "frozen",
                    "a correlated unsupported optional field does not invalidate stop authority"
                );
            }
        }
    }
}

#[test]
fn batch_epochs_separate_same_clock_load_and_reset_dispatch() {
    let load = format!("QEmucap,loadstate:{}", hex::encode("/tmp/epoch.dsv"));
    let mut replies = vec![("?".into(), "S05".into())];
    for operation in [
        None,
        Some(load.as_str()),
        Some("QEmucap,reset"),
        Some(load.as_str()),
    ] {
        if let Some(command) = operation {
            replies.push((command.into(), "OK".into()));
        }
        for _ in 0..2 {
            replies.push(("qEmucap,batch:0,1".into(), "7,7b:aa".into()));
        }
    }
    let mut host = NdsBridge::new(FakeGdb::from_pairs(replies), None, GdbBridgeEnv::default());
    let mut previous = None;
    for operation in [None, Some("load_state"), Some("reset"), Some("load_state")] {
        if let Some(method) = operation {
            let r = host.handle_request(Request::new(1, method, json!({"path":"/tmp/epoch.dsv"})));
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
            assert_eq!(b["clocks"][0]["value"], 123);
            if let Some(ref stable) = current {
                assert_eq!(stable, &b);
            }
            current = Some(b);
        }
        if let Some(old) = previous {
            assert_ne!(Some(old), current);
        }
        previous = current;
    }
    assert!(host.arm9.gdb.replies.is_empty());
}
#[test]
fn demultiplexing_flood_quarantines_without_resume() {
    for (packet, polling, delayed) in [
        ("S05", false, false),
        ("S02", true, false),
        ("S05", false, true),
    ] {
        let gdb = crate::gdb_rsp::tests::DemuxFlood::new(packet, polling, delayed);
        let mut bridge = NdsBridge::new(gdb, None, GdbBridgeEnv::default());
        bridge.arm9.frozen = false;
        let result = if polling {
            bridge.arm9.query_running_safe("qEmucap,pacing")
        } else {
            bridge.arm9.send_cmd("g")
        };
        assert!(result.is_err());
        assert!(bridge.backend_terminal());
        assert!(bridge.arm9.gdb.budgets.len() <= 1025);
        assert_eq!(bridge.arm9.gdb.resumes, 0);
        assert!(bridge.arm9.resume().is_err());
        assert!(bridge.arm9.send_cmd("g").is_err());
    }
}

#[test]
fn base64_demultiplexing_flood_cannot_return_a_stop_as_data() {
    let gdb = crate::gdb_rsp::tests::DemuxFlood::new("S02", false, false);
    let mut bridge = NdsBridge::new(gdb, None, GdbBridgeEnv::default());
    bridge.arm9.frozen = false;
    assert!(bridge.arm9.send_b64_reply("qEmucap,ss").is_err());
    assert!(bridge.backend_terminal());
    assert_eq!(bridge.arm9.gdb.resumes, 0);
}

#[test]
fn scheduler_sample_checks_cpu_and_decodes_compact_thumb_registers() {
    let regs = format!("{}20000000", "00000000".repeat(16));
    let packet = format!("CLK1|arm7|5|20000000000001|20000000000003|{regs}");
    let sample = parked_cpu_sample(&packet, CpuId::Arm7, Some("test-launch")).unwrap();
    assert_eq!(sample["processor_observation"]["decode_mode"], "thumb");
    assert_eq!(
        sample["processor_observation"]["clock"]["value"],
        9_007_199_254_740_995u64
    );
    assert_eq!(sample["processor_observation"]["clock_epoch"], 5);
    assert_eq!(sample["state"]["cpu.cpsr"], 32);
    assert!(parked_cpu_sample(&packet, CpuId::Arm9, None).is_err());
    assert!(parked_cpu_sample(&packet[..packet.len() - 1], CpuId::Arm7, None).is_err());
}

#[test]
fn instruction_stops_validate_decoder_width_cpu_pc_and_register_snapshot() {
    let dispatch = "T05emucap:dispatch,0,3,20000000000001,2000000,4,e12fff11,;";
    let (obs, regs) = instruction_stop(dispatch, CpuId::Arm9).unwrap().unwrap();
    assert!(regs.is_none());
    assert_eq!(obs["clock"]["value"], 9_007_199_254_740_993u64);
    assert_eq!(obs["decode_mode"], "arm");
    assert!(instruction_stop(dispatch, CpuId::Arm7).is_err());
    assert!(instruction_stop("S05", CpuId::Arm9).unwrap().is_none());
    let regs = format!("{}1000800320000000", "00000000".repeat(15));
    let fetch = format!("T05emucap:fetch,1,4,4a,3800010,2,2207,{regs};");
    let (obs, regs) = instruction_stop(&fetch, CpuId::Arm7).unwrap().unwrap();
    assert_eq!(regs.unwrap()["cpu.pc"], 0x03800010);
    assert_eq!(obs["clock"]["boundary"], "trigger_dispatch_start");
    for invalid in [
        fetch.replace("3800010,2", "3800012,2"),
        fetch.replace("3800010,2", "3800011,2"),
        fetch.replace("2207,", "10000,"),
        fetch.replace("20000000;", "00000000;"),
        fetch.replace("20000000;", ";"),
    ] {
        assert!(instruction_stop(&invalid, CpuId::Arm7).is_err());
    }
}
