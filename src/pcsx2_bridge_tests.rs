use std::collections::VecDeque;

use base64::Engine as _;

use super::*;
use crate::live::protocol::Request;

struct FakePine {
    expected: VecDeque<(Vec<u8>, BridgeResult<Vec<u8>>)>,
    terminal: bool,
}

impl FakePine {
    fn new(items: Vec<(Vec<u8>, BridgeResult<Vec<u8>>)>) -> Self {
        Self {
            expected: items.into(),
            terminal: false,
        }
    }
}

/// Nominal 100 percent, revision 1, frame 0: the pacing readback status asks for every time.
fn nominal_pacing_payload() -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&10_000u32.to_le_bytes());
    payload.extend_from_slice(&1.0f32.to_bits().to_le_bytes());
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.extend_from_slice(&0u64.to_le_bytes());
    payload
}

impl PineTransport for FakePine {
    fn transact(&mut self, request: &[u8]) -> BridgeResult<Vec<u8>> {
        if request == [MSG_EMUCAP_VERSION]
            && self
                .expected
                .front()
                .is_none_or(|(next, _)| next.as_slice() != [MSG_EMUCAP_VERSION])
        {
            return Ok([REQUIRED_HOST_API.to_le_bytes(), 1u32.to_le_bytes()].concat());
        }
        // Status reads pacing on every call; answer it outside the scripted exchange.
        if request == [0x95]
            && self
                .expected
                .front()
                .is_none_or(|(next, _)| next.as_slice() != [0x95])
        {
            return Ok(nominal_pacing_payload());
        }
        let (expected, response) = self.expected.pop_front().expect("unexpected PINE request");
        assert_eq!(request, expected);
        response
    }

    fn is_terminal(&self) -> bool {
        self.terminal
    }
}

impl Drop for FakePine {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(self.expected.is_empty(), "unconsumed PINE expectations");
        }
    }
}

fn bridge(expectations: Vec<(Vec<u8>, BridgeResult<Vec<u8>>)>) -> Pcsx2Bridge<FakePine> {
    let mut all = vec![(
        vec![MSG_EMUCAP_VERSION],
        Ok([REQUIRED_HOST_API.to_le_bytes(), 1u32.to_le_bytes()].concat()),
    )];
    all.extend(expectations);
    Pcsx2Bridge::with_identity(
        FakePine::new(all),
        None,
        Some("ps2-test".into()),
        Some("token".into()),
    )
    .unwrap()
}

fn absolute_state_path(name: &str) -> String {
    std::env::temp_dir().join(name).to_str().unwrap().to_owned()
}

fn pine_string(value: &str) -> Vec<u8> {
    let mut reply = Vec::new();
    reply.extend_from_slice(&((value.len() + 1) as u32).to_le_bytes());
    reply.extend_from_slice(value.as_bytes());
    reply.push(0);
    reply
}

fn pine_memory_card_status(
    busy_remaining_frames: u32,
    slots: [(bool, bool, u32, u32, &str); 2],
) -> Vec<u8> {
    let mut reply = Vec::new();
    reply.extend_from_slice(&busy_remaining_frames.to_le_bytes());
    reply.extend_from_slice(&2u32.to_le_bytes());
    for (index, (enabled, present, card_type, eject_frames, filename)) in
        slots.into_iter().enumerate()
    {
        reply.extend_from_slice(&(index as u32).to_le_bytes());
        reply.extend_from_slice(&u32::from(enabled).to_le_bytes());
        reply.extend_from_slice(&u32::from(present).to_le_bytes());
        reply.extend_from_slice(&card_type.to_le_bytes());
        reply.extend_from_slice(&eject_frames.to_le_bytes());
        reply.extend_from_slice(&(filename.len() as u32).to_le_bytes());
        reply.extend_from_slice(filename.as_bytes());
    }
    reply
}

#[test]
fn reports_terminal_backend_state_from_transport() {
    let pine = FakePine {
        expected: vec![(
            vec![MSG_EMUCAP_VERSION],
            Ok([REQUIRED_HOST_API.to_le_bytes(), 1u32.to_le_bytes()].concat()),
        )]
        .into(),
        terminal: true,
    };
    let bridge = Pcsx2Bridge::with_identity(pine, None, None, None).unwrap();
    assert!(bridge.backend_terminal());
}

#[cfg(unix)]
#[test]
fn pine_eof_marks_the_real_transport_terminal() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("pine.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut packet = [0u8; 5];
        stream.read_exact(&mut packet).unwrap();
        assert_eq!(u32::from_le_bytes(packet[..4].try_into().unwrap()), 5);
        assert_eq!(packet[4], MSG_STATUS);
    });

    let mut pine = PineSocket::connect(0, Some(&path), Duration::from_secs(1)).unwrap();
    assert!(pine.transact(&[MSG_STATUS]).is_err());
    assert!(pine.is_terminal());
    server.join().unwrap();
}

#[test]
fn rejects_stock_pine_without_the_host_api() {
    let result = Pcsx2Bridge::with_identity(
        FakePine::new(vec![(
            vec![MSG_EMUCAP_VERSION],
            Err(Pcsx2BridgeError::Emulator("rejected".into())),
        )]),
        None,
        None,
        None,
    );
    let error = match result {
        Ok(_) => panic!("stock PINE was accepted"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("rejected"));
}

#[test]
fn hello_reports_the_managed_ps2_surface() {
    let mut bridge = bridge(vec![]);
    bridge.content = Some(PathBuf::from("/tmp/managed-ps2.iso"));
    let response = bridge.handle_request(Request::new(1, "hello", json!({})));
    assert!(response.ok);
    let result = response.result.unwrap();
    assert_eq!(result["system"], "ps2");
    assert_eq!(result["adapter"], "pcsx2-rust-pine");
    assert_eq!(result["build"], crate::build_identity::BUILD_HASH);
    assert_eq!(result["content"], "/tmp/managed-ps2.iso");
    assert_eq!(result["name"], "ps2-test");
    assert!(result.get("session_token").is_none());
    assert_eq!(result["breakpoint_kinds"][0]["range_mode"], "exact");
    assert_eq!(result["breakpoint_kinds"][1]["range_mode"], "inclusive");
    assert_eq!(result["breakpoint_kinds"][2]["snapshot"], false);
    assert_eq!(result["contracts"]["catalog"], crate::contracts::CATALOG_ID);
    let methods = METHODS
        .iter()
        .map(|method| (*method).to_string())
        .collect::<Vec<_>>();
    let advertised = crate::contracts::advertisement_from_hello(&result);
    let contract_status = crate::contracts::validate_advertisement(
        &advertised,
        Some("pcsx2-rust-pine"),
        Some("ps2"),
        &methods,
    );
    assert_eq!(contract_status.state, "validated");
    assert_eq!(
        contract_status.constraints["execution.step.max_count"],
        MAX_SYNC_ADVANCE_COUNT
    );
    assert_eq!(
        result["execution_limits"]["max_sync_advance_count"],
        MAX_SYNC_ADVANCE_COUNT
    );
    assert_eq!(
        result["execution_limits"]["max_sync_operation_ms"],
        MAX_SYNC_OPERATION_MS
    );
    assert_eq!(
        contract_status.constraints["breakpoint.memory.same_kind_min_separation"],
        16
    );
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "step"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "press_buttons"));
    assert_eq!(result["input_buttons"]["buttons"][6], "cross");
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "set_breakpoint"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "change_media"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "probe"));
    assert_eq!(result["state_groups"], json!(["cpu"]));
    assert_eq!(result["cpu_targets"][0]["id"], "main");
    assert_eq!(result["media_devices"][1]["id"], "mcd2");
}

