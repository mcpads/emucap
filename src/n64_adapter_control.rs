//! Input, screenshot, and native state operations for the N64 frontend.

use std::collections::BTreeSet;
use std::ffi::{c_int, c_void, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};

use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::*;

type PauseFn = unsafe extern "C" fn(c_int) -> c_int;
static STATE_PAUSE: std::sync::Mutex<Option<PauseFn>> = std::sync::Mutex::new(None);
static STATE_PAUSE_ARMED: AtomicBool = AtomicBool::new(false);
static STATE_PAUSE_RESULT: AtomicI32 = AtomicI32::new(-1);
pub(super) fn configure_state_pause(f: PauseFn) {
    STATE_PAUSE_ARMED.store(false, Ordering::Release);
    *STATE_PAUSE.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}
pub(super) extern "C" fn pause_on_state_boundary() {
    if STATE_PAUSE_ARMED.swap(false, Ordering::AcqRel) {
        let pause = *STATE_PAUSE.lock().unwrap_or_else(|e| e.into_inner());
        let result = pause.map_or(-1, |f| unsafe { f(M64P_DBG_RUNSTATE_PAUSED) });
        STATE_PAUSE_RESULT.store(result, Ordering::Release);
    }
}
impl Mupen64PlusHost {
    fn complete_state_job(
        &mut self,
        result: &AtomicI32,
        operation: &'static str,
    ) -> N64Result<Value> {
        let before = UPDATE_COUNT.load(Ordering::Acquire);
        STATE_PAUSE_RESULT.store(-1, Ordering::Release);
        STATE_PAUSE_ARMED.store(true, Ordering::Release);
        let outcome = (|| {
            self.resume(&json!({}))?;
            wait_until(operation, OPERATION_DEADLINE, || {
                result.load(Ordering::Acquire) != -1
                    && STATE_PAUSE_RESULT.load(Ordering::Acquire) == 0
                    && UPDATE_COUNT.load(Ordering::Acquire) > before
                    && unsafe { (self.api.debug_get_state)(M64P_DBG_RUN_STATE) }
                        == M64P_DBG_RUNSTATE_PAUSED
            })?;
            self.frame_paused = false;
            self.frozen = true;
            operation_result(result, operation)?;
            Ok(json!({"frame":self.public_frame()}))
        })();
        STATE_PAUSE_ARMED.store(false, Ordering::Release);
        outcome
    }

