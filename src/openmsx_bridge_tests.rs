use std::fs;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tempfile::TempDir;

use super::*;

struct FakeControl {
    commands: Arc<Mutex<Vec<String>>>,
    frame: u64,
    backend_frame: u64,
    raster_info: String,
    pc: u64,
    clock_epoch: String,
    paused: bool,
    muted: bool,
    ignore_mute_write: bool,
    breaked: bool,
    terminal: bool,
    keymatrix: [u8; 12],
    ignore_keyboard_release: bool,
    joystick_owners: [Option<u8>; 2],
    native_breakpoints: Vec<String>,
    frame_probe: Option<[String; 4]>,
    frame_probe_inventory_override: Option<String>,
    next_breakpoint: u64,
    next_watchpoint: u64,
    debugger_drain: String,
    inventory_override: Option<String>,
    fail_once: Option<String>,
    media_target: PathBuf,
    disk_change_failure: bool,
    /// throttle, speed, fastforward, fullspeedwhenloading as the native Tcl variables hold them.
    pacing: [String; 4],
    policy_revision: u64,
    batch_reply: Option<String>,
    /// Native `apply_policy` error text, such as a restored or unrestored partial update.
    pacing_apply_error: Option<String>,
    pacing_apply_reply: Option<String>,
    lose_policy_reply: bool,
    stop_after_policy: Option<(bool, bool, String)>,
    /// Values the native setter actually keeps, modelling a silent clamp.
    pacing_clamp: Option<[String; 4]>,
    restore_failure: bool,
    advance_during_save: bool,
    external_write_after_apply: bool,
    /// Frames reached before a frame advance hits its host deadline.
    advance_deadline_after: Option<u64>,
    machine: String,
    machine_type: String,
}

impl FakeControl {
    fn new(
        commands: Arc<Mutex<Vec<String>>>,
        fail_once: Option<&str>,
        media_target: PathBuf,
    ) -> Self {
        Self {
            commands,
            frame: 10,
            backend_frame: 10,
            raster_info: "10 0 -1 6d616368696e6531 1 16384".into(),
            pc: 0x4000,
            clock_epoch: String::new(),
            paused: true,
            muted: true,
            ignore_mute_write: false,
            breaked: false,
            terminal: false,
            keymatrix: [0xff; 12],
            ignore_keyboard_release: false,
            joystick_owners: [None; 2],
            native_breakpoints: Vec::new(),
            frame_probe: None,
            frame_probe_inventory_override: None,
            next_breakpoint: 1,
            next_watchpoint: 1,
            debugger_drain: hex::encode("0\n"),
            inventory_override: None,
            fail_once: fail_once.map(str::to_owned),
            media_target,
            disk_change_failure: false,
            pacing: ["false".into(), "100".into(), "false".into(), "false".into()],
            policy_revision: 0,
            batch_reply: None,
            pacing_apply_error: None,
            pacing_apply_reply: None,
            lose_policy_reply: false,
            stop_after_policy: None,
            pacing_clamp: None,
            restore_failure: false,
            advance_during_save: false,
            external_write_after_apply: false,
            advance_deadline_after: None,
            machine: "C-BIOS_MSX2+".into(),
            machine_type: "MSX2+".into(),
        }
    }
}

impl FakeControl {
    fn policy(&self) -> String {
        format!("{}|{}", self.policy_revision, self.pacing.join("|"))
    }

    fn boundary(&self) -> String {
        format!(
            "machine1|{}.5|{}|{}|{}",
            self.frame,
            self.frame,
            self.paused,
            u8::from(self.breaked)
        )
    }
}