#[test]
fn read_memory_routes_ee_offset_and_fails_cross_boundary() {
    let mut request = vec![MSG_EMUCAP_READ_BYTES];
    request.extend_from_slice(&0x100u32.to_le_bytes());
    request.extend_from_slice(&3u32.to_le_bytes());
    let mut bridge = bridge(vec![(request, Ok(vec![0xaa, 0xbb, 0xcc]))]);
    let response = bridge.handle_request(Request::new(
        2,
        "read_memory",
        json!({"memory_type":"ee", "address":"0x100", "length":3}),
    ));
    assert_eq!(response.result.unwrap()["hex"], "aabbcc");

    let response = bridge.handle_request(Request::new(
        3,
        "read_memory",
        json!({"memory_type":"ee", "address":"0x1ffffff", "length":2}),
    ));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
}

#[test]
fn write_memory_is_one_terminal_bulk_command() {
    let mut request = vec![MSG_EMUCAP_WRITE_BYTES];
    request.extend_from_slice(&0x200u32.to_le_bytes());
    request.extend_from_slice(&3u32.to_le_bytes());
    request.extend_from_slice(&[1, 2, 3]);
    let mut bridge = bridge(vec![(request, Ok(3u32.to_le_bytes().to_vec()))]);
    let response = bridge.handle_request(Request::new(
        4,
        "write_memory",
        json!({"memory_type":"ee", "address":0x200, "hex":"010203"}),
    ));
    assert_eq!(response.result.unwrap()["written"], 3);
}

#[test]
fn frame_step_accepts_only_bounded_frame_units() {
    let mut request = vec![MSG_EMUCAP_FRAME_ADVANCE];
    request.extend_from_slice(&2u32.to_le_bytes());
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (request, Ok(frame_advance_reply(2, 0))),
    ]);
    let response =
        bridge.handle_request(Request::new(5, "step", json!({"count":2, "unit":"frames"})));
    assert_eq!(response.result.unwrap()["state"], "frozen");

    let response = bridge.handle_request(Request::new(
        6,
        "step",
        json!({"count":1, "unit":"instructions"}),
    ));
    assert_eq!(response.error.unwrap().kind, "unsupported");
}

#[test]
fn frozen_only_operations_fail_before_mutating_the_emulator() {
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(0u32.to_le_bytes().to_vec())),
        (vec![MSG_STATUS], Ok(0u32.to_le_bytes().to_vec())),
    ]);
    let step = bridge.handle_request(Request::new(
        12,
        "step",
        json!({"count":1, "unit":"frames"}),
    ));
    assert_eq!(step.error.unwrap().kind, "bad_state");

    let save = bridge.handle_request(Request::new(
        13,
        "save_state",
        json!({"path":absolute_state_path("ps2-running.p2s")}),
    ));
    assert_eq!(save.error.unwrap().kind, "bad_state");
}

#[test]
fn parses_ee_register_snapshot() {
    let mut state = Vec::new();
    state.extend_from_slice(&0x0010_0000u32.to_le_bytes());
    for register in 0u64..32 {
        state.extend_from_slice(&register.to_le_bytes());
    }
    state.extend_from_slice(&0x1111u64.to_le_bytes());
    state.extend_from_slice(&0x2222u64.to_le_bytes());
    state.extend_from_slice(&3u64.to_le_bytes());
    state.extend_from_slice(&107u64.to_le_bytes());
    let mut bridge = bridge(vec![(vec![MSG_EMUCAP_EE_STATE], Ok(state))]);
    let response = bridge.handle_request(Request::new(7, "get_state", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["cpu"], "ee");
    assert_eq!(result["state"]["cpu.pc"], 0x0010_0000u64);
    assert_eq!(result["state"]["cpu.sp"], 29u64);
    assert_eq!(result["state"]["cpu.hi"], 0x1111u64);
    assert_eq!(result["processor_observation"]["clock_epoch"], 3);
    assert_eq!(result["processor_observation"]["clock"]["value"], 107);
}

#[test]
fn rejects_ticks_without_a_native_instruction_stop() {
    let mut state = vec![0u8; 4 + 34 * 8 + 16];
    let end = state.len();
    state[end - 8..].copy_from_slice(&12u64.to_le_bytes());
    let mut host = bridge(vec![(vec![MSG_EMUCAP_EE_STATE], Ok(state))]);
    let answer = host.handle_request(Request::new(1, "get_state", json!({})));
    assert!(answer.error.is_some());
}

#[test]
fn recompiler_identity_omits_the_interpreter_clock() {
    let identity = || {
        (
            vec![MSG_EMUCAP_VERSION],
            Ok([REQUIRED_HOST_API.to_le_bytes(), 0u32.to_le_bytes()].concat()),
        )
    };
    let pine = FakePine::new(vec![identity(), identity()]);
    let mut host = Pcsx2Bridge::with_identity(pine, None, None, None).unwrap();
    let answer = host.handle_request(Request::new(1, "hello", json!({})));
    assert!(answer
        .result
        .unwrap()
        .get("processor_clock_capability")
        .is_none());
}

#[test]
fn parses_disassembly_rows_and_little_endian_bytes() {
    let mut request = vec![MSG_EMUCAP_DISASSEMBLE];
    request.extend_from_slice(&0x1000u32.to_le_bytes());
    request.extend_from_slice(&1u32.to_le_bytes());
    let text = b"addiu sp, sp, -0x20";
    let mut reply = Vec::new();
    reply.extend_from_slice(&1u32.to_le_bytes());
    reply.extend_from_slice(&0x1000u32.to_le_bytes());
    reply.extend_from_slice(&0x27bdffe0u32.to_le_bytes());
    reply.extend_from_slice(&(text.len() as u32).to_le_bytes());
    reply.extend_from_slice(text);
    let mut bridge = bridge(vec![(request, Ok(reply))]);
    let response = bridge.handle_request(Request::new(
        8,
        "disassemble",
        json!({"address":"0x1000", "count":1}),
    ));
    let row = &response.result.unwrap()["instructions"][0];
    assert_eq!(row["bytes"], "e0ffbd27");
    assert_eq!(row["text"], "addiu sp, sp, -0x20");
}

#[test]
fn savestate_paths_must_be_absolute_and_are_length_prefixed() {
    let path = absolute_state_path("ps2-state.p2s");
    let mut request = vec![MSG_EMUCAP_SAVE_STATE];
    request.extend_from_slice(&(path.len() as u32).to_le_bytes());
    request.extend_from_slice(path.as_bytes());
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (request, Ok(vec![])),
    ]);
    let response = bridge.handle_request(Request::new(9, "save_state", json!({"path":path})));
    assert_eq!(response.result.unwrap()["state"], "frozen");

    let response = bridge.handle_request(Request::new(
        10,
        "load_state",
        json!({"path":"relative.p2s"}),
    ));
    assert_eq!(response.error.unwrap().kind, "bad_params");
}