    pub(super) fn set_input(&mut self, params: &Value) -> N64Result<Value> {
        self.require_connected()?;
        let state = self.validate_input(params)?;
        if params.get("_input_scope").and_then(Value::as_str) != Some("release") {
            self.require_no_pending_poll_replay()?;
        }
        if let Some(action) = params.get("_input_scope").and_then(Value::as_str) {
            let token = params
                .pointer("/_temporal_owner/operation_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    N64Error::BadParams("input scope requires authenticated parent".into())
                })?;
            if !self
                .producer_ownership
                .as_ref()
                .and_then(|owner| owner.active_parent_key())
                .is_some_and(|key| {
                    serde_json::to_value(key).ok().as_ref() == params.get("_temporal_owner")
                })
            {
                return Err(N64Error::BadState(
                    "input scope has no active parent".into(),
                ));
            }
            match action {
                "validate" => return Ok(json!({"status":"validated"})),
                "acquire" => {
                    self.require_frozen("controller input acquire")?;
                    self.input_baseline = Some((token.to_string(), self.controller.clone()));
                }
                "release" => {
                    if self
                        .input_baseline
                        .as_ref()
                        .is_some_and(|(owner, _)| owner != token)
                    {
                        return Err(N64Error::Busy);
                    }
                    self.restore_input_baseline()?;
                    return Ok(json!({"status":"completed"}));
                }
                _ => unreachable!(),
            }
        }
        self.publish_controller(state)?;
        let mut result = self.controller.public();
        result["status"] = json!("completed");
        result["override_engaged"] = json!(self.controller.engaged);
        Ok(result)
    }

    pub(super) fn press_buttons(&mut self, params: &Value) -> N64Result<Value> {
        require_port_zero(params)?;
        self.require_connected()?;
        self.require_no_pending_poll_replay()?;
        let pulse = normalize_buttons(params.get("buttons"))?;
        if pulse.is_empty() {
            return Err(N64Error::BadParams(
                "press_buttons requires at least one button".into(),
            ));
        }
        let frames = optional_num(params, "frames")?.unwrap_or(1);
        if !(1..=MAX_INPUT_PULSE_FRAMES).contains(&frames) {
            return Err(N64Error::BadParams(format!(
                "press_buttons frames must be in 1..={MAX_INPUT_PULSE_FRAMES}, got {frames}"
            )));
        }

        let persistent = self.controller.clone();
        let active = persistent.overlay(input::ControllerState::decode(params)?)?;
        let was_frozen = self.is_frozen_boundary();
        if !was_frozen {
            self.pause(&json!({"cpu":"r4300"}))?;
        }
        let outcome = (|| {
            self.publish_controller(active)?;
            self.step(&json!({"frames":frames, "cpu":"r4300"}))
        })();
        let release = self.publish_controller(persistent);
        if let Err(error) = release {
            return Err(self.stop_generation_with_unresolved_effect("input-pulse cleanup", &error));
        }
        let stepped = match outcome {
            Ok(stepped) => stepped,
            Err(error) => {
                if !was_frozen {
                    self.resume(&json!({"cpu":"r4300"}))?;
                }
                return Err(error);
            }
        };
        if stepped.get("status").and_then(Value::as_str) == Some("interrupted") {
            return Ok(json!({
                "status":"interrupted",
                "reason":"breakpoint",
                "breakpoint_id":stepped["breakpoint_id"],
                "event":stepped["event"],
                "buttons":pulse.iter().collect::<Vec<_>>(),
                "frames":frames,
                "persistent_buttons":self.controller.buttons.iter().collect::<Vec<_>>(),
                "transient_override_engaged":false,
                "state":"frozen",
            }));
        }
        if !was_frozen {
            self.resume(&json!({"cpu":"r4300"}))?;
        }
        Ok(json!({
            "status": "completed",
            "buttons": pulse.iter().collect::<Vec<_>>(),
            "frames": frames,
            "state": if was_frozen { "frozen" } else { "running" },
            "persistent_buttons": self.controller.buttons.iter().collect::<Vec<_>>(),
            "transient_override_engaged": false,
            "frame": stepped["frame"],
        }))
    }

    pub(super) fn screenshot(&mut self) -> N64Result<Value> {
        self.require_frozen("screenshot")?;
        let directory = self.runtime_home.join("screens");
        let before_paths = png_paths(&directory)?;
        let frame_before = self.public_frame();
        SCREENSHOT_RESULT.store(-1, Ordering::Release);
        check_core("TAKE_NEXT_SCREENSHOT", unsafe {
            (self.api.core_do_command)(M64CMD_TAKE_NEXT_SCREENSHOT, 0, ptr::null_mut())
        })?;
        let stepped = match self.step_with_frame_gate(
            &json!({"frames":1u64, "cpu":"r4300"}),
            FrameGateTrigger::ScreenshotCompleted,
        ) {
            Ok(stepped) => stepped,
            Err(error) => {
                return Err(self.stop_generation_with_unresolved_effect("screenshot", &error))
            }
        };
        if let Err(error) = wait_operation_result(&SCREENSHOT_RESULT, "screenshot completion") {
            if matches!(error, N64Error::Timeout(_)) {
                return Err(self.stop_generation_with_unresolved_effect("screenshot", &error));
            }
            return Err(error);
        }
        let after_paths = png_paths(&directory)?;
        let created = after_paths
            .difference(&before_paths)
            .cloned()
            .collect::<Vec<_>>();
        if created.len() != 1 {
            return Err(N64Error::BadState(format!(
                "Mupen64Plus screenshot completed but produced {} new PNG files",
                created.len()
            )));
        }
        let path = &created[0];
        let data = crate::path_safety::read_bounded_regular_file_no_follow(
            path,
            crate::live::protocol::MAX_INLINE_SCREENSHOT_BYTES,
        )?;
        let remove_result = fs::remove_file(path);
        let (width, height) = png_dimensions(&data)?;
        remove_result?;
        let sha256 = hex::encode(Sha256::digest(&data));
        Ok(json!({
            "png_base64": base64::engine::general_purpose::STANDARD.encode(&data),
            "sha256": sha256,
            "byte_len": data.len(),
            "width": width,
            "height": height,
            "frame_before": frame_before,
            "frame_after": stepped["frame"],
            "frame_stable": false,
            "state": "frozen",
            "freshness": "current",
            "capture_boundary": "first_callback_after_screenshot_completion",
        }))
    }

    pub(super) fn save_state(&mut self, params: &Value) -> N64Result<Value> {
        self.require_frozen("save_state")?;
        let path = absolute_requested_path(params, "path")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Mupen64Plus creates the state by pathname. Keep that pathname inside an exclusively
        // created operation-owned directory instead of deleting a caller-derived sibling.
        let staging = state_staging_directory(&path)?;
        let partial = staging.path().join("state.partial");
        let frame_before = self.public_frame();
        let poll_before = poll::POLL_COUNT.load(Ordering::Acquire);
        let vi_before = VI_COUNT.load(Ordering::Acquire);
        let result = (|| {
            STATE_SAVE_RESULT.store(-1, Ordering::Release);
            let path_c = path_cstring(&partial)?;
            check_core("STATE_SAVE", unsafe {
                (self.api.core_do_command)(M64CMD_STATE_SAVE, 1, path_c.as_ptr() as *mut c_void)
            })?;
            let stepped = match self.complete_state_job(&STATE_SAVE_RESULT, "save-state completion")
            {
                Ok(stepped) => stepped,
                Err(error) => {
                    return Err(self.stop_generation_with_unresolved_effect("save_state", &error))
                }
            };
            if let Err(error) = wait_operation_result(&STATE_SAVE_RESULT, "save-state completion") {
                if matches!(error, N64Error::Timeout(_)) {
                    return Err(self.stop_generation_with_unresolved_effect("save_state", &error));
                }
                return Err(error);
            }
            let metadata = fs::metadata(&partial)?;
            if metadata.len() == 0 {
                return Err(N64Error::BadState(
                    "Mupen64Plus save completed with an empty state file".into(),
                ));
            }
            crate::launch::copy_file_replace(&partial, &path)?;
            let (bytes, sha256) = sha256_regular_file(&path)?;
            Ok(json!({
                "status": "completed",
                "path": path.display().to_string(),
                "format": "mupen64plus-native",
                "bytes": bytes,
                "sha256": sha256,
                "input_polls_before":poll_before,"input_polls_after":poll::POLL_COUNT.load(Ordering::Acquire),
                "vi_before":vi_before,"vi_after":VI_COUNT.load(Ordering::Acquire),
                "state": "frozen",
                "frame_before": frame_before,
                "frame": stepped["frame"],
            }))
        })();
        result
    }

    pub(super) fn load_state(&mut self, params: &Value, verified: bool) -> N64Result<Value> {
        if verified && self.recording_identity.is_none() {
            return Err(N64Error::Unsupported(
                "verified native state loading requires a qualified host".into(),
            ));
        }
        self.require_frozen("load_state")?;
        let path = absolute_requested_path(params, "path")?;
        let snapshot = if verified {
            let expected = params["expected_sha256"]
                .as_str()
                .ok_or_else(|| N64Error::BadParams("expected_sha256 required".into()))?;
            Some(verified_native_state(&path, expected, &self.runtime_home)?)
        } else {
            None
        };
        if let (Some(snapshot), Some(bytes)) = (&snapshot, params.get("expected_bytes")) {
            if bytes.as_u64() != Some(snapshot.bytes as u64) {
                return Err(N64Error::BadParams(
                    "native save-state declared byte count differs".into(),
                ));
            }
        }
        if snapshot.is_none() && (!path.is_file() || fs::metadata(&path)?.len() == 0) {
            return Err(N64Error::BadParams(format!(
                "N64 save state not found or empty: {}",
                path.display()
            )));
        }
        let frame_before = self.public_frame();
        let poll_before = poll::POLL_COUNT.load(Ordering::Acquire);
        let vi_before = VI_COUNT.load(Ordering::Acquire);
        let native_path = snapshot.as_ref().map_or(path.as_path(), |s| s.file.path());
        let path_c = path_cstring(native_path)?;
        STATE_LOAD_RESULT.store(-1, Ordering::Release);
        check_core("STATE_LOAD", unsafe {
            (self.api.core_do_command)(M64CMD_STATE_LOAD, 0, path_c.as_ptr() as *mut c_void)
        })?;
        self.frame_clock_synchronized = false;
        let stepped = match self.complete_state_job(&STATE_LOAD_RESULT, "load-state completion") {
            Ok(stepped) => stepped,
            Err(error) => {
                return Err(self.stop_generation_with_unresolved_effect("load_state", &error))
            }
        };
        if let Err(error) = wait_operation_result(&STATE_LOAD_RESULT, "load-state completion") {
            if matches!(error, N64Error::Timeout(_)) {
                return Err(self.stop_generation_with_unresolved_effect("load_state", &error));
            }
            return Err(error);
        }
        let mut receipt = json!({
            "status": "completed",
            "path": path.display().to_string(),
            "format": "mupen64plus-native",
            "state": "frozen",
            "frame_before": frame_before,
            "frame": stepped["frame"],
            "frame_counter_continuous": false,
            "input_polls_before":poll_before,"input_polls_after":poll::POLL_COUNT.load(Ordering::Acquire),
            "vi_before":vi_before,"vi_after":VI_COUNT.load(Ordering::Acquire),
            "pc": LAST_PC.load(Ordering::Acquire),
        });
        if let Some(snapshot) = snapshot {
            receipt["sha256"] = json!(snapshot.sha256);
            receipt["bytes"] = json!(snapshot.bytes);
        }
        Ok(receipt)
    }

    pub(super) fn reapply_held_buttons_after_reset(&mut self) -> N64Result<()> {
        self.publish_controller(self.controller.clone())
    }

    pub(super) fn is_frozen_boundary(&self) -> bool {
        let debugger_paused =
            unsafe { (self.api.debug_get_state)(M64P_DBG_RUN_STATE) } == M64P_DBG_RUNSTATE_PAUSED;
        let frame_barrier_paused = self.frame_paused && frame_gate_is_blocked();
        self.frozen && (debugger_paused || frame_barrier_paused)
    }
}