impl OpenMsxControl for FakeControl {
    fn set_request_cancellation(&mut self, _: crate::live::link::RequestCancellation) {}
    fn set_command_deadline(&mut self, _: Option<std::time::Instant>) {}
    fn command(&mut self, command: &str) -> BridgeResult<String> {
        self.commands.lock().unwrap().push(command.to_string());
        if self.fail_once.as_deref() == Some(command) {
            self.fail_once = None;
            return Err(OpenMsxBridgeError::Emulator(format!(
                "injected failure for {command}"
            )));
        }
        let result = match command {
            "::emucap::policy" => self.policy(),
            "::emucap::observe_policy" => format!("{};{}", self.boundary(), self.policy()),
            "::emucap::boundary" => self.boundary(),
            command if command.starts_with("::emucap::apply_policy ") => {
                if let Some(error) = &self.pacing_apply_error {
                    return Err(OpenMsxBridgeError::Emulator(format!("openMSX rejected `{command}`: {error}")));
                }
                let args: Vec<_> = command.split_whitespace().skip(1).collect();
                let (before, previous) = (self.boundary(), self.policy());
                self.pacing = self.pacing_clamp.clone().unwrap_or_else(|| {
                    [args[0].into(), args[1].into(), "false".into(), "false".into()]
                });
                self.policy_revision += 4;
                let reply = [before, previous, self.policy(), self.boundary()].join(";");
                self.policy_revision += u64::from(self.external_write_after_apply);
                if let Some((paused, breaked, event)) = self.stop_after_policy.take() {
                    self.paused = paused;
                    self.breaked = breaked;
                    self.debugger_drain = event;
                }
                if self.lose_policy_reply {
                    return Err(OpenMsxBridgeError::Protocol("lost apply reply".into()));
                }
                self.pacing_apply_reply.clone().unwrap_or(reply)
            }
            command if command.starts_with("::emucap::restore_policy ") => {
                let args: Vec<_> = command.split_whitespace().skip(1).collect();
                if args[0].parse::<u64>().unwrap() != self.policy_revision {
                    return Err(OpenMsxBridgeError::Emulator(format!(
                        "openMSX rejected `{command}`: emucap-policy-conflict {}", self.policy())));
                }
                if self.restore_failure {
                    return Err(OpenMsxBridgeError::Emulator("restore failure".into()));
                }
                self.pacing = [args[1].into(), args[2].into(), args[3].into(), args[4].into()];
                self.policy_revision += 4;
                format!("{};{}", self.policy(), self.boundary())
            }
            command if command.starts_with("set emucap_batch [list [::emucap::boundary]];") => {
                if let Some(reply) = &self.batch_reply { return Ok(reply.clone()); }
                if !(self.paused && self.breaked) {
                    return Err(OpenMsxBridgeError::Emulator("batch requires frozen state".into()));
                }
                let mut parts = vec![self.boundary()];
                for chunk in command.split("[debug read_block ").skip(1) {
                    let args: Vec<_> = chunk.split(']').next().unwrap().split_whitespace().collect();
                    let length: usize = args.last().unwrap().parse().unwrap();
                    parts.push("00".repeat(length));
                }
                parts.push(self.boundary());
                parts.join(";")
            }
            "openmsx_info version" => "openMSX 22.0".into(),
            "machine_info config_name" => self.machine.clone(),
            "machine_info type" => self.machine_type.clone(),
            "dict get [machine_info device [lindex [dict get [machine_info extension [lindex [carta] 1]] devices] 0]] actualSHA1" => {
                use sha1::Digest;
                hex::encode(sha1::Sha1::digest(fs::read(&self.media_target)?))
            }
            "binary encode hex [encoding convertto utf-8 [dict get [machine_info media carta] target]]"
            | "binary encode hex [encoding convertto utf-8 [dict get [machine_info media diska] target]]" => {
                hex::encode(self.media_target.to_string_lossy().as_bytes())
            }
            command if command.starts_with("diskmanipulator savedsk diska ") || command.starts_with("diska insert ") => {
                let encoded = command.split("binary decode hex ").nth(1).unwrap().trim_end_matches(']');
                let path = PathBuf::from(String::from_utf8(hex::decode(encoded).unwrap()).unwrap());
                if command.starts_with("diska insert ") {
                    self.media_target = path;
                } else {
                    fs::copy(&self.media_target, path)?;
                }
                String::new()
            }
            "diska eject" => {
                self.media_target = PathBuf::new();
                if self.disk_change_failure {
                    return Err(OpenMsxBridgeError::Emulator("injected error after eject".into()));
                }
                String::new()
            }
            "openmsx_update enable setting"
            | "set throttle off"
            | "set renderer SDLGL-PP"
            | "set renderer none"
            | "set emucap_raster_capture true; set deinterlace false; set deflicker false; set videosource MSX"
            | "debug step" => {
                if command == "debug step" {
                    self.pc = self.pc.wrapping_add(1);
                    self.breaked = true;
                    self.paused = false;
                }
                String::new()
            }
            "set mute on" | "set mute off" => {
                if !self.ignore_mute_write {
                    self.muted = command == "set mute on";
                }
                self.muted.to_string()
            }
            "set mute" => self.muted.to_string(),
            input::INPUT_OBSERVATION_COMMAND => [
                self.keymatrix[2], self.keymatrix[6], self.keymatrix[7], self.keymatrix[8],
                self.joystick_owners[0].map(|mask| 0x80 | mask).unwrap_or(0),
                self.joystick_owners[1].map(|mask| 0x80 | mask).unwrap_or(0),
                self.joystick_owners[0].unwrap_or(0x3f), self.joystick_owners[1].unwrap_or(0x3f),
            ].iter().map(u8::to_string).collect::<Vec<_>>().join(" "),
            "debug break" => {
                self.breaked = true;
                String::new()
            }
            "debug cont" => {
                self.breaked = false;
                self.paused = false;
                String::new()
            }
            "set pause on" | "set power on; set pause on" => {
                self.paused = true;
                "true".into()
            }
            "set pause off" => {
                self.paused = false;
                "false".into()
            }
            "set pause" => {
                if self.paused {
                    "true".into()
                } else {
                    "false".into()
                }
            }
            "format \"%s|%s\" [set pause] [debug breaked]" => format!(
                "{}|{}",
                if self.paused { "true" } else { "false" },
                if self.breaked { 1 } else { 0 }
            ),
            "debug size memory" => "65536".into(),
            "debug size VRAM" => "131072".into(),
            "debug size {Main RAM}" => "524288".into(),
            "debug size emucap_joystick_override" => "2".into(),
            "machine_info VDP_frame_count" => self.backend_frame.to_string(),
            command if command.contains("[machine_info VDP_emucap_raster_frame]") => self.raster_info.clone(),
            "::emucap::frame_seq" => self.frame.to_string(),
            "::emucap::cancel_frame" => String::new(),
            "::emucap::frame_debug" => format!(
                "{} {{}} {} {} {{}}",
                self.frame,
                self.paused,
                u8::from(self.breaked)
            ),
            "debug probe list" => "emucap.vdp_frame_boundary".into(),
            "::emucap::frame_probe_inventory" => self
                .frame_probe_inventory_override
                .clone()
                .unwrap_or_else(|| {
                    hex::encode(
                        self.frame_probe
                            .as_ref()
                            .map(|fields| format!("{}\n", fields.join("|")))
                            .unwrap_or_default(),
                    )
                }),
            "debug probe set_bp {emucap.vdp_frame_boundary} {} {::emucap::frame_tick}" => {
                let id = "pp#1".to_string();
                self.frame_probe = Some([
                    id.clone(),
                    "emucap.vdp_frame_boundary".into(),
                    String::new(),
                    "::emucap::frame_tick".into(),
                ]);
                id
            }
            "debug breaked" => {
                if self.breaked {
                    "1".into()
                } else {
                    "0".into()
                }
            }
            command if command.starts_with("set ::emucap::clock_epoch ") => {
                self.clock_epoch = command.split_whitespace().last().unwrap().to_owned();
                self.clock_epoch.clone()
            }
            "::emucap::cpu_sample" => format!("0,0,0,0,0,0,0,0,0,0,{},0,0,0,0,0|{}@9600|{}", self.pc, self.clock_epoch, self.frame),
            "reg PC" => self.pc.to_string(),
            command if command.starts_with("reg ") => "0".into(),
            command if command.starts_with("namespace eval ::emucap ") => String::new(),
            command if command.starts_with("::emucap::set_spec ") => String::new(),
            command if command.starts_with("::emucap::unset_spec ") => String::new(),
            "::emucap::inventory" => self
                .inventory_override
                .clone()
                .unwrap_or_else(|| hex::encode(self.native_breakpoints.join("\n"))),
            "::emucap::drain" => {
                let drained = self.debugger_drain.clone();
                self.debugger_drain = hex::encode("0\n");
                drained
            }
            command if command.starts_with("debug breakpoint create ") => {
                let address = fake_decimal_after(command, "-address ");
                let public_id = fake_decimal_after(command, "::emucap::hit ");
                let native_id = format!("bp#{}", self.next_breakpoint);
                self.next_breakpoint += 1;
                self.native_breakpoints
                    .push(format!("{native_id}|x|{address}|{address}|{public_id}"));
                native_id
            }
            command if command.starts_with("debug watchpoint create ") => {
                let public_id = fake_decimal_after(command, "::emucap::hit ");
                let kind = if command.contains("-type read_mem") {
                    "r"
                } else {
                    "w"
                };
                let address = command
                    .split("-address {")
                    .nth(1)
                    .and_then(|tail| tail.split('}').next())
                    .unwrap();
                let mut parts = address.split_whitespace();
                let start = parts.next().unwrap();
                let end = parts.next().unwrap_or(start);
                let native_id = format!("wp#{}", self.next_watchpoint);
                self.next_watchpoint += 1;
                self.native_breakpoints
                    .push(format!("{native_id}|{kind}|{start}|{end}|{public_id}"));
                native_id
            }
            command
                if command.starts_with("debug breakpoint remove ")
                    || command.starts_with("debug watchpoint remove ") =>
            {
                let native_id = command.split_whitespace().last().unwrap();
                self.native_breakpoints
                    .retain(|entry| !entry.starts_with(&format!("{native_id}|")));
                String::new()
            }
            command if command.starts_with("set emucap_dasm ") => {
                let address = fake_decimal_after(command, "debug disasm ");
                format!("{}|3e,01", hex::encode(format!("LD A,#1 ; {address:04X}")))
            }
            command if command.starts_with("debug read keymatrix ") => {
                let row = command
                    .split_whitespace()
                    .last()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                self.keymatrix[row].to_string()
            }
            command if command.starts_with("debug read emucap_joystick_override ") => {
                let index = command
                    .split_whitespace()
                    .last()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                self.joystick_owners[index]
                    .map(|mask| 0x80 | mask)
                    .unwrap_or(0)
                    .to_string()
            }
            command if command.starts_with("debug read joystickports ") => {
                let index = command
                    .split_whitespace()
                    .last()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                self.joystick_owners[index].unwrap_or(0x3f).to_string()
            }
            command if command.starts_with("debug write emucap_joystick_override ") => {
                let parts = command.split_whitespace().collect::<Vec<_>>();
                let index = parts[3].parse::<usize>().unwrap();
                let encoded = parts[4].parse::<u8>().unwrap();
                self.joystick_owners[index] = (encoded != 0xff).then_some(encoded);
                String::new()
            }
            command if command.contains("store_machine [machine] $emucap_path") => {
                let (_, tail) = command.split_once("binary decode hex ").unwrap();
                let (encoded, _) = tail.split_once(']').unwrap();
                let path = String::from_utf8(hex::decode(encoded).unwrap()).unwrap();
                fs::write(path, b"native save")?;
                if self.advance_during_save {
                    self.pc += 1;
                }
                String::new()
            }
            command if command.contains("restore_machine $emucap_path") => {
                self.joystick_owners = [None; 2];
                String::new()
            }
            "activate_machine $newID; set pause on"
            | "activate_machine $oldID; set pause on; debug break"
            | "delete_machine $oldID" | "delete_machine $newID" => String::new(),
            command if command.starts_with("binary encode hex [debug read_block ") => {
                let length = command
                    .trim_end_matches(']')
                    .split_whitespace()
                    .last()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                "00".repeat(length)
            }
            command if command.starts_with("keymatrixup ") => {
                let parts = command.split_whitespace().collect::<Vec<_>>();
                let row = parts[1].parse::<usize>().unwrap();
                let mask = parts[2].parse::<u8>().unwrap();
                if !self.ignore_keyboard_release { self.keymatrix[row] |= mask; }
                String::new()
            }
            command if command.starts_with("keymatrixdown ") => {
                let parts = command.split_whitespace().collect::<Vec<_>>();
                let row = parts[1].parse::<usize>().unwrap();
                let mask = parts[2].parse::<u8>().unwrap();
                self.keymatrix[row] &= !mask;
                String::new()
            }
            command
                if command.starts_with("debug write_block ") || command.starts_with("reset;") =>
            {
                String::new()
            }
            other => {
                return Err(OpenMsxBridgeError::Protocol(format!(
                    "unexpected fake command: {other}"
                )))
            }
        };
        Ok(result)
    }