#[test]
fn probe_restores_advances_and_reads_in_one_frozen_request() {
    let path = absolute_state_path("ps2-probe.p2s");
    let mut load = vec![MSG_EMUCAP_LOAD_STATE];
    load.extend_from_slice(&(path.len() as u32).to_le_bytes());
    load.extend_from_slice(path.as_bytes());
    let mut advance = vec![MSG_EMUCAP_FRAME_ADVANCE];
    advance.extend_from_slice(&2u32.to_le_bytes());
    let mut read = vec![MSG_EMUCAP_READ_BYTES];
    read.extend_from_slice(&0x120u32.to_le_bytes());
    read.extend_from_slice(&3u32.to_le_bytes());
    let mut bridge = bridge(vec![
        (vec![MSG_EMUCAP_PAUSE], Ok(vec![])),
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (load, Ok(vec![])),
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (advance, Ok(frame_advance_reply(2, 0))),
        (read, Ok(vec![0xaa, 0xbb, 0xcc])),
    ]);
    let response = bridge.handle_request(Request::new(
        11,
        "probe",
        json!({
            "state":path, "frame":2, "memory_type":"ee", "address":0x120, "length":3
        }),
    ));
    assert!(response.ok, "{response:?}");
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["completed_frames"], 2);
    assert_eq!(result["state"], "frozen");
    assert_eq!(result["hex"], "aabbcc");
}

#[test]
fn probe_rejects_invalid_inputs_before_pausing_or_loading() {
    for params in [
        json!({
            "state":"relative.p2s", "frame":0,
            "memory_type":"ee", "address":0, "length":1
        }),
        json!({
            "state":absolute_state_path("base.p2s"), "frame":MAX_SYNC_ADVANCE_COUNT + 1,
            "memory_type":"ee", "address":0, "length":1
        }),
        json!({
            "state":absolute_state_path("base.p2s"), "frame":0,
            "memory_type":"ee", "address":PCSX2_EE_RAM_SIZE - 1, "length":2
        }),
        json!({
            "state":absolute_state_path("base.p2s"), "frame":0,
            "memory_type":"ee", "address":0, "length":0
        }),
    ] {
        let mut bridge = bridge(vec![]);
        let response = bridge.handle_request(Request::new(12, "probe", params));
        assert!(!response.ok);
        assert_eq!(response.error.unwrap().kind, "bad_params");
    }
}

#[test]
fn get_rom_info_never_hashes_large_media_on_the_request_path() {
    let expectations = vec![
        (vec![MSG_TITLE], Ok(pine_string("Test Game"))),
        (vec![MSG_ID], Ok(pine_string("SLPM-00000"))),
        (vec![MSG_UUID], Ok(pine_string("12345678"))),
        (vec![MSG_GAME_VERSION], Ok(pine_string("1.00"))),
    ];
    let mut bridge = bridge(expectations);
    bridge.content = Some(PathBuf::from("/large/game.iso"));
    bridge.content_sha1 = ContentSha1::Pending(std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(200));
        Ok("abc".into())
    }));

    let started = std::time::Instant::now();
    let response = bridge.handle_request(Request::new(11, "get_rom_info", json!({})));
    assert!(response.ok);
    let result = response.result.unwrap();
    assert_eq!(result["hash_status"], "pending");
    assert!(result["sha1"].is_null());
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[test]
fn set_input_maps_all_buttons_and_empty_releases_native_input() {
    let mask = (1u32 << 6) | (1u32 << 9);
    let mut set = vec![MSG_EMUCAP_SET_INPUT];
    set.extend_from_slice(&mask.to_le_bytes());
    let mut release = vec![MSG_EMUCAP_SET_INPUT];
    release.extend_from_slice(&0u32.to_le_bytes());
    let mut bridge = bridge(vec![(set, Ok(vec![])), (release, Ok(vec![]))]);

    let held = bridge.handle_request(Request::new(
        20,
        "set_input",
        json!({"port":0, "buttons":["cross", "start", "cross"]}),
    ));
    assert_eq!(held.result.unwrap()["override_engaged"], true);

    let released = bridge.handle_request(Request::new(21, "set_input", json!({"buttons":[]})));
    let result = released.result.unwrap();
    assert_eq!(result["override_engaged"], false);
    assert_eq!(result["mode"], "native");
}

#[test]
fn press_buttons_is_one_host_owned_window_and_checks_terminal_cleanup() {
    let mask = (1u32 << 0) | (1u32 << 6);
    let mut press = vec![MSG_EMUCAP_PRESS_BUTTONS];
    press.extend_from_slice(&mask.to_le_bytes());
    press.extend_from_slice(&4u32.to_le_bytes());
    let mut terminal = Vec::new();
    terminal.extend_from_slice(&0u32.to_le_bytes());
    terminal.extend_from_slice(&4u32.to_le_bytes());
    terminal.extend_from_slice(&1u32.to_le_bytes());
    let clear_status = vec![0u8; 16];
    let mut bridge = bridge(vec![
        (press, Ok(terminal)),
        (vec![MSG_EMUCAP_INPUT_STATUS], Ok(clear_status)),
    ]);

    let response = bridge.handle_request(Request::new(
        22,
        "press_buttons",
        json!({"buttons":["up", "cross"], "frames":4}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["state"], "frozen");
    assert_eq!(result["frames_elapsed"], 4);
    assert_eq!(result["override_engaged"], false);
}

#[test]
fn input_rejects_bad_port_frame_range_and_unknown_button_before_mutation() {
    let mut bridge = bridge(vec![]);
    for params in [
        json!({"port":1, "buttons":["cross"]}),
        json!({"buttons":["cross"], "frames":241}),
        json!({"buttons":["fire"], "frames":1}),
    ] {
        let response = bridge.handle_request(Request::new(23, "press_buttons", params));
        assert_eq!(response.error.unwrap().kind, "bad_params");
    }
}

#[test]
fn status_reports_emulator_owned_persistent_input() {
    let mut input = Vec::new();
    input.extend_from_slice(&1u32.to_le_bytes());
    input.extend_from_slice(&(1u32 << 6).to_le_bytes());
    input.extend_from_slice(&0u32.to_le_bytes());
    input.extend_from_slice(&0u32.to_le_bytes());
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(0u32.to_le_bytes().to_vec())),
        (vec![MSG_VERSION], Ok(pine_string("v2.6.3"))),
        (vec![MSG_EMUCAP_INPUT_STATUS], Ok(input)),
        (
            vec![MSG_EMUCAP_MEMORY_CARD_STATUS],
            Ok(pine_memory_card_status(
                0,
                [(true, true, 1, 0, "Mcd001.ps2"), (true, false, 0, 0, "")],
            )),
        ),
    ]);
    let response = bridge.handle_request(Request::new(24, "status", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["input_override"]["authority"], "emulator");
    assert_eq!(result["input_override"]["mode"], "persistent");
    assert_eq!(result["input_override"]["buttons"][0], "cross");
    assert_eq!(result["mounted_media"][0]["guest_present"], true);
    assert_eq!(result["mounted_media"][1]["mounted"], false);
}