pub(super) fn configure_input(api: &Api) -> N64Result<()> {
    let mut control = ptr::null_mut();
    check_core("ConfigOpenSection(Input-SDL-Control1)", unsafe {
        (api.config_open_section)(cstr(b"Input-SDL-Control1\0").as_ptr(), &mut control)
    })?;
    set_config_int(api, control, b"mode\0", M64TYPE_INT, 0)?;
    set_config_int(api, control, b"device\0", M64TYPE_INT, -1)?;
    set_config_text(api, control, b"name\0", "Keyboard")?;
    set_config_int(api, control, b"plugged\0", M64TYPE_BOOL, 1)?;
    set_config_int(api, control, b"plugin\0", M64TYPE_INT, 2)?;
    set_config_int(api, control, b"mouse\0", M64TYPE_BOOL, 0)?;
    for (name, value) in [
        (b"DPad R\0".as_slice(), "key(275)"),
        (b"DPad L\0".as_slice(), "key(276)"),
        (b"DPad D\0".as_slice(), "key(274)"),
        (b"DPad U\0".as_slice(), "key(273)"),
        (b"Start\0".as_slice(), "key(13)"),
        (b"Z Trig\0".as_slice(), "key(122)"),
        (b"B Button\0".as_slice(), "key(99)"),
        (b"A Button\0".as_slice(), "key(120)"),
        (b"C Button R\0".as_slice(), "key(108)"),
        (b"C Button L\0".as_slice(), "key(106)"),
        (b"C Button D\0".as_slice(), "key(107)"),
        (b"C Button U\0".as_slice(), "key(105)"),
        (b"R Trig\0".as_slice(), "key(101)"),
        (b"L Trig\0".as_slice(), "key(113)"),
        (b"Mempak switch\0".as_slice(), ""),
        (b"Rumblepak switch\0".as_slice(), ""),
        (b"X Axis\0".as_slice(), "key(97,100)"),
        (b"Y Axis\0".as_slice(), "key(119,115)"),
    ] {
        set_config_text(api, control, name, value)?;
    }

    for section_name in [
        b"Input-SDL-Control2\0".as_slice(),
        b"Input-SDL-Control3\0".as_slice(),
        b"Input-SDL-Control4\0".as_slice(),
    ] {
        let mut section = ptr::null_mut();
        check_core("ConfigOpenSection(Input-SDL-ControlN)", unsafe {
            (api.config_open_section)(cstr(section_name).as_ptr(), &mut section)
        })?;
        set_config_int(api, section, b"mode\0", M64TYPE_INT, 0)?;
        set_config_int(api, section, b"device\0", M64TYPE_INT, -1)?;
        set_config_int(api, section, b"plugged\0", M64TYPE_BOOL, 0)?;
        set_config_int(api, section, b"plugin\0", M64TYPE_INT, 2)?;
        set_config_int(api, section, b"mouse\0", M64TYPE_BOOL, 0)?;
    }
    Ok(())
}