    fn advance_frames(&mut self, count: u64) -> BridgeResult<()> {
        if let Some(reached) = self.advance_deadline_after {
            self.frame += reached;
            self.paused = false;
            return Err(OpenMsxBridgeError::HostDeadline(
                "fake host deadline".into(),
            ));
        }
        self.frame += count;
        self.backend_frame = self.backend_frame.checked_add(count).unwrap_or(1);
        self.paused = true;
        self.breaked = false;
        Ok(())
    }

    fn is_terminal(&self) -> bool {
        self.terminal
    }

    fn child_pid(&self) -> u32 {
        4242
    }
}

fn fake_decimal_after(command: &str, marker: &str) -> u64 {
    command
        .split(marker)
        .nth(1)
        .and_then(|tail| tail.split_whitespace().next())
        .unwrap()
        .trim_matches(|ch: char| !ch.is_ascii_digit())
        .parse()
        .unwrap()
}

fn fixture(display: bool) -> (OpenMsxBridge<FakeControl>, Arc<Mutex<Vec<String>>>, TempDir) {
    fixture_with_failure(display, None)
}

fn new_test_bridge(
    control: FakeControl,
    session: &PreparedSession,
    runtime_home: &Path,
    display: bool,
    sound: bool,
) -> OpenMsxBridge<FakeControl> {
    try_new_test_bridge(control, session, runtime_home, display, sound).unwrap()
}

fn try_new_test_bridge(
    control: FakeControl,
    session: &PreparedSession,
    runtime_home: &Path,
    display: bool,
    sound: bool,
) -> Result<OpenMsxBridge<FakeControl>, OpenMsxBridgeError> {
    let _env_lock = crate::test_env::lock_env();
    let _env =
        crate::test_env::EnvGuard::new(&["EMUCAP_FAILURE_FILE", "EMUCAP_NAME", "EMUCAP_LAUNCH_ID"]);
    for key in ["EMUCAP_FAILURE_FILE", "EMUCAP_NAME", "EMUCAP_LAUNCH_ID"] {
        std::env::remove_var(key);
    }
    OpenMsxBridge::new(control, session, runtime_home, display, sound)
}

#[cfg_attr(windows, allow(clippy::permissions_set_readonly_false))]
fn reinterpret_fixture_as_writable_disk(bridge: &mut OpenMsxBridge<FakeControl>) {
    bridge.session.media.kind = MediaKind::Disk;
    let mut permissions = fs::metadata(&bridge.session.media.mounted_path)
        .unwrap()
        .permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o600);
    }
    #[cfg(windows)]
    permissions.set_readonly(false);
    fs::set_permissions(&bridge.session.media.mounted_path, permissions).unwrap();
}

fn fixture_with_failure(
    display: bool,
    fail_once: Option<&str>,
) -> (OpenMsxBridge<FakeControl>, Arc<Mutex<Vec<String>>>, TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let rom = temp.path().join("game.rom");
    fs::write(&rom, b"openmsx-test-rom").unwrap();
    let prepared = crate::launch::openmsx::prepare_session(
        crate::launch::openmsx::OpenMsxProfile::CbiosMsx2p,
        &rom,
        temp.path(),
        "bridge-fixture",
        None,
    )
    .unwrap();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let control = FakeControl::new(
        Arc::clone(&commands),
        fail_once,
        prepared.session.media.mounted_path.clone(),
    );
    let bridge = new_test_bridge(control, &prepared.session, temp.path(), display, false);
    (bridge, commands, temp)
}