#[test]
fn memory_card_mount_is_frozen_and_reports_guest_reinsert_without_advancing_time() {
    let temporary = tempfile::tempdir().unwrap();
    let cards = temporary.path().join("memcards");
    std::fs::create_dir(&cards).unwrap();
    let card = cards.join("slot-two.ps2");
    std::fs::write(&card, b"test-card").unwrap();

    let before = pine_memory_card_status(
        0,
        [(true, true, 1, 0, "Mcd001.ps2"), (true, false, 0, 0, "")],
    );
    let after = pine_memory_card_status(
        0,
        [
            (true, true, 1, 0, "Mcd001.ps2"),
            (true, true, 1, 60, "slot-two.ps2"),
        ],
    );
    let mut native_change = vec![MSG_EMUCAP_CHANGE_MEMORY_CARD];
    native_change.extend_from_slice(&1u32.to_le_bytes());
    native_change.extend_from_slice(&1u32.to_le_bytes());
    native_change.extend_from_slice(&12u32.to_le_bytes());
    native_change.extend_from_slice(b"slot-two.ps2");
    let mut change_reply = 0u32.to_le_bytes().to_vec();
    change_reply.extend_from_slice(&after);

    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (vec![MSG_EMUCAP_MEMORY_CARD_STATUS], Ok(before)),
        (native_change, Ok(change_reply)),
    ]);
    bridge.memory_card_dir = Some(cards);
    let response = bridge.handle_request(Request::new(
        30,
        "change_media",
        json!({"device":"mcd2", "path":card}),
    ));
    assert!(response.ok, "{response:?}");
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["state"], "frozen");
    assert_eq!(result["guest_frames_advanced"], 0);
    assert_eq!(result["current"]["mounted"], true);
    assert_eq!(result["current"]["guest_present"], false);
    assert_eq!(result["guest_transition"]["remaining_frames"], 60);
    assert_eq!(
        result["media"]["sha1_at_attach"].as_str().unwrap().len(),
        40
    );
}

#[test]
fn memory_card_change_rejects_busy_backend_before_native_mutation() {
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (
            vec![MSG_EMUCAP_MEMORY_CARD_STATUS],
            Ok(pine_memory_card_status(
                300,
                [
                    (true, true, 1, 0, "Mcd001.ps2"),
                    (true, true, 1, 0, "Mcd002.ps2"),
                ],
            )),
        ),
    ]);
    let response = bridge.handle_request(Request::new(
        31,
        "change_media",
        json!({"device":"mcd2", "eject":true}),
    ));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "bad_state");
    assert!(error.message.contains("300 guest frames"));
}

#[test]
fn memory_card_change_waits_for_every_existing_guest_transition_before_mutation() {
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (
            vec![MSG_EMUCAP_MEMORY_CARD_STATUS],
            Ok(pine_memory_card_status(
                0,
                [
                    (true, true, 1, 60, "Mcd001.ps2"),
                    (true, true, 1, 0, "Mcd002.ps2"),
                ],
            )),
        ),
    ]);
    let response = bridge.handle_request(Request::new(
        34,
        "change_media",
        json!({"device":"mcd2", "eject":true}),
    ));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "bad_state");
    assert!(error.message.contains("60 guest frames"));
}

#[test]
fn memory_card_change_rejects_an_existing_folder_card_before_native_mutation() {
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (
            vec![MSG_EMUCAP_MEMORY_CARD_STATUS],
            Ok(pine_memory_card_status(
                0,
                [
                    (true, true, 1, 0, "Mcd001.ps2"),
                    (true, true, 2, 0, "Shared Folder"),
                ],
            )),
        ),
    ]);
    let response = bridge.handle_request(Request::new(
        35,
        "change_media",
        json!({"device":"mcd2", "eject":true}),
    ));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "unsupported");
    assert!(error.message.contains("folder card"));
}

#[test]
fn memory_card_change_rejects_files_outside_the_managed_root_before_native_mutation() {
    let temporary = tempfile::tempdir().unwrap();
    let cards = temporary.path().join("memcards");
    std::fs::create_dir(&cards).unwrap();
    let outside = temporary.path().join("outside.ps2");
    std::fs::write(&outside, b"not managed").unwrap();

    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (
            vec![MSG_EMUCAP_MEMORY_CARD_STATUS],
            Ok(pine_memory_card_status(
                0,
                [(true, false, 0, 0, ""), (true, false, 0, 0, "")],
            )),
        ),
    ]);
    bridge.memory_card_dir = Some(cards);
    let response = bridge.handle_request(Request::new(
        32,
        "change_media",
        json!({"device":"mcd2", "path":outside}),
    ));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "bad_params");
    assert!(error.message.contains("direct member"));
}

#[test]
fn status_observes_existing_folder_cards_without_advertising_runtime_replacement() {
    let input = vec![0u8; 16];
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (vec![MSG_VERSION], Ok(pine_string("v2.6.3"))),
        (vec![MSG_EMUCAP_INPUT_STATUS], Ok(input)),
        (
            vec![MSG_EMUCAP_MEMORY_CARD_STATUS],
            Ok(pine_memory_card_status(
                0,
                [(true, true, 2, 0, "Shared Folder"), (true, false, 0, 0, "")],
            )),
        ),
    ]);
    bridge.memory_card_dir = Some(tempfile::tempdir().unwrap().path().to_path_buf());
    let response = bridge.handle_request(Request::new(33, "status", json!({})));
    assert!(response.ok, "{response:?}");
    let card = &response.result.unwrap()["mounted_media"][0];
    assert_eq!(card["media_type"], "folder");
    assert_eq!(card["runtime_change_supported"], false);
    assert!(card.get("path").is_none());
}

#[test]
fn find_pattern_freezes_one_scan_and_restores_running_state_on_failure() {
    let mut read = vec![MSG_EMUCAP_READ_BYTES];
    read.extend_from_slice(&0x10u32.to_le_bytes());
    read.extend_from_slice(&6u32.to_le_bytes());
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(0u32.to_le_bytes().to_vec())),
        (vec![MSG_EMUCAP_PAUSE], Ok(vec![])),
        (
            read,
            Err(Pcsx2BridgeError::Emulator("short host read".into())),
        ),
        (vec![MSG_EMUCAP_RESUME], Ok(vec![])),
    ]);
    let response = bridge.handle_request(Request::new(
        25,
        "find_pattern",
        json!({"memory_type":"ee", "start":"0x10", "length":6, "hex":"aabb"}),
    ));
    assert_eq!(response.error.unwrap().kind, "emulator_error");
}

#[test]
fn find_pattern_reports_region_relative_addresses_and_match_truncation() {
    let mut read = vec![MSG_EMUCAP_READ_BYTES];
    read.extend_from_slice(&0x10u32.to_le_bytes());
    read.extend_from_slice(&6u32.to_le_bytes());
    let mut bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (read, Ok(vec![0xaa, 0xbb, 0, 0xaa, 0xbb, 0])),
    ]);
    let response = bridge.handle_request(Request::new(
        26,
        "find_pattern",
        json!({
            "memory_type":"ee",
            "start":"0x10",
            "length":6,
            "hex":"aabb",
            "max_matches":1
        }),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["matches"], json!([0x10]));
    assert_eq!(result["truncated_matches"], true);
}