fn set_config_text(
    api: &Api,
    section: *mut c_void,
    name: &'static [u8],
    value: &str,
) -> N64Result<()> {
    let value = CString::new(value)
        .map_err(|_| N64Error::BadParams("configuration value contains NUL".into()))?;
    check_core("ConfigSetParameter", unsafe {
        (api.config_set_parameter)(
            section,
            cstr(name).as_ptr(),
            M64TYPE_STRING,
            value.as_ptr() as *const c_void,
        )
    })
}

pub(super) fn operation_result(result: &AtomicI32, operation: &'static str) -> N64Result<()> {
    if result.load(Ordering::Acquire) == 1 {
        Ok(())
    } else {
        Err(N64Error::BadState(format!(
            "Mupen64Plus reported that {operation} failed"
        )))
    }
}

pub(super) fn wait_operation_result(result: &AtomicI32, operation: &'static str) -> N64Result<()> {
    wait_until(operation, COMPLETION_DEADLINE, || {
        result.load(Ordering::Acquire) != -1
    })?;
    operation_result(result, operation)
}

pub(super) fn require_port_zero(params: &Value) -> N64Result<()> {
    match optional_num(params, "port")? {
        None | Some(0) => Ok(()),
        Some(port) => Err(N64Error::BadParams(format!(
            "N64 input currently supports port 0 only, got {port}"
        ))),
    }
}