fn result(response: Response) -> Value {
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

#[test]
fn hello_advertises_only_the_display_proven_screenshot_surface() {
    let (mut visible, _, _) = fixture(true);
    let visible_hello = result(visible.handle_request(Request::new(1, "hello", json!({}))));
    assert_eq!(visible_hello["build"], crate::build_identity::BUILD_HASH);
    assert_eq!(visible_hello["host_api"], OPENMSX_HOST_API);
    assert!(visible_hello["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "screenshot"));
    assert_eq!(
        crate::contracts::validate_advertisement(
            &crate::contracts::advertisement_from_hello(&visible_hello),
            Some("openmsx-rust-xml"),
            Some("msx"),
            &visible_hello["methods"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
        )
        .state,
        "validated"
    );

    let (mut headless, _, _) = fixture(false);
    let headless_hello = result(headless.handle_request(Request::new(2, "hello", json!({}))));
    assert!(!headless_hello["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "screenshot"));
    assert!(!headless_hello["contracts"]["active_exceptions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == "openmsx.screenshot.frozen-only"));
}

#[test]
fn memory_access_checks_region_end_before_contacting_openmsx() {
    let (mut bridge, commands, _) = fixture(false);
    let read = result(bridge.handle_request(Request::new(
        1,
        "read_memory",
        json!({"memory_type":"memory", "address":65535, "length":1}),
    )));
    assert_eq!(read["hex"], "00");

    let before = commands.lock().unwrap().len();
    let rejected = bridge.handle_request(Request::new(
        2,
        "read_memory",
        json!({"memory_type":"memory", "address":65535, "length":2}),
    ));
    assert!(!rejected.ok);
    assert_eq!(rejected.error.unwrap().kind, "bad_params");
    assert_eq!(commands.lock().unwrap().len(), before + 1);
    assert!(!commands.lock().unwrap()[before..]
        .iter()
        .any(|command| command.starts_with("binary encode hex [debug read_block ")));

    let oversized = bridge.handle_request(Request::new(
        3,
        "read_memory",
        json!({"memory_type":"ram", "address":0, "length":16385}),
    ));
    assert!(!oversized.ok);
    assert!(oversized.error.unwrap().message.contains("exceeds 16384"));
}

#[test]
fn frame_and_instruction_steps_end_frozen_at_measured_boundaries() {
    let (mut bridge, commands, _) = fixture(false);
    let frame = result(bridge.handle_request(Request::new(
        1,
        "step",
        json!({"unit":"frames", "count":2, "cpu":"z80"}),
    )));
    assert_eq!(frame["frame_before"], 10);
    assert_eq!(frame["frame"], 12);
    assert_eq!(frame["state"], "frozen");

    let instruction = result(bridge.handle_request(Request::new(
        2,
        "step",
        json!({"unit":"instructions", "count":2}),
    )));
    assert_eq!(instruction["pc_before"], 0x4000);
    assert_eq!(instruction["pc"], 0x4002);
    assert_eq!(instruction["state"], "frozen");
    assert_eq!(
        commands
            .lock()
            .unwrap()
            .iter()
            .filter(|command| command.as_str() == "debug step")
            .count(),
        2
    );
}

#[test]
fn exact_frame_step_uses_adapter_sequence_across_backend_counter_reset() {
    let (mut bridge, _, _) = fixture(false);
    let before = result(bridge.handle_request(Request::new(1, "status", json!({}))))["frame"]
        .as_u64()
        .unwrap();
    bridge.control.backend_frame = u64::MAX;
    let stepped =
        result(bridge.handle_request(Request::new(2, "step", json!({"unit":"frames", "count":2}))));
    bridge.control.backend_frame = 1;
    assert_eq!(stepped["frame_before"], before);
    assert_eq!(stepped["frame"], before + 2);
    assert_eq!(stepped["count"], 2);
}

#[test]
fn frame_monitor_uses_one_exact_native_vsync_probe_and_fails_closed_on_drift() {
    let (mut bridge, commands, _temp) = fixture(false);
    let initial = commands.lock().unwrap().clone();
    assert!(initial.iter().any(|command| command == "debug probe list"));
    assert_eq!(
        initial
            .iter()
            .filter(|command| {
                command.as_str()
                    == "debug probe set_bp {emucap.vdp_frame_boundary} {} {::emucap::frame_tick}"
            })
            .count(),
        1
    );

    bridge.control.frame_probe_inventory_override =
        Some(hex::encode("pp#1|emucap.vdp_frame_boundary||debug break\n"));
    let reset = bridge.handle_request(Request::new(1, "reset", json!({})));
    assert!(!reset.ok);
    let message = reset.error.unwrap().message;
    assert!(
        message.contains("native frame monitor identity changed"),
        "{message}"
    );
    assert!(bridge.backend_terminal());
}

#[test]
fn save_only_publishes_bytes_if_the_frozen_coordinate_survives_serialization() {
    let (mut bridge, _, temp) = fixture(false);
    let path = temp.path().join("existing.state");
    fs::write(&path, b"previous").unwrap();
    bridge.control.advance_during_save = true;
    let err = bridge.save_state(&json!({"path":path})).unwrap_err();
    assert!(err.to_string().contains("coordinate changed"), "{err}");
    assert_eq!(fs::read(&path).unwrap(), b"previous");
    bridge.control.advance_during_save = false;
    let saved = bridge.save_state(&json!({"path":path})).unwrap();
    let observed = &saved["serialization_observation"];
    assert_eq!(observed["before"], observed["after"]);
    assert_eq!(observed["bytes"], 11);
    assert_eq!(fs::read(&path).unwrap(), b"native save");
}

#[test]
fn load_state_preserves_the_transferred_private_frame_monitor() {
    let (mut bridge, commands, temp) = fixture(false);
    let state_path = temp.path().join("frame-monitor-restore.oms");
    fs::write(&state_path, b"fixture").unwrap();
    let loaded =
        result(bridge.handle_request(Request::new(1, "load_state", json!({"path":state_path}))));
    assert_eq!(loaded["state"], "frozen");
    assert_eq!(
        commands
            .lock()
            .unwrap()
            .iter()
            .filter(|command| {
                command.as_str()
                    == "debug probe set_bp {emucap.vdp_frame_boundary} {} {::emucap::frame_tick}"
            })
            .count(),
        1
    );
    assert_eq!(
        bridge.control.frame_probe.as_ref().unwrap()[3],
        "::emucap::frame_tick"
    );
}

#[test]
fn rejected_candidate_keeps_original_state_epoch_and_debugger_usable() {
    let (mut bridge, commands, temp) = fixture(false);
    let state_path = temp.path().join("rejected.state");
    fs::write(&state_path, b"fixture").unwrap();
    let epoch = bridge.capture_epoch.clone();
    let cpu = result(bridge.handle_request(Request::new(1, "get_state", json!({}))));
    bridge.control.fail_once = Some("activate_machine $newID; set pause on".into());
    let rejected = bridge.handle_request(Request::new(2, "load_state", json!({"path":state_path})));
    assert!(!rejected.ok);
    assert!(rejected
        .error
        .unwrap()
        .message
        .contains("original frozen machine retained"));
    assert!(!bridge.backend_terminal());
    assert_eq!(bridge.capture_epoch, epoch);
    assert_eq!(
        cpu,
        result(bridge.handle_request(Request::new(3, "get_state", json!({}))))
    );
    assert!(!commands
        .lock()
        .unwrap()
        .iter()
        .any(|s| s == "delete_machine $oldID"));
    result(bridge.handle_request(Request::new(4, "step", json!({"frames":1}))));
}

#[test]
fn persistent_keyboard_input_releases_with_an_empty_set() {
    let (mut bridge, commands, _) = fixture(false);
    let held = result(bridge.handle_request(Request::new(
        1,
        "set_input",
        json!({"buttons":["space", "up"]}),
    )));
    assert_eq!(held["input_override"], true);
    assert!(commands
        .lock()
        .unwrap()
        .iter()
        .any(|command| command == "keymatrixdown 8 33"));
    let status = result(bridge.handle_request(Request::new(2, "status", json!({}))));
    assert_eq!(status["input_matrix"]["8"], 0xde);

    let released =
        result(bridge.handle_request(Request::new(3, "set_input", json!({"buttons":[]}))));
    assert_eq!(released["mode"], "native");
    assert_eq!(released["input_override"], false);
    let status = result(bridge.handle_request(Request::new(4, "status", json!({}))));
    assert_eq!(status["input_matrix"]["8"], 0xff);
}

#[test]
fn joystick_ports_have_independent_readback_checked_owners() {
    let (mut bridge, _, _) = fixture(false);
    let first = result(bridge.handle_request(Request::new(
        1,
        "set_input",
        json!({"port":1, "buttons":["up", "fire1"]}),
    )));
    assert_eq!(first["device"], "joystick");
    assert_eq!(first["active_low_mask"], 0x2e);

    let second = result(bridge.handle_request(Request::new(
        2,
        "set_input",
        json!({"port":2, "buttons":["b"]}),
    )));
    assert_eq!(second["active_low_mask"], 0x1f);

    let status = result(bridge.handle_request(Request::new(3, "status", json!({}))));
    assert_eq!(status["joystick_ports"][0]["engaged"], true);
    assert_eq!(status["joystick_ports"][0]["guest_value"], 0x2e);
    assert_eq!(status["joystick_ports"][1]["guest_value"], 0x1f);

    let released = result(bridge.handle_request(Request::new(
        4,
        "set_input",
        json!({"port":1, "buttons":[]}),
    )));
    assert_eq!(released["mode"], "native");
    let status = result(bridge.handle_request(Request::new(5, "status", json!({}))));
    assert_eq!(status["joystick_ports"][0]["engaged"], false);
    assert_eq!(status["joystick_ports"][0]["guest_value"], 0x3f);
    assert_eq!(status["joystick_ports"][1]["engaged"], true);
}

#[test]
fn joystick_pulse_restores_persistent_owner_and_running_state() {
    let (mut bridge, commands, _) = fixture(false);
    result(bridge.handle_request(Request::new(
        1,
        "set_input",
        json!({"port":1, "buttons":["a"]}),
    )));
    result(bridge.handle_request(Request::new(2, "resume", json!({}))));
    let pulse = result(bridge.handle_request(Request::new(
        3,
        "press_buttons",
        json!({"port":1, "buttons":["right"], "frames":3}),
    )));
    assert_eq!(pulse["state"], "running");
    assert_eq!(pulse["restored_active_low_mask"], 0x2f);
    let status = result(bridge.handle_request(Request::new(4, "status", json!({}))));
    assert_eq!(status["state"], "running");
    assert_eq!(status["joystick_ports"][0]["guest_value"], 0x2f);

    let commands = commands.lock().unwrap();
    assert!(commands
        .iter()
        .any(|command| command == "debug write emucap_joystick_override 0 39"));
    assert!(commands
        .iter()
        .any(|command| command == "debug write emucap_joystick_override 0 47"));
}

#[test]
fn joystick_rejects_invalid_ports_and_opposite_directions_before_mutation() {
    let (mut bridge, commands, _) = fixture(false);
    let invalid = bridge.handle_request(Request::new(
        1,
        "set_input",
        json!({"port":3, "buttons":["a"]}),
    ));
    assert!(!invalid.ok);
    assert_eq!(invalid.error.unwrap().kind, "bad_params");

    let before = commands.lock().unwrap().len();
    let opposite = bridge.handle_request(Request::new(
        2,
        "set_input",
        json!({"port":1, "buttons":["up", "down"]}),
    ));
    assert!(!opposite.ok);
    assert_eq!(opposite.error.unwrap().kind, "bad_params");
    assert_eq!(commands.lock().unwrap().len(), before);

    result(bridge.handle_request(Request::new(
        3,
        "set_input",
        json!({"port":1, "buttons":["up"]}),
    )));
    let conflicting_pulse = bridge.handle_request(Request::new(
        4,
        "press_buttons",
        json!({"port":1, "buttons":["down"], "frames":2}),
    ));
    assert!(!conflicting_pulse.ok);
    assert_eq!(conflicting_pulse.error.unwrap().kind, "bad_params");
    let status = result(bridge.handle_request(Request::new(5, "status", json!({}))));
    assert_eq!(status["joystick_ports"][0]["guest_value"], 0x3e);
}

#[test]
fn joystick_write_failure_rolls_back_to_native() {
    let (mut bridge, _, _) =
        fixture_with_failure(false, Some("debug write emucap_joystick_override 0 46"));
    let set = bridge.handle_request(Request::new(
        1,
        "set_input",
        json!({"port":1, "buttons":["up", "a"]}),
    ));
    assert!(!set.ok);
    assert_eq!(set.error.unwrap().kind, "emulator_error");
    let status = result(bridge.handle_request(Request::new(2, "status", json!({}))));
    assert_eq!(status["joystick_ports"][0]["engaged"], false);
    assert_eq!(status["joystick_ports"][0]["guest_value"], 0x3f);
}

#[test]
fn load_state_reapplies_nonserialized_joystick_owners() {
    let (mut bridge, commands, temp) = fixture(false);
    result(bridge.handle_request(Request::new(
        1,
        "set_input",
        json!({"port":1, "buttons":["up", "a"]}),
    )));
    result(bridge.handle_request(Request::new(
        2,
        "set_input",
        json!({"port":2, "buttons":["b"]}),
    )));
    let state_path = temp.path().join("restore.oms");
    std::fs::write(&state_path, b"fixture").unwrap();
    let loaded =
        result(bridge.handle_request(Request::new(3, "load_state", json!({"path":state_path}))));
    assert_eq!(loaded["state"], "frozen");

    let status = result(bridge.handle_request(Request::new(4, "status", json!({}))));
    assert_eq!(status["joystick_ports"][0]["guest_value"], 0x2e);
    assert_eq!(status["joystick_ports"][1]["guest_value"], 0x1f);
    let commands = commands.lock().unwrap();
    let restore = commands
        .iter()
        .position(|command| command.contains("restore_machine $emucap_path"))
        .unwrap();
    assert!(commands[restore + 1..]
        .iter()
        .any(|command| command == "debug write emucap_joystick_override 0 46"));
    assert!(commands[restore + 1..]
        .iter()
        .any(|command| command == "debug write emucap_joystick_override 1 31"));
}

#[test]
fn foreign_savestate_machine_identity_terminates_the_generation() {
    let (mut bridge, _, temp) = fixture(false);
    let state_path = temp.path().join("foreign.oms");
    std::fs::write(&state_path, b"fixture").unwrap();
    bridge.control.machine = "Foreign_MSX".into();
    bridge.control.machine_type = "MSX".into();

    let loaded = bridge.handle_request(Request::new(1, "load_state", json!({"path":state_path})));
    assert!(!loaded.ok);
    assert_eq!(loaded.error.unwrap().kind, "emulator_error");
    assert!(bridge.backend_terminal());
}

#[test]
fn foreign_savestate_media_identity_terminates_the_generation() {
    let (mut bridge, _, temp) = fixture(false);
    let state_path = temp.path().join("foreign-media.oms");
    let foreign_rom = temp.path().join("foreign.rom");
    std::fs::write(&state_path, b"fixture").unwrap();
    std::fs::write(&foreign_rom, b"foreign-rom").unwrap();
    bridge.control.media_target = foreign_rom;

    let loaded = bridge.handle_request(Request::new(1, "load_state", json!({"path":state_path})));
    assert!(!loaded.ok);
    assert_eq!(loaded.error.unwrap().kind, "emulator_error");
    assert!(bridge.backend_terminal());
}

#[test]
fn pulse_restores_existing_hold_and_original_running_state() {
    let (mut bridge, commands, _) = fixture(false);
    result(bridge.handle_request(Request::new(1, "set_input", json!({"buttons":["space"]}))));
    result(bridge.handle_request(Request::new(2, "resume", json!({}))));
    let pulse = result(bridge.handle_request(Request::new(
        3,
        "press_buttons",
        json!({"buttons":["up"], "frames":3}),
    )));
    assert_eq!(pulse["state"], "running");
    assert_eq!(pulse["input_override"], true);

    let commands = commands.lock().unwrap();
    assert!(commands
        .iter()
        .any(|command| command == "keymatrixdown 8 33"));
    assert!(commands.iter().any(|command| command == "debug cont"));
    assert_eq!(
        commands.last().unwrap(),
        "format \"%s|%s\" [set pause] [debug breaked]"
    );
}

#[test]
fn pulse_setup_failure_restores_original_running_state() {
    let (mut bridge, commands, _) = fixture_with_failure(false, Some("keymatrixdown 8 1"));
    result(bridge.handle_request(Request::new(1, "resume", json!({}))));

    let pulse = bridge.handle_request(Request::new(
        2,
        "press_buttons",
        json!({"buttons":["space"], "frames":2}),
    ));
    assert!(!pulse.ok);
    assert_eq!(pulse.error.unwrap().kind, "emulator_error");

    let status = result(bridge.handle_request(Request::new(3, "status", json!({}))));
    assert_eq!(status["state"], "running");
    assert_eq!(status["input_override"], false);
    assert_eq!(
        commands
            .lock()
            .unwrap()
            .iter()
            .filter(|command| command.as_str() == "debug cont")
            .count(),
        2
    );
}

#[test]
fn resume_does_not_claim_running_when_debug_continue_fails() {
    let (mut bridge, commands, _) = fixture_with_failure(false, Some("debug cont"));
    let resumed = bridge.handle_request(Request::new(1, "resume", json!({})));
    assert!(!resumed.ok);
    assert_eq!(resumed.error.unwrap().kind, "emulator_error");
    assert!(!commands
        .lock()
        .unwrap()
        .iter()
        .any(|command| command == "set pause off"));

    let status = result(bridge.handle_request(Request::new(2, "status", json!({}))));
    assert_eq!(status["state"], "frozen");
}

#[test]
fn state_groups_and_cpu_selectors_fail_loudly() {
    let (mut bridge, _, _) = fixture(false);
    let groups = bridge.handle_request(Request::new(1, "get_state", json!({"groups":["video"]})));
    assert!(!groups.ok);
    assert_eq!(groups.error.unwrap().kind, "bad_params");

    let cpu = bridge.handle_request(Request::new(
        2,
        "step",
        json!({"unit":"instructions", "cpu":"r800"}),
    ));
    assert!(!cpu.ok);
    assert_eq!(cpu.error.unwrap().kind, "bad_params");
}

#[test]
fn debugger_capabilities_are_structured_and_contract_validated() {
    let (mut bridge, _, _) = fixture(false);
    let hello = result(bridge.handle_request(Request::new(1, "hello", json!({}))));
    for method in [
        "set_breakpoint",
        "clear_breakpoint",
        "list_breakpoints",
        "clear_all_breakpoints",
        "poll_events",
        "disassemble",
    ] {
        assert!(hello["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == method));
    }
    assert_eq!(hello["breakpoint_kinds"][0]["kind"], "exec");
    assert_eq!(hello["breakpoint_kinds"][0]["range_mode"], "exact");
    assert_eq!(hello["breakpoint_kinds"][1]["kind"], "read");
    assert_eq!(
        hello["contracts"]["active_exceptions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|value| *value == "openmsx.breakpoint.pausing-subset")
            .count(),
        1
    );
    assert_eq!(
        crate::contracts::validate_advertisement(
            &crate::contracts::advertisement_from_hello(&hello),
            Some("openmsx-rust-xml"),
            Some("msx"),
            &hello["methods"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
        )
        .state,
        "validated"
    );
}

#[test]
fn breakpoint_subset_and_overlap_are_rejected_before_native_mutation() {
    let (mut bridge, commands, _) = fixture(false);
    for params in [
        json!({"kind":"exec", "start":0x4000, "end":0x4001}),
        json!({"kind":"read", "memory_type":"ram", "start":0, "end":1}),
        json!({"kind":"write", "start":0, "pause_on_hit":false}),
        json!({"kind":"exec", "start":0, "condition":"A == 1"}),
        json!({"kind":"read", "start":0, "snapshot":["memory:65535:2"]}),
    ] {
        let response = bridge.handle_request(Request::new(1, "set_breakpoint", params));
        assert!(!response.ok);
        assert_eq!(response.error.unwrap().kind, "bad_params");
    }
    assert!(!commands.lock().unwrap().iter().any(|command| {
        command.starts_with("debug breakpoint create ")
            || command.starts_with("debug watchpoint create ")
    }));

    result(bridge.handle_request(Request::new(
        2,
        "set_breakpoint",
        json!({"kind":"read", "memory_type":"memory", "start":0x1000, "end":0x10ff}),
    )));
    let native_before = commands.lock().unwrap().len();
    let overlap = bridge.handle_request(Request::new(
        3,
        "set_breakpoint",
        json!({"kind":"read", "memory_type":"memory", "start":0x1080, "end":0x1100}),
    ));
    assert!(!overlap.ok);
    assert_eq!(overlap.error.unwrap().kind, "bad_params");
    assert_eq!(commands.lock().unwrap().len(), native_before);
}

#[test]
fn breakpoint_arm_list_clear_preserves_public_and_native_identity() {
    let (mut bridge, commands, _) = fixture(false);
    let armed = result(bridge.handle_request(Request::new(
        1,
        "set_breakpoint",
        json!({
            "kind":"exec",
            "start":0x4000,
            "snapshot":["memory:0x10:2", "vram:0x20:1"]
        }),
    )));
    assert_eq!(armed["id"], 1);
    assert_eq!(armed["native_id"], "bp#1");
    assert_eq!(armed["arm_state"], "armed");

    let listed = result(bridge.handle_request(Request::new(2, "list_breakpoints", json!({}))));
    assert_eq!(listed["breakpoints"][0]["id"], 1);
    assert_eq!(listed["breakpoints"][0]["native_id"], "bp#1");
    assert_eq!(listed["breakpoints"][0]["kind"], "exec");

    let cleared =
        result(bridge.handle_request(Request::new(3, "clear_breakpoint", json!({"id":1}))));
    assert_eq!(cleared["cleared"], 1);
    let listed = result(bridge.handle_request(Request::new(4, "list_breakpoints", json!({}))));
    assert!(listed["breakpoints"].as_array().unwrap().is_empty());

    let commands = commands.lock().unwrap();
    assert!(commands
        .iter()
        .any(|command| command.starts_with("::emucap::set_spec 1 ")));
    assert!(commands
        .iter()
        .any(|command| command == "debug breakpoint remove bp#1"));
    assert!(commands
        .iter()
        .any(|command| command == "::emucap::unset_spec 1"));
}

#[test]
fn breakpoint_event_is_atomic_and_drained_once() {
    let (mut bridge, _, _directory) = fixture(false);
    result(bridge.handle_request(Request::new(
        1,
        "set_breakpoint",
        json!({"kind":"exec", "start":0x4000, "snapshot":["memory:0x10:2"]}),
    )));
    bridge.control.breaked = true;
    bridge.control.paused = true;
    let hit_epoch = bridge.capture_epoch.clone();
    bridge.control.debugger_drain = hex::encode(format!(
        "0\n1|1|x|16384|-|-|1,2,3,4,5,6,7,8,9,10,16384,65534,11,12,1,1|m,16,2,aabb||{hit_epoch}@9007199254740993"
    ));
    bridge.reset().unwrap();
    assert_ne!(bridge.capture_epoch, hit_epoch);

    let first = result(bridge.handle_request(Request::new(2, "poll_events", json!({}))));
    assert_eq!(first["dropped"], 0);
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    assert_eq!(first["events"][0]["breakpoint_id"], 1);
    assert_eq!(first["events"][0]["pc"], 0x4000);
    assert_eq!(
        first["events"][0]["processor_observation"]["clock"]["value"],
        9_007_199_254_740_993_u64
    );
    assert_eq!(
        first["events"][0]["processor_observation"]["clock_epoch"],
        hit_epoch
    );
    assert_eq!(first["events"][0]["regs"]["SP"], 65534);
    assert_eq!(first["events"][0]["snapshot"][0]["memory_type"], "memory");
    assert_eq!(first["events"][0]["snapshot"][0]["hex"], "aabb");
    assert_eq!(first["events"][0]["evidence_complete"], true);

    let second = result(bridge.handle_request(Request::new(3, "poll_events", json!({}))));
    assert!(second["events"].as_array().unwrap().is_empty());
}

#[test]
fn temporal_request_does_not_claim_a_preexisting_hit() {
    let (mut bridge, commands, _) = fixture(false);
    result(bridge.handle_request(Request::new(
        1,
        "set_breakpoint",
        json!({"kind":"exec", "start":0x4000}),
    )));
    bridge.control.breaked = true;
    bridge.control.paused = true;
    bridge.control.debugger_drain = hex::encode(concat!(
        "0\n",
        "1|1|x|16384|-|-|1,2,3,4,5,6,7,8,9,10,16384,65534,11,12,1,1|||00000000000000000000000000@9600"
    ));
    let continues_before = commands
        .lock()
        .unwrap()
        .iter()
        .filter(|command| command.as_str() == "debug cont")
        .count();

    let step = bridge.handle_request(Request::new(2, "step", json!({"unit":"frames", "count":1})));
    assert!(!step.ok);
    assert_eq!(step.error.unwrap().kind, "bad_state");
    assert_eq!(
        commands
            .lock()
            .unwrap()
            .iter()
            .filter(|command| command.as_str() == "debug cont")
            .count(),
        continues_before
    );
    let events = result(bridge.handle_request(Request::new(3, "poll_events", json!({}))));
    assert_eq!(events["events"][0]["hit_seq"], 1);
}

#[test]
fn load_state_preserves_exact_native_breakpoint_set_or_fails_generation() {
    let (mut bridge, _, temp) = fixture(false);
    result(bridge.handle_request(Request::new(
        1,
        "set_breakpoint",
        json!({"kind":"write", "memory_type":"memory", "start":0x2000, "end":0x20ff}),
    )));
    let state_path = temp.path().join("debugger-restore.oms");
    fs::write(&state_path, b"fixture").unwrap();
    let loaded =
        result(bridge.handle_request(Request::new(2, "load_state", json!({"path":state_path}))));
    assert_eq!(loaded["state"], "frozen");
    let listed = result(bridge.handle_request(Request::new(3, "list_breakpoints", json!({}))));
    assert_eq!(listed["breakpoints"][0]["native_id"], "wp#1");

    bridge.control.inventory_override = Some(hex::encode("wp#999|w|8192|8447|1"));
    let failed = bridge.handle_request(Request::new(4, "reset", json!({})));
    assert!(!failed.ok);
    assert_eq!(failed.error.unwrap().kind, "emulator_error");
    assert!(bridge.backend_terminal());
}

#[test]
fn disassemble_uses_instruction_bytes_as_the_length_authority() {
    let (mut bridge, _, _) = fixture(false);
    let value = result(bridge.handle_request(Request::new(
        1,
        "disassemble",
        json!({"address":0x4000, "count":2}),
    )));
    assert_eq!(value["cpu"], "z80");
    assert_eq!(value["instructions"][0]["addr"], 0x4000);
    assert_eq!(value["instructions"][0]["bytes"], "3e01");
    assert_eq!(value["instructions"][1]["addr"], 0x4002);
}

#[test]
fn headless_screenshot_is_not_callable() {
    let (mut bridge, _, _) = fixture(false);
    let response = bridge.handle_request(Request::new(1, "screenshot", json!({})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "unsupported");
}

#[test]
fn xml_text_round_trip_preserves_command_metacharacters() {
    let command = "set x {a&b<c>d}";
    assert_eq!(xml_unescape(&xml_escape(command)), command);
    assert_eq!(
        tag_text("<reply result=\"ok\">a&amp;b&#x0a;c</reply>", "reply"),
        Some("a&b\nc".into())
    );
}

#[test]
fn standard_keyboard_matrix_positions_are_combined_per_row() {
    assert_eq!(
        row_masks(["space", "up", "right"]),
        BTreeMap::from([(8, 0xa1)])
    );
    assert_eq!(button_position("a"), (2, 0x40));
    assert_eq!(button_position("ctrl"), (6, 0x02));
}

#[path = "openmsx_debugger_tcl_tests.rs"]
mod debugger_tcl;

#[test]
fn debugger_failure_is_preserved_before_terminal_shutdown_and_write_errors_are_visible() {
    for writable in [true, false] {
        let (mut bridge, _, temp) = fixture(false);
        bridge.launch_id = Some("launch-failure-test".into());
        let path = temp.path().join("adapter-failure.json");
        if !writable {
            fs::create_dir(&path).unwrap();
        }
        bridge.failure_file = Some(path.clone());
        bridge.control.debugger_drain = hex::encode("0\nmalformed\n");
        let response = bridge.handle_request(Request::new(71, "poll_events", json!({})));
        assert!(!response.ok);
        assert_eq!(response.id, 71);
        assert!(bridge.backend_terminal());
        let error = response.error.unwrap().message;
        assert!(error.contains("debugger event has 1 fields instead of 10"));
        if writable {
            let failure: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(failure["launch_id"], "launch-failure-test");
            assert_eq!(failure["kind"], "adapter_internal_error");
            assert_eq!(failure["operation"], "poll_events");
            assert_eq!(failure["execution_state"], "frozen");
            assert_eq!(failure["active"], true);
            assert_eq!(failure["reason"], error);
            assert_eq!(failure["frame"], 10);
        } else {
            assert!(error.contains("failure context persistence failed"));
        }
    }
}

#[test]
fn actual_profile_advertisements_validate_without_broadening_to_turbor() {
    for profile in [
        OpenMsxProfile::CbiosMsx2p,
        OpenMsxProfile::Msx1,
        OpenMsxProfile::Msx2,
        OpenMsxProfile::Msx2p,
    ] {
        for display in [false, true] {
            let (mut bridge, _, _temp) = fixture(display);
            // Test the advertised profile, independently of real firmware admission.
            bridge.session.system = profile.system().into();
            bridge.session.machine = profile.machine().into();
            bridge.session.machine_type = profile.machine_type().into();
            bridge.control.machine = profile.machine().into();
            bridge.control.machine_type = profile.machine_type().into();
            let hello = result(bridge.handle_request(Request::new(1, "hello", json!({}))));
            let methods = hello["methods"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            let ad = crate::contracts::advertisement_from_hello(&hello);
            let valid = crate::contracts::validate_advertisement(
                &ad,
                Some("openmsx-rust-xml"),
                Some(profile.system()),
                &methods,
            );
            assert_eq!(
                valid.state,
                "validated",
                "{}: {:?}",
                profile.system(),
                valid.errors
            );
            for (adapter, system) in [
                ("other-adapter", profile.system()),
                ("openmsx-rust-xml", "msxtr"),
                ("openmsx-rust-xml", "psp"),
            ] {
                assert_ne!(
                    crate::contracts::validate_advertisement(
                        &ad,
                        Some(adapter),
                        Some(system),
                        &methods
                    )
                    .state,
                    "validated"
                );
            }
            let status = result(bridge.handle_request(Request::new(2, "status", json!({}))));
            assert_eq!(status["system"], profile.system());
            assert_eq!(status["input_buttons"]["system"], profile.system());
        }
    }
}

#[test]
fn unavailable_or_stale_raster_is_rejected_before_screenshot_file_creation() {
    for value in [
        "10 0 -1 6d31 1 16384",
        "10 0 5 6d31 1 16384",
        "10 0 9 6d31 0 16384",
        "invalid",
    ] {
        let (mut bridge, commands, directory) = fixture(true);
        bridge.control.raster_info = value.into();
        commands.lock().unwrap().clear();
        let rejected = bridge.handle_request(Request::new(1, "screenshot", json!({})));
        assert!(!rejected.ok, "{value}");
        assert!(!directory.path().join("screenshots").exists());
        assert!(!commands
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("screenshot -raw")));
        assert_eq!(bridge.control.frame, 10);
        assert_eq!(bridge.control.pc, 0x4000);
    }
}

#[test]
fn reset_and_machine_restore_allocate_distinct_raster_epochs() {
    let (mut bridge, _, directory) = fixture(true);
    let initial = bridge.capture_epoch.clone();
    result(bridge.handle_request(Request::new(1, "reset", json!({}))));
    let reset = bridge.capture_epoch.clone();
    assert_eq!(
        bridge.get_state(&json!({})).unwrap()["processor_observation"]["clock_epoch"],
        reset
    );
    assert_ne!(initial, reset);
    let path = directory.path().join("restore.state");
    fs::write(&path, b"fake native state").unwrap();
    result(bridge.handle_request(Request::new(2, "load_state", json!({"path":path}))));
    assert_ne!(reset, bridge.capture_epoch);
    assert_eq!(
        bridge.get_state(&json!({})).unwrap()["processor_observation"]["clock_epoch"],
        bridge.capture_epoch
    );
}

#[test]
fn recording_admission_checks_staged_rom_and_native_disk_bytes_before_execution() {
    use crate::bundle::recording_manifest::ContentIdentity;
    use sha2::Digest;

    let (mut bridge, commands, _temp) = fixture(false);
    let content = |bytes: &[u8]| ContentIdentity {
        bytes: bytes.len() as u64,
        sha1: Some(hex::encode(sha1::Sha1::digest(bytes))),
        sha256: Some(hex::encode(sha2::Sha256::digest(bytes))),
        path_hint: None,
    };
    let rom = content(b"openmsx-test-rom");
    bridge.require_recording_content(&rom).unwrap();
    std::fs::write(&bridge.session.media.source_path, b"changed-content!").unwrap();
    assert!(bridge
        .require_recording_content(&content(b"changed-content!"))
        .is_err());
    let wrong_digest = ContentIdentity {
        sha256: Some("00".repeat(32)),
        ..rom
    };
    assert!(bridge.require_recording_content(&wrong_digest).is_err());

    reinterpret_fixture_as_writable_disk(&mut bridge);
    let disk = content(&[0x42; 512]);
    bridge.session.media.source_sha1 = disk.sha1.clone().unwrap();
    bridge.session.media.source_size = disk.bytes;
    std::fs::write(&bridge.session.media.mounted_path, [0x42; 512]).unwrap();
    bridge.require_recording_content(&disk).unwrap();
    std::fs::write(&bridge.session.media.mounted_path, [0x43; 512]).unwrap();
    assert!(bridge.require_recording_content(&disk).is_err());
    bridge
        .change_media(&json!({"device":"diska", "eject":true}))
        .unwrap();
    assert!(bridge.require_recording_content(&disk).is_err());
    assert!(commands
        .lock()
        .unwrap()
        .iter()
        .any(|s| s.starts_with("diskmanipulator savedsk ")));
}

#[test]
fn disk_swap_preserves_writes_imports_exact_bytes_and_never_advances() {
    let (mut bridge, commands, temp) = fixture(false);
    reinterpret_fixture_as_writable_disk(&mut bridge);
    let original = bridge.session.media.mounted_path.clone();
    fs::write(&original, [0x5a; 512]).unwrap();
    let source = temp.path().join("data.dsk");
    fs::write(&source, [0xa5; 512]).unwrap();
    use sha1::Digest;
    let sha1 = hex::encode(sha1::Sha1::digest([0xa5; 512]));
    let result = bridge
        .change_media(&json!({"device":"diska", "path":source,"expected_sha1":sha1}))
        .unwrap();
    let preserved = PathBuf::from(result["previous"]["path"].as_str().unwrap());
    assert_eq!(fs::read(&preserved).unwrap(), [0x5a; 512]);
    assert_ne!(bridge.session.media.mounted_path, source);
    fs::write(&bridge.session.media.mounted_path, [0x77; 512]).unwrap();
    let ejected = bridge
        .change_media(&json!({"device":"diska", "eject":true}))
        .unwrap();
    assert!(bridge.disk_ejected);
    assert!(bridge
        .save_state(&json!({"path":temp.path().join("empty.state")}))
        .is_err());
    let written = PathBuf::from(ejected["previous"]["path"].as_str().unwrap());
    assert_eq!(fs::read(&written).unwrap(), [0x77; 512]);
    bridge
        .change_media(&json!({"device":"diska", "path":written}))
        .unwrap();
    assert!(!bridge.disk_ejected);
    assert_eq!(
        fs::read(&bridge.session.media.mounted_path).unwrap(),
        [0x77; 512]
    );
    assert_eq!(fs::read(source).unwrap(), [0xa5; 512]);
    assert_eq!(bridge.control.frame, 10);
    assert_eq!(bridge.control.pc, 0x4000);
    assert!(!commands
        .lock()
        .unwrap()
        .iter()
        .any(|c| c == "debug cont" || c == "set pause off"));
}

#[test]
fn disk_swap_preflight_and_native_rejection_keep_current_disk() {
    let (mut bridge, commands, temp) = fixture(false);
    reinterpret_fixture_as_writable_disk(&mut bridge);
    fs::write(&bridge.session.media.mounted_path, [0x55; 512]).unwrap();
    let original = bridge.session.media.mounted_path.clone();
    let source = temp.path().join("disk.dsk");
    fs::write(&source, [0; 512]).unwrap();
    for params in [
        json!({"device":"diskb", "path":source}),
        json!({"device":"diska", "path":source,"expected_sha1":"wrong"}),
        json!({"device":"diska", "path":"relative.dsk"}),
        json!({"device":"diska", "path":source,"eject":true}),
    ] {
        assert!(bridge.change_media(&params).is_err());
    }
    assert!(!commands
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.starts_with("diska ")));
    bridge.control.fail_once = Some("diska eject".into());
    assert!(bridge
        .change_media(&json!({"device":"diska","eject":true}))
        .is_err());
    assert_eq!(bridge.control.media_target, original);
    assert!(!bridge.backend_terminal());
    bridge.control.paused = false;
    bridge.control.breaked = false;
    assert!(bridge
        .change_media(&json!({"device":"diska","eject":true}))
        .is_err());
}

#[test]
fn disk_change_with_unverified_effect_is_terminal_and_preserves_recovery_bytes() {
    let (mut bridge, _, _temp) = fixture(false);
    reinterpret_fixture_as_writable_disk(&mut bridge);
    fs::write(&bridge.session.media.mounted_path, [0x7b; 512]).unwrap();
    bridge.control.disk_change_failure = true;
    let error = bridge
        .change_media(&json!({"device":"diska", "eject":true}))
        .unwrap_err();
    assert!(bridge.backend_terminal());
    assert!(error.to_string().contains("current_media=unverified"));
    assert!(error.to_string().contains("previous="));
    let scratch = bridge.runtime_home.join("state");
    let exported: Vec<_> = fs::read_dir(scratch)
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path().join("disk.dsk");
            path.is_file().then_some(path)
        })
        .collect();
    assert_eq!(exported.len(), 1);
    assert_eq!(fs::read(&exported[0]).unwrap(), [0x7b; 512]);
}

#[path = "openmsx_bridge/observation_tests.rs"]
mod observation;

#[test]
fn launch_audio_is_independent_of_display_and_read_back_from_native() {
    for display in [false, true] {
        for sound in [false, true] {
            let (bridge, _, temp) = fixture(display);
            let control = FakeControl::new(
                Arc::new(Mutex::new(Vec::new())),
                None,
                bridge.session.media.mounted_path.clone(),
            );
            let mut initialized =
                new_test_bridge(control, &bridge.session, temp.path(), display, sound);
            assert_eq!(
                initialized.status().unwrap()["diagnostics"]["audio_muted"],
                !sound
            );
            initialized.control.muted = sound;
            assert_eq!(
                initialized.status().unwrap()["diagnostics"]["audio_muted"],
                sound
            );
        }
    }
}

#[test]
fn launch_rejects_acknowledged_but_unapplied_audio_policy() {
    let (bridge, _, temp) = fixture(false);
    let mut control = bridge.control;
    control.ignore_mute_write = true;
    let initialized = try_new_test_bridge(control, &bridge.session, temp.path(), false, true);
    assert!(matches!(
        initialized,
        Err(OpenMsxBridgeError::Emulator(message)) if message.contains("did not apply")
    ));
}

#[test]
fn status_reads_input_in_one_native_command_and_preserves_ownership_checks() {
    let (mut bridge, commands, _temp) = fixture(false);
    commands.lock().unwrap().clear();
    bridge.status().unwrap();
    let calls = commands.lock().unwrap().clone();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.as_str() == input::INPUT_OBSERVATION_COMMAND)
            .count(),
        1
    );
    assert!(!calls.iter().any(|c| c.starts_with("debug read keymatrix ")
        || c.starts_with("debug read joystickports ")
        || c.starts_with("debug read emucap_joystick_override ")));
    bridge.control.joystick_owners[1] = Some(0x2f);
    assert!(
        matches!(bridge.status(), Err(OpenMsxBridgeError::Protocol(message))
        if message.contains("ownership diverged"))
    );
}

#[test]
fn native_input_observation_requires_complete_valid_bytes_and_owner_encoding() {
    let observed = input::parse_input_observation("191 253 127 222 0 175 63 47").unwrap();
    assert_eq!(observed.matrix, json!({"2":191,"6":253,"7":127,"8":222}));
    assert_eq!(observed.owners, [None, Some(47)]);
    assert_eq!(observed.guest_values, [63, 47]);
    for invalid in [
        "",
        "1 2 3 4 0 0 5",
        "1 2 3 4 0 0 5 6 7",
        "256 2 3 4 0 0 5 6",
        "1 2 3 4 1 0 5 6",
        "1 2 3 4 0 192 5 6",
        "1 2 3 4 0 0 -1 6",
        "1 2 3 4 0 0 x 6",
    ] {
        assert!(
            input::parse_input_observation(invalid).is_err(),
            "{invalid}"
        );
    }
}

#[path = "openmsx_bridge/temporal_owner_tests.rs"]
mod temporal_owner;

#[test]
fn managed_recording_hello_is_admitted_by_the_tcp_and_broker_capability_parser() {
    let (mut bridge, _, _generation) = fixture_with_failure(false, None);
    let capability =
        super::recording::capability(false, false, false, false, false, false, false).unwrap();
    bridge.recording = Some(capability.clone());
    let hello = bridge.hello().unwrap();
    let registry = crate::event_contracts::EventContractRegistry::builtin().unwrap();
    let methods = bridge.methods();
    assert!(methods.contains(&"record_window"));
    assert!(!methods.contains(&"abort_recording"));
    let admitted = crate::live::recording_capability::RecordingCapability::from_hello(
        hello.get("recording"),
        &registry,
    )
    .unwrap();
    assert_eq!(admitted, Some(capability));
}