struct ScreenshotPine {
    first: bool,
}

impl PineTransport for ScreenshotPine {
    fn transact(&mut self, request: &[u8]) -> BridgeResult<Vec<u8>> {
        if self.first {
            self.first = false;
            assert_eq!(request, [MSG_EMUCAP_VERSION]);
            return Ok([REQUIRED_HOST_API.to_le_bytes(), 1u32.to_le_bytes()].concat());
        }
        assert_eq!(request.first(), Some(&MSG_EMUCAP_SCREENSHOT));
        let length = u32::from_le_bytes(request[1..5].try_into().unwrap()) as usize;
        let path = std::str::from_utf8(&request[5..5 + length]).unwrap();
        let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
            .unwrap();
        std::fs::write(path, png).unwrap();
        let mut reply = Vec::new();
        reply.extend_from_slice(&1u32.to_le_bytes());
        reply.extend_from_slice(&1u32.to_le_bytes());
        reply.extend_from_slice(&99u64.to_le_bytes());
        reply.extend_from_slice(&99u64.to_le_bytes());
        Ok(reply)
    }
}

#[test]
fn screenshot_returns_current_frame_png_with_provenance() {
    let mut bridge = Pcsx2Bridge::with_identity(
        ScreenshotPine { first: true },
        None,
        Some("ps2-test".into()),
        None,
    )
    .unwrap();
    bridge.launch_id = Some("launch-test".into());
    let response = bridge.handle_request(Request::new(27, "screenshot", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["format"], "png");
    assert_eq!(result["width"], 1);
    assert_eq!(result["frame_before"], 99);
    assert_eq!(result["freshness"], "current");
    assert_eq!(result["generation"], "launch-test");
    assert!(result["png_base64"].as_str().unwrap().starts_with("iVBOR"));
}

struct DumpPine {
    initialized: bool,
    reads: usize,
}

impl PineTransport for DumpPine {
    fn transact(&mut self, request: &[u8]) -> BridgeResult<Vec<u8>> {
        match request[0] {
            MSG_EMUCAP_VERSION if !self.initialized => {
                self.initialized = true;
                Ok([REQUIRED_HOST_API.to_le_bytes(), 1u32.to_le_bytes()].concat())
            }
            MSG_STATUS => Ok(1u32.to_le_bytes().to_vec()),
            MSG_EMUCAP_READ_BYTES => {
                let length = u32::from_le_bytes(request[5..9].try_into().unwrap()) as usize;
                self.reads += 1;
                Ok(vec![self.reads as u8; length])
            }
            opcode => panic!("unexpected opcode {opcode:#x}"),
        }
    }
}

#[test]
fn dump_memory_streams_complete_ee_region_and_writes_manifest_last() {
    let temp = tempfile::tempdir().unwrap();
    let mut bridge = Pcsx2Bridge::with_identity(
        DumpPine {
            initialized: false,
            reads: 0,
        },
        None,
        None,
        None,
    )
    .unwrap();
    let response =
        bridge.handle_request(Request::new(28, "dump_memory", json!({"path":temp.path()})));
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(
        std::fs::metadata(temp.path().join("ee.bin")).unwrap().len(),
        PCSX2_EE_RAM_SIZE
    );
    let regions: Value =
        serde_json::from_slice(&std::fs::read(temp.path().join("regions.json")).unwrap()).unwrap();
    assert_eq!(regions[0]["memory_type"], "ee");
    assert_eq!(regions[0]["size"], PCSX2_EE_RAM_SIZE);
    assert!(!temp.path().join(".ee.bin.partial").exists());
}

#[test]
fn breakpoint_crud_uses_exact_native_ranges_and_rejects_lossy_options() {
    let mut set = vec![MSG_EMUCAP_SET_BREAKPOINT];
    set.extend_from_slice(&2u32.to_le_bytes());
    set.extend_from_slice(&0x100u32.to_le_bytes());
    set.extend_from_slice(&0x103u32.to_le_bytes());
    let mut clear = vec![MSG_EMUCAP_CLEAR_BREAKPOINT];
    clear.extend_from_slice(&2u32.to_le_bytes());
    clear.extend_from_slice(&0x100u32.to_le_bytes());
    clear.extend_from_slice(&0x103u32.to_le_bytes());
    let mut bridge = bridge(vec![(set, Ok(vec![])), (clear, Ok(vec![]))]);

    let armed = bridge.handle_request(Request::new(
        30,
        "set_breakpoint",
        json!({
            "kind":"write",
            "memory_type":"ee",
            "start":"0x100",
            "end":"0x103",
            "pause_on_hit":true,
        }),
    ));
    assert!(armed.ok, "{:?}", armed.error);
    assert_eq!(armed.result.unwrap()["id"], 1);
    let listed = bridge.handle_request(Request::new(31, "list_breakpoints", json!({})));
    assert_eq!(listed.result.unwrap()["breakpoints"][0]["end"], 0x103);
    let cleared = bridge.handle_request(Request::new(32, "clear_breakpoint", json!({"id":1})));
    assert_eq!(cleared.result.unwrap()["cleared"], 1);

    for params in [
        json!({"kind":"exec", "memory_type":"ee", "start":"0x1000", "pause_on_hit":false}),
        json!({"kind":"exec", "memory_type":"ee", "start":"0x1000", "snapshot":["ee:0:4"]}),
        json!({"kind":"write", "memory_type":"ee", "start":0, "value":1}),
    ] {
        let rejected = bridge.handle_request(Request::new(33, "set_breakpoint", params));
        assert_eq!(rejected.error.unwrap().kind, "bad_params");
    }
}

#[test]
fn breakpoint_budget_bounds_mixed_pine_registrations_before_mutation() {
    fn command(method: u8, i: u32) -> Vec<u8> {
        let mut bytes = vec![method];
        for word in [i % 3, i * 32, i * 32] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes
    }
    let mut expectations = (0..128)
        .map(|i| (command(MSG_EMUCAP_SET_BREAKPOINT, i), Ok(vec![])))
        .collect::<Vec<_>>();
    expectations.push((command(MSG_EMUCAP_CLEAR_BREAKPOINT, 0), Ok(vec![])));
    expectations.push((command(MSG_EMUCAP_SET_BREAKPOINT, 128), Ok(vec![])));
    let mut bridge = bridge(expectations);
    for i in 0..128 {
        let kind = ["exec", "read", "write"][i % 3];
        assert_eq!(
            bridge
                .set_breakpoint(&json!({"kind":kind,"memory_type":"ee","start":i*32}))
                .unwrap()["id"],
            i + 1
        );
    }
    assert!(bridge
        .set_breakpoint(&json!({"kind":"write","memory_type":"ee","start":4096}))
        .unwrap_err()
        .to_string()
        .contains("128"));
    assert_eq!(bridge.next_breakpoint_id, 129);
    bridge.clear_breakpoint(&json!({"id":1})).unwrap();
    assert_eq!(
        bridge
            .set_breakpoint(&json!({"kind":"write","memory_type":"ee","start":4096}))
            .unwrap()["id"],
        129
    );
    assert_eq!(bridge.breakpoints.len(), 128);
}

#[test]
fn exec_breakpoint_requires_ee_and_rejects_a_canonical_alias_duplicate() {
    let mut set = vec![MSG_EMUCAP_SET_BREAKPOINT];
    set.extend_from_slice(&0u32.to_le_bytes());
    set.extend_from_slice(&0x8000_1000u32.to_le_bytes());
    set.extend_from_slice(&0x8000_1000u32.to_le_bytes());
    let mut clear = vec![MSG_EMUCAP_CLEAR_BREAKPOINT];
    clear.extend_from_slice(&0u32.to_le_bytes());
    clear.extend_from_slice(&0x8000_1000u32.to_le_bytes());
    clear.extend_from_slice(&0x8000_1000u32.to_le_bytes());
    let mut bridge = bridge(vec![(set, Ok(vec![])), (clear, Ok(vec![]))]);

    let missing_type = bridge.handle_request(Request::new(
        34,
        "set_breakpoint",
        json!({"kind":"exec", "start":"0x80001000"}),
    ));
    assert_eq!(missing_type.error.unwrap().kind, "bad_params");

    let armed = bridge.handle_request(Request::new(
        35,
        "set_breakpoint",
        json!({"kind":"exec", "memory_type":"ee", "start":"0x80001000"}),
    ));
    assert!(armed.ok, "{:?}", armed.error);
    assert_eq!(armed.result.unwrap()["memory_type"], "ee");

    let alias = bridge.handle_request(Request::new(
        36,
        "set_breakpoint",
        json!({"kind":"exec", "memory_type":"ee", "start":"0x00001000"}),
    ));
    assert_eq!(alias.error.unwrap().kind, "bad_params");

    let cleared = bridge.handle_request(Request::new(37, "clear_breakpoint", json!({"id":1})));
    assert_eq!(cleared.result.unwrap()["cleared"], 1);
}

#[test]
fn access_breakpoints_reject_ambiguous_same_kind_ranges_before_mutation() {
    fn set_command(kind: u32, start: u32, end: u32) -> Vec<u8> {
        let mut command = vec![MSG_EMUCAP_SET_BREAKPOINT];
        command.extend_from_slice(&kind.to_le_bytes());
        command.extend_from_slice(&start.to_le_bytes());
        command.extend_from_slice(&end.to_le_bytes());
        command
    }

    let mut bridge = bridge(vec![
        (set_command(1, 0x100, 0x1ff), Ok(vec![])),
        (set_command(2, 0x180, 0x18f), Ok(vec![])),
        (set_command(1, 0x20f, 0x21e), Ok(vec![])),
    ]);
    let armed = bridge.handle_request(Request::new(
        38,
        "set_breakpoint",
        json!({"kind":"read", "memory_type":"ee", "start":0x100, "end":0x1ff}),
    ));
    assert_eq!(armed.result.unwrap()["id"], 1);

    for (start, end) in [
        (0x100, 0x1ff),
        (0x120, 0x13f),
        (0x080, 0x220),
        (0x080, 0x100),
        (0x1ff, 0x220),
        (0x200, 0x20e),
    ] {
        let rejected = bridge.handle_request(Request::new(
            39,
            "set_breakpoint",
            json!({"kind":"read", "memory_type":"ee", "start":start, "end":end}),
        ));
        let error = rejected.error.unwrap();
        assert_eq!(error.kind, "bad_params");
        assert!(error.message.contains("id 1"));
        assert!(error.message.contains("same EE memory access"));
    }

    let unchanged = bridge.handle_request(Request::new(40, "list_breakpoints", json!({})));
    let listed = unchanged.result.unwrap();
    assert_eq!(listed["breakpoints"].as_array().unwrap().len(), 1);
    assert_eq!(listed["breakpoints"][0]["id"], 1);

    let other_kind = bridge.handle_request(Request::new(
        41,
        "set_breakpoint",
        json!({"kind":"write", "memory_type":"ee", "start":0x180, "end":0x18f}),
    ));
    assert_eq!(other_kind.result.unwrap()["id"], 2);

    let separated = bridge.handle_request(Request::new(
        42,
        "set_breakpoint",
        json!({"kind":"read", "memory_type":"ee", "start":0x20f, "end":0x21e}),
    ));
    assert_eq!(separated.result.unwrap()["id"], 3);
}

#[test]
fn poll_events_returns_exact_access_and_frozen_register_snapshot() {
    let mut set = vec![MSG_EMUCAP_SET_BREAKPOINT];
    set.extend_from_slice(&1u32.to_le_bytes());
    set.extend_from_slice(&0x200u32.to_le_bytes());
    set.extend_from_slice(&0x20fu32.to_le_bytes());
    let mut events = Vec::new();
    events.extend_from_slice(&1u32.to_le_bytes());
    events.extend_from_slice(&3u32.to_le_bytes());
    events.extend_from_slice(&1u32.to_le_bytes());
    events.extend_from_slice(&0x1000u32.to_le_bytes());
    events.extend_from_slice(&0x208u32.to_le_bytes());
    events.extend_from_slice(&4u32.to_le_bytes());
    for register in 0u64..34 {
        events.extend_from_slice(&register.to_le_bytes());
    }
    events.extend_from_slice(&[0u8; 16]);
    let mut applied = nominal_pacing_payload();
    applied[4..8].copy_from_slice(&5_000u32.to_le_bytes());
    applied[8..12].copy_from_slice(&0.5f32.to_bits().to_le_bytes());
    let mut setter = vec![0x96];
    setter.extend_from_slice(&50u32.to_le_bytes());
    let mut bridge = bridge(vec![
        (set, Ok(vec![])),
        (vec![0x95], Ok(nominal_pacing_payload())),
        (
            setter,
            Ok(pacing_transaction_payload(
                nominal_pacing_payload(),
                applied,
            )),
        ),
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (vec![MSG_EMUCAP_POLL_EVENTS], Ok(events)),
    ]);
    bridge.handle_request(Request::new(
        34,
        "set_breakpoint",
        json!({"kind":"read", "memory_type":"ee", "start":0x200, "end":0x20f}),
    ));

    // A native breakpoint stop remains pending while pacing is changed.
    let changed = bridge
        .execution_speed(&json!({"mode":"limited","percent":50}))
        .unwrap();
    assert_eq!(changed["state"], "frozen");
    assert_eq!(changed["execution_speed"]["percent"], 50);
    let polled = bridge.handle_request(Request::new(35, "poll_events", json!({})));
    let result = polled.result.unwrap();
    assert_eq!(result["dropped"], 3);
    assert_eq!(result["events"][0]["type"], "breakpoint_hit");
    assert_eq!(result["events"][0]["breakpoint_id"], 1);
    assert_eq!(result["events"][0]["pc"], 0x1000);
    assert_eq!(result["events"][0]["address"], 0x208);
    assert_eq!(result["events"][0]["regs"]["cpu.sp"], 29);
    assert_eq!(result["events"][0]["regs"]["cpu.lo"], 33);
}

#[test]
fn call_stack_is_frozen_only_and_preserves_outer_to_inner_frames() {
    let mut stack = Vec::new();
    stack.extend_from_slice(&1u32.to_le_bytes());
    stack.extend_from_slice(&2u32.to_le_bytes());
    for values in [
        [0x1000u32, 0x0ff0, 0x2000, 0x20],
        [0x1100u32, 0x10f0, 0x1fe0, u32::MAX],
    ] {
        for value in values {
            stack.extend_from_slice(&value.to_le_bytes());
        }
    }
    let mut frozen_bridge = bridge(vec![
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (vec![MSG_EMUCAP_CALL_STACK], Ok(stack)),
    ]);
    let response = frozen_bridge.handle_request(Request::new(36, "call_stack", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["valid"], true);
    assert_eq!(result["depth"], 2);
    assert_eq!(result["call_stack"][0]["pc"], 0x1000);
    assert_eq!(result["call_stack"][1]["stack_size"], -1);

    let mut running = bridge(vec![(vec![MSG_STATUS], Ok(0u32.to_le_bytes().to_vec()))]);
    let rejected = running.handle_request(Request::new(37, "call_stack", json!({})));
    assert_eq!(rejected.error.unwrap().kind, "bad_state");
}

#[test]
fn reset_is_one_terminal_native_command_and_leaves_ps2_frozen() {
    let mut bridge = bridge(vec![(
        vec![MSG_EMUCAP_RESET],
        Ok(0xbfc0_0000u32.to_le_bytes().to_vec()),
    )]);
    let response = bridge.handle_request(Request::new(38, "reset", json!({})));
    assert_eq!(
        response.result.unwrap(),
        json!({
            "status":"completed",
            "state":"frozen",
            "post_reset_pc":0xbfc0_0000u32,
        })
    );
}

fn frame_advance_reply(advanced: u32, reason: u32) -> Vec<u8> {
    [advanced.to_le_bytes(), reason.to_le_bytes()].concat()
}

#[test]
fn frame_step_accepts_shared_limit_and_preserves_partial_outcomes() {
    for (advanced, reason, status) in [
        (5000, 0, "completed"),
        (17, 1, "interrupted"),
        (31, 2, "interrupted"),
    ] {
        let mut request = vec![MSG_EMUCAP_FRAME_ADVANCE];
        request.extend_from_slice(&(MAX_SYNC_ADVANCE_COUNT as u32).to_le_bytes());
        let mut bridge = bridge(vec![
            (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
            (request, Ok(frame_advance_reply(advanced, reason))),
        ]);
        let response = bridge.handle_request(Request::new(
            1,
            "step",
            json!({"count": MAX_SYNC_ADVANCE_COUNT}),
        ));
        assert!(response.ok, "{response:?}");
        let result = response.result.unwrap();
        assert_eq!(result["advanced"], advanced);
        assert_eq!(result["status"], status);
        assert_eq!(result["state"], "frozen");
    }
    for count in [0, MAX_SYNC_ADVANCE_COUNT + 1] {
        let mut bridge = bridge(vec![]);
        let response = bridge.handle_request(Request::new(1, "step", json!({"count": count})));
        assert_eq!(response.error.unwrap().kind, "bad_params");
    }
}

#[test]
fn interrupted_probe_does_not_read_memory_or_claim_completion() {
    let path = absolute_state_path("base.p2s");
    let mut load = vec![MSG_EMUCAP_LOAD_STATE];
    load.extend_from_slice(&(path.len() as u32).to_le_bytes());
    load.extend_from_slice(path.as_bytes());
    let mut request = vec![MSG_EMUCAP_FRAME_ADVANCE];
    request.extend_from_slice(&120u32.to_le_bytes());
    let mut bridge = bridge(vec![
        (vec![MSG_EMUCAP_PAUSE], Ok(vec![])),
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (load, Ok(vec![])),
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
        (request, Ok(frame_advance_reply(17, 1))),
    ]);
    let response = bridge.handle_request(Request::new(
        1,
        "probe",
        json!({"state":path,
        "frame":120,"memory_type":"ee","address":0,"length":1}),
    ));
    assert!(response.ok, "{response:?}");
    let result = response.result.unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["completed_frames"], 17);
    assert!(result.get("hex").is_none());
}

#[test]
fn frame_step_rejects_inconsistent_native_completion() {
    for payload in [
        vec![],
        frame_advance_reply(2, 0),
        frame_advance_reply(5001, 0),
        frame_advance_reply(5000, 1),
        frame_advance_reply(2, 3),
    ] {
        let mut request = vec![MSG_EMUCAP_FRAME_ADVANCE];
        request.extend_from_slice(&5000u32.to_le_bytes());
        let mut bridge = bridge(vec![
            (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
            (request, Ok(payload)),
        ]);
        let response = bridge.handle_request(Request::new(1, "step", json!({"count":5000})));
        assert_eq!(response.error.unwrap().kind, "bridge_error");
    }
}

#[cfg(unix)]
#[test]
fn long_pine_exchange_uses_its_budget_then_restores_normal_timeout() {
    use std::os::unix::net::UnixListener;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("pine.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let host = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 5];
        stream.read_exact(&mut request).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        stream.write_all(&[5, 0, 0, 0, 0]).unwrap();
        stream.read_exact(&mut request).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    });
    let mut pine = PineSocket::connect(1, Some(&path), Duration::from_millis(20)).unwrap();
    assert!(pine
        .transact_with_timeout(&[MSG_STATUS], Duration::from_secs(2))
        .is_ok());
    assert!(pine.transact(&[MSG_STATUS]).is_err());
    assert!(pine.is_terminal());
    host.join().unwrap();
}

#[test]
fn pacing_readback_failure_closes_control_after_native_mutation() {
    let valid = |nominal: u32, target: f32| {
        let mut payload = nominal_pacing_payload();
        payload[4..8].copy_from_slice(&nominal.to_le_bytes());
        payload[8..12].copy_from_slice(&target.to_bits().to_le_bytes());
        payload
    };
    for (after, healthy) in [
        (vec![0], false),
        (valid(10_000, 1.0), false), // native setter did not apply
        (valid(5_000, 1.0), false),  // effective target overrides nominal
        (valid(5_000, f32::NAN), false),
        (valid(5_000, 0.5), true),
    ] {
        let mut setter = vec![0x96];
        setter.extend_from_slice(&50u32.to_le_bytes());
        let parsed =
            after.len() == 28 && f32::from_le_bytes(after[8..12].try_into().unwrap()).is_finite();
        let mut exchanges = vec![
            (vec![0x95], Ok(nominal_pacing_payload())),
            (
                setter,
                Ok(pacing_transaction_payload(
                    nominal_pacing_payload(),
                    after.clone(),
                )),
            ),
        ];
        if parsed {
            exchanges.push((vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())));
        }
        let mut host = bridge(exchanges);
        let outcome = host.execution_speed(&json!({"mode":"limited","percent":50}));
        assert_eq!(outcome.is_ok(), healthy);
        assert_eq!(host.backend_terminal(), !healthy);
        if let Err(error) = outcome {
            assert!(error.to_string().contains("unverified"));
            assert!(error.to_string().contains("pre-command observation"));
        }
        assert!(host.pine.expected.is_empty());
    }
}

#[test]
fn memory_batch_uses_one_native_acquisition_and_rejects_malformed_payload() {
    for length in [0usize, 7, 15, 16, 18, 19, 20] {
        let mut body = vec![0x97];
        for n in [2u32, 16, 2, 0, 1] {
            body.extend_from_slice(&n.to_le_bytes());
        }
        let mut payload = 7u64.to_le_bytes().to_vec();
        payload.extend_from_slice(&123u64.to_le_bytes());
        payload.extend_from_slice(&[1, 2, 255]);
        payload.resize(length, 0);
        let mut host = bridge(vec![
            (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
            (body, Ok(payload)),
        ]);
        let result = host.read_memory_batch(&json!({"ranges":[
            {"memory_type":"ee","address":16,"length":2},
            {"memory_type":"ee","address":0,"length":1}
        ]}));
        if length != 19 {
            assert!(result.is_err());
            assert!(host.backend_terminal());
        } else {
            let reply = result.unwrap();
            assert_eq!(reply["reads"][0]["hex"], "0102");
            assert_eq!(reply["reads"][1]["hex"], "ff");
        }
    }
}

fn pacing_transaction_payload(before: Vec<u8>, mut after: Vec<u8>) -> Vec<u8> {
    if after.len() == 28 {
        let revision = u64::from_le_bytes(before[12..20].try_into().unwrap())
            .wrapping_add(u64::from(before[..12] != after[..12]));
        after[12..20].copy_from_slice(&revision.to_le_bytes());
    }
    [0u32.to_le_bytes().to_vec(), before, after].concat()
}

#[test]
fn pacing_previous_is_native_transaction_policy() {
    let probe = nominal_pacing_payload();
    let mut previous = probe.clone();
    previous[4..8].copy_from_slice(&25_000u32.to_le_bytes());
    previous[8..12].copy_from_slice(&2.5f32.to_le_bytes());
    let mut final_policy = probe.clone();
    final_policy[4..8].copy_from_slice(&5_000u32.to_le_bytes());
    final_policy[8..12].copy_from_slice(&0.5f32.to_le_bytes());
    let mut setter = vec![0x96];
    setter.extend_from_slice(&50u32.to_le_bytes());
    let mut host = bridge(vec![
        (vec![0x95], Ok(probe)),
        (
            setter,
            Ok(pacing_transaction_payload(previous, final_policy)),
        ),
        (vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())),
    ]);
    let reply = host
        .execution_speed(&json!({"mode":"limited","percent":50}))
        .unwrap();
    assert_eq!(reply["previous"]["percent"], 250);
    assert_eq!(reply["execution_speed"]["percent"], 50);
    assert!(!host.backend_terminal());
    assert!(host.pine.expected.is_empty());
}

#[test]
fn pacing_transaction_failure_retires_control_without_rollback() {
    let before = nominal_pacing_payload();
    let valid = pacing_transaction_payload(before.clone(), before.clone());
    let mut cases = vec![
        Ok(vec![]),
        Err(Pcsx2BridgeError::Protocol("reply lost".into())),
    ];
    for offset in [0, 4, 12, 16, 24, 32, 40, 44, 52] {
        let mut malformed = valid.clone();
        malformed[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        cases.push(Ok(malformed));
    }
    for payload in cases {
        let mut setter = vec![0x96];
        setter.extend_from_slice(&100u32.to_le_bytes());
        let mut host = bridge(vec![(vec![0x95], Ok(before.clone())), (setter, payload)]);
        let outcome = host.execution_speed(&json!({"mode":"limited","percent":100}));
        assert!(outcome.is_err());
        assert!(host.backend_terminal());
        assert!(host.pine.expected.is_empty());
    }
}

#[test]
fn pacing_legacy_host_is_rejected_before_control() {
    let host = Pcsx2Bridge::with_identity(
        FakePine::new(vec![(
            vec![MSG_EMUCAP_VERSION],
            Ok(7u32.to_le_bytes().to_vec()),
        )]),
        None,
        Some("old-ps2".into()),
        Some("token".into()),
    );
    assert!(host.is_err());
}

#[test]
fn pacing_verified_native_restoration_keeps_control_healthy() {
    let before = nominal_pacing_payload();
    let mut restored = pacing_transaction_payload(before.clone(), before.clone());
    restored[..4].copy_from_slice(&1u32.to_le_bytes());
    restored[44..52].copy_from_slice(&3u64.to_le_bytes());
    let mut setter = vec![0x96];
    setter.extend_from_slice(&50u32.to_le_bytes());
    let mut host = bridge(vec![(vec![0x95], Ok(before)), (setter, Ok(restored))]);
    let error = host
        .execution_speed(&json!({"mode":"limited","percent":50}))
        .unwrap_err();
    assert!(error.to_string().contains("failed_restored"));
    assert!(!host.backend_terminal());
    assert_eq!(host.native_pacing().unwrap().public()["percent"], 100);
}

#[test]
fn batch_epochs_separate_same_clock_load_and_reset_dispatch() {
    let mut batch = vec![0x97];
    for v in [1u32, 0, 1] {
        batch.extend_from_slice(&v.to_le_bytes());
    }
    let payload = [
        7u64.to_le_bytes().to_vec(),
        123u64.to_le_bytes().to_vec(),
        vec![0xaa],
    ]
    .concat();
    let path = absolute_state_path("epoch.p2s");
    let mut load = vec![MSG_EMUCAP_LOAD_STATE];
    load.extend_from_slice(&(path.len() as u32).to_le_bytes());
    load.extend_from_slice(path.as_bytes());
    let mut replies = Vec::new();
    for op in [None, Some("load_state"), Some("reset"), Some("load_state")] {
        if op == Some("load_state") {
            replies.push((vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())));
            replies.push((load.clone(), Ok(vec![])));
        }
        if op == Some("reset") {
            replies.push((vec![MSG_EMUCAP_RESET], Ok(123u32.to_le_bytes().to_vec())));
        }
        for _ in 0..2 {
            replies.push((vec![MSG_STATUS], Ok(1u32.to_le_bytes().to_vec())));
            replies.push((batch.clone(), Ok(payload.clone())));
        }
    }
    let mut host = bridge(replies);
    let mut previous = None;
    for op in [None, Some("load_state"), Some("reset"), Some("load_state")] {
        if let Some(method) = op {
            let r = host.handle_request(Request::new(1, method, json!({"path":path})));
            assert!(r.ok, "{:?}", r.error);
        }
        let mut current = None;
        for _ in 0..2 {
            let r = host.handle_request(Request::new(
                2,
                "read_memory_batch",
                json!({"ranges":[{"memory_type":"ee","address":0,"length":1}]}),
            ));
            assert!(r.ok, "{:?}", r.error);
            let b = r.result.unwrap()["boundary"].clone();
            assert_eq!(b["clocks"][0]["value"], 123);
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
}