pub(super) fn normalize_buttons(value: Option<&Value>) -> N64Result<BTreeSet<String>> {
    let values = value
        .and_then(Value::as_array)
        .ok_or_else(|| N64Error::BadParams("buttons must be an array".into()))?;
    values
        .iter()
        .map(|value| {
            let raw = value
                .as_str()
                .ok_or_else(|| N64Error::BadParams("button names must be strings".into()))?;
            let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
            let canonical = match normalized.as_str() {
                "shoulder_l" => "l",
                "shoulder_r" => "r",
                "analog_up" => "up",
                "analog_down" => "down",
                "analog_left" => "left",
                "analog_right" => "right",
                other => other,
            };
            if input_key(canonical).is_none() {
                return Err(N64Error::BadParams(format!(
                    "unsupported N64 input button: {raw}"
                )));
            }
            Ok(canonical.to_string())
        })
        .collect()
}

pub(super) fn input_key(button: &str) -> Option<c_int> {
    Some(match button {
        "a" => 27,
        "b" => 6,
        "z" => 29,
        "start" => 40,
        "l" => 20,
        "r" => 8,
        "up" => 26,
        "down" => 22,
        "left" => 4,
        "right" => 7,
        "dpad_up" => 82,
        "dpad_down" => 81,
        "dpad_left" => 80,
        "dpad_right" => 79,
        "c_up" => 12,
        "c_down" => 14,
        "c_left" => 13,
        "c_right" => 15,
        _ => return None,
    })
}

fn png_paths(directory: &Path) -> N64Result<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("png"))
        {
            paths.insert(path);
        }
    }
    Ok(paths)
}

pub(super) fn png_dimensions(data: &[u8]) -> N64Result<(u32, u32)> {
    if data.len() < 24
        || !data.starts_with(b"\x89PNG\r\n\x1a\n")
        || data.get(12..16) != Some(b"IHDR")
    {
        return Err(N64Error::BadState(
            "Mupen64Plus screenshot is not a valid PNG header".into(),
        ));
    }
    let width = u32::from_be_bytes(data[16..20].try_into().expect("PNG width"));
    let height = u32::from_be_bytes(data[20..24].try_into().expect("PNG height"));
    if width == 0 || height == 0 {
        return Err(N64Error::BadState(
            "Mupen64Plus screenshot has zero dimensions".into(),
        ));
    }
    Ok((width, height))
}

fn absolute_requested_path(params: &Value, key: &str) -> N64Result<PathBuf> {
    let requested = params
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| N64Error::BadParams(format!("missing or invalid param: {key}")))?;
    if requested.is_absolute() {
        Ok(requested)
    } else {
        Ok(std::env::current_dir()?.join(requested))
    }
}

pub(super) fn state_staging_directory(path: &Path) -> N64Result<tempfile::TempDir> {
    let parent = path.parent().ok_or_else(|| {
        N64Error::BadParams(format!(
            "save path has no parent directory: {}",
            path.display()
        ))
    })?;
    Ok(tempfile::Builder::new()
        .prefix(".emucap-n64-state-")
        .tempdir_in(parent)?)
}

pub(super) struct VerifiedNativeState {
    pub(super) file: tempfile::NamedTempFile,
    pub(super) bytes: usize,
    pub(super) sha256: String,
}
pub(super) fn verified_native_state(
    source: &Path,
    expected: &str,
    home: &Path,
) -> N64Result<VerifiedNativeState> {
    use std::io::Write;
    let mut expected_hash = [0u8; 32];
    hex::decode_to_slice(expected, &mut expected_hash)
        .map_err(|_| N64Error::BadParams("invalid expected_sha256".into()))?;
    let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
        source,
        crate::bundle::r4300_save_boundary::MAX_NATIVE_STATE_BYTES,
    )?;
    let digest = Sha256::digest(&bytes);
    if digest[..] != expected_hash {
        return Err(N64Error::BadParams(
            "native save-state SHA-256 mismatch".into(),
        ));
    }
    // The native 0007 synchronous prepare path recognizes gzip. PJ64 imports
    // defer file reads until resume and are available through ordinary load only.
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Err(N64Error::BadParams(
            "expected a gzip Mupen64Plus native state".into(),
        ));
    }
    let staging = home.join("verified-state-input");
    crate::private_fs::ensure_private_dir(&staging)?;
    let mut file = tempfile::NamedTempFile::new_in(staging)?;
    file.write_all(&bytes)?;
    file.flush()?;
    Ok(VerifiedNativeState {
        file,
        bytes: bytes.len(),
        sha256: hex::encode(digest),
    })
}

fn sha256_regular_file(path: &Path) -> N64Result<(u64, String)> {
    let mut file = crate::path_safety::open_regular_file_no_follow(path)?;
    let mut hasher = Sha256::new();
    let mut bytes = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer)?;
        if read == 0 {
            break;
        }
        bytes = bytes
            .checked_add(read as u64)
            .ok_or_else(|| N64Error::BadState("save-state size overflow".into()))?;
        hasher.update(&buffer[..read]);
    }
    Ok((bytes, hex::encode(hasher.finalize())))
}
