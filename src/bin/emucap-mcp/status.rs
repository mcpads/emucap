use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use emucap::live::link::{EmulatorIdentity, EmulatorLink, LinkError};
use emucap::live::task_entry::{
    classify_entry, observe_runtime, EntryDisposition, EntryReason, EntryState, ListenerState,
    RuntimeObservation,
};
use emucap::live::tcp;
use emucap::live::tools::{self, ToolOutput};
use sha2::{Digest, Sha256};

use crate::launch::occupied_graceful;

/// 이 MCP 바이너리가 빌드된 emucap git hash(build.rs가 OUT_DIR에 기록; include_str!로 cargo가 파일 의존성을
/// 추적해 hash 변경 시 이 파일이 재컴파일된다). status.server_build로 노출. `\n` 없이 정확히 hash 문자열.
pub(crate) const BUILD_HASH: &str = emucap::build_identity::BUILD_HASH;

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;

#[path = "status/button_hints.rs"]
mod button_hints;
pub(crate) use button_hints::button_hint_for_system;

#[path = "status/content_identity.rs"]
mod content_identity;
#[cfg(test)]
use content_identity::content_identity_for_rom_info_with_store;
pub(crate) use content_identity::{content_identity_for_rom_info, normalize_rom_sha1};

#[path = "status/continuity.rs"]
mod continuity;
pub(crate) use continuity::enrich_continuity;
#[cfg(test)]
use continuity::{enrich_runtime_instance, recording_capture_projection};

#[path = "status/capability_revision.rs"]
mod capability_revision;
pub(crate) use capability_revision::apply_capability_revision;
#[cfg(test)]
use capability_revision::{capability_revision, CAPABILITY_FIELDS};

#[path = "status/feature_capabilities.rs"]
mod feature_capabilities;
use feature_capabilities::enrich_feature_capabilities;

#[path = "status/debug_capabilities.rs"]
mod debug_capabilities;
use debug_capabilities::enrich_debug_selection;

pub(crate) fn enrich_status_value(
    v: &mut serde_json::Value,
    methods: &[String],
    memory_types: &[String],
    fallback_system: Option<&str>,
) {
    let Some(obj) = v.as_object_mut() else {
        return;
    };
    let connected = obj
        .get("connected")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !connected {
        return;
    }
    obj.remove("marked_external_save");
    if methods.iter().any(|m| m == "save_state_marked") {
        let mut marker = serde_json::json!({
            "tool":"save_state", "argument":"mark_external_origin",
            "boundary":"settled_screen_fence"
        });
        if methods.iter().any(|m| m == "calibrate_saved_dispatch") {
            marker["calibration"] = serde_json::json!({
                "tool":"debug", "operation":"calibrate_saved_dispatch", "requires_separate_launch":true
            });
        } else {
            marker["restores_after_preview"] = true.into();
        }
        obj.insert("marked_external_save".into(), marker);
    }
    obj.remove("verified_state_load");
    if methods.iter().any(|m| m == "load_state_verified") {
        obj.insert(
            "verified_state_load".into(),
            serde_json::json!({
                "tool":"load_state","argument":"expected_sha256","hash_input":"state_file_bytes"
            }),
        );
    }
    if !obj.contains_key("input_buttons") {
        // 어댑터가 status 최상위 system을 안 실을 수 있으므로(예: Flycast) 어댑터가 advertise한
        // emulator_identity.system을 fallback으로 쓴다. 어느 쪽도 알려진 system이 아니면 생략한다.
        let system = obj
            .get("system")
            .and_then(|v| v.as_str())
            .or(fallback_system);
        if let Some(hint) = button_hint_for_system(system) {
            obj.insert("input_buttons".into(), hint);
        }
    }
    if let Some(status_methods) = obj.get("methods").and_then(serde_json::Value::as_array) {
        let status_methods = status_methods
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(String::from)
            .collect::<Vec<_>>();
        obj.insert(
            "methods".into(),
            serde_json::json!(public_method_names(&status_methods)),
        );
    } else if !methods.is_empty() {
        obj.insert(
            "methods".into(),
            serde_json::json!(public_method_names(methods)),
        );
    }
    if !obj.contains_key("memory_types") && !memory_types.is_empty() {
        obj.insert("memory_types".into(), serde_json::json!(memory_types));
    }
    // capability_notes: 어댑터가 직접 제공하면(PC-98은 dict) 그 값을 *보존*한다. 제공이 없거나
    // 배열이면, 메서드 부재에서 *신뢰 가능한* substitute만 도출해 덧붙인다(정적 capability 맵 아님 —
    // capability는 methods에서 판단한다). 어댑터가 직접 advertise하는 명령 단위 step 능력은 외부의 step(unit)에
    // 합쳐지므로 여기서 별도 capability note로 반복하지 않는다 — 여기선 *메서드로
    // 표현되지 않는 substitute*(트레이스 부재 시 콜체인 역추적 등)만 도출한다.
    {
        let adapter_provided = obj
            .get("capability_notes")
            .map(|v| !v.is_array())
            .unwrap_or(false);
        if !adapter_provided {
            let has = |m: &str| methods.iter().any(|x| x == m);
            let mut notes: Vec<String> = obj
                .get("capability_notes")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            // 명령단위 추적·콜스택·레지스터워치 부재 → exec BP 콜체인 역추적 대체. watch_register/set_trace는
            // Mesen·PC-98만 보유하는 일관된 토큰이라 부재 도출이 신뢰 가능(Mednafen·Flycast에서만 발화).
            if !has("watch_register") && !has("set_trace") && has("set_breakpoint") {
                let mut missing = vec!["set_trace/get_trace"];
                if !has("call_stack") {
                    missing.push("call_stack");
                }
                missing.push("watch_register");
                // step 입자는 플랫폼별: Mednafen은 명령 단위, Flycast는 프레임 단위만 지원한다.
                let step_kind = if has("step_instructions") {
                    "frozen step(unit=instructions)"
                } else {
                    "frozen step(unit=frames)"
                };
                notes.push(format!("{} unavailable; partially substitute by moving an exec breakpoint backward one caller at a time, then use {step_kind} and disassemble. Pair this with static disassembly for indirect jumps, self-modifying code, and jump-table recovery.", missing.join(", ")));
            }
            if !notes.is_empty() {
                obj.insert("capability_notes".into(), serde_json::json!(notes));
            }
        }
    }
}

pub(crate) fn enrich_memory_regions(
    value: &mut serde_json::Value,
    memory_regions: &[emucap::live::link::MemoryRegion],
) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    if !object
        .get("connected")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
        || object.contains_key("memory_regions")
        || memory_regions.is_empty()
    {
        return;
    }
    object.insert("memory_regions".into(), serde_json::json!(memory_regions));
}

pub(crate) fn enrich_breakpoint_kinds(
    v: &mut serde_json::Value,
    breakpoint_kinds: &[serde_json::Value],
) {
    let Some(obj) = v.as_object_mut() else {
        return;
    };
    if !obj
        .get("connected")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
        || obj.contains_key("breakpoint_kinds")
        || breakpoint_kinds.is_empty()
    {
        return;
    }
    obj.insert(
        "breakpoint_kinds".into(),
        serde_json::json!(breakpoint_kinds),
    );
}

pub(crate) fn enrich_recording_capability(
    value: &mut serde_json::Value,
    capability: Option<&emucap::live::recording_capability::RecordingCapability>,
) {
    if let Some(capability) = capability {
        value["recording_capability"] = serde_json::to_value(capability)
            .unwrap_or_else(|_| serde_json::json!({"available": false}));
    }
}

fn public_method_names(methods: &[String]) -> Vec<String> {
    let mut normalized = Vec::with_capacity(methods.len());
    let push_unique = |normalized: &mut Vec<String>, method: &str| {
        if !normalized.iter().any(|known| known == method) {
            normalized.push(method.to_string());
        }
    };
    for method in methods {
        match method.as_str() {
            "save_state_marked" => push_unique(&mut normalized, "save_state"),
            "load_state_verified" => push_unique(&mut normalized, "load_state"),
            "run_frames" => {}
            "press_buttons" => push_unique(&mut normalized, "pulse_while_running"),
            "touch" => {
                for public_name in ["hold_touch", "release_touch", "pulse_touch_while_running"] {
                    push_unique(&mut normalized, public_name);
                }
            }
            "step" | "step_instructions" | "step_input_polls" | "step_vertical_interrupts" => {
                push_unique(&mut normalized, "step")
            }
            method => push_unique(&mut normalized, method),
        }
    }
    normalized
}

pub(crate) fn enrich_contract_status(
    v: &mut serde_json::Value,
    identity: &EmulatorIdentity,
    advertisement: &emucap::contracts::ContractAdvertisement,
) {
    let connected = v
        .get("connected")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    if !connected {
        return;
    }
    let methods: Vec<String> = v
        .get("methods")
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut contracts = emucap::contracts::validate_advertisement(
        advertisement,
        identity.adapter.as_deref(),
        identity.system.as_deref(),
        &methods,
    );
    let adapter_sync_limit = |pointer: &str| {
        v.pointer(pointer)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(crate::args::MAX_SYNC_ADVANCE_COUNT)
            .min(crate::args::MAX_SYNC_ADVANCE_COUNT)
    };
    let step_limit = adapter_sync_limit("/execution_limits/max_sync_advance_count");
    if methods.iter().any(|method| method == "write_memory") {
        contracts.constraints.insert(
            "memory.write.input_sources".into(),
            // The server overlays `file` only when its startup import root was admitted.
            serde_json::json!(["hex"]),
        );
        contracts.constraints.insert(
            "memory.write.max_bytes".into(),
            serde_json::json!(tools::MAX_WRITE_BYTES),
        );
        contracts.constraints.insert(
            "memory.write.file_load_timeout_ms".into(),
            serde_json::json!(crate::memory_write::FILE_LOAD_TIMEOUT_MS),
        );
    }
    if methods.iter().any(|method| method == "step") {
        contracts.constraints.insert(
            "execution.step.max_count".into(),
            serde_json::json!(step_limit),
        );
    }
    if contracts.state == "validated" {
        add_composite_methods(v, &contracts);
    }
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "contracts".into(),
            serde_json::to_value(contracts).unwrap_or_else(|_| {
                serde_json::json!({
                    "catalog": emucap::contracts::CATALOG_ID,
                    "state": "unvalidated",
                    "errors": ["failed to serialize contract validation result"],
                })
            }),
        );
    }
}

fn add_composite_methods(v: &mut serde_json::Value, contracts: &emucap::contracts::ContractStatus) {
    let pointer_button_available = v
        .get("input_buttons")
        .and_then(|buttons| {
            buttons
                .get("available")
                .or_else(|| buttons.get("buttons"))
                .or(Some(buttons))
        })
        .and_then(serde_json::Value::as_array)
        .is_some_and(|buttons| {
            buttons.iter().any(|button| {
                matches!(
                    button.as_str(),
                    Some("mouse_left" | "mouse_right" | "mouse_middle")
                )
            })
        });
    let Some(methods) = v
        .get_mut("methods")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    let has = |method: &str| methods.iter().any(|value| value == method);
    let raw_has = |method: &str| has(method);
    let frame_step_available = contracts
        .constraints
        .get("execution.step.units")
        .map(|units| {
            units
                .as_array()
                .is_some_and(|units| units.iter().any(|unit| unit == "frames"))
        })
        .unwrap_or(true);
    let tap_ready = ((frame_step_available && raw_has("step")) || raw_has("step_input_polls"))
        && raw_has("set_input")
        && raw_has("pause");
    let hold_until_ready =
        frame_step_available && raw_has("step") && tap_ready && raw_has("read_memory");
    let click_pointer_ready =
        frame_step_available && raw_has("step") && tap_ready && pointer_button_available;
    let drag_pointer_ready = click_pointer_ready && raw_has("move_pointer");
    let raw_method_names = methods
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(String::from)
        .collect::<Vec<_>>();
    let probe_ready = tools::probe_available_for_methods(&raw_method_names, frame_step_available);
    let replay_ready = probe_ready || raw_has("load_state");

    for (ready, method) in [
        (tap_ready, "tap"),
        (hold_until_ready, "hold_until"),
        (click_pointer_ready, "click_pointer"),
        (drag_pointer_ready, "drag_pointer"),
        (probe_ready, "probe"),
        (replay_ready, "regression_run"),
        (replay_ready, "verify_determinism"),
    ] {
        if ready && !methods.iter().any(|value| value == method) {
            methods.push(serde_json::json!(method));
        }
    }
}

fn redact_identity(identity: &EmulatorIdentity) -> serde_json::Value {
    let mut v = serde_json::to_value(identity).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = v.as_object_mut() {
        if obj.remove("session_token").is_some() {
            obj.insert("session_token_present".into(), serde_json::json!(true));
        }
    }
    v
}

fn token_file_status(port: Option<u16>) -> serde_json::Value {
    match port {
        Some(p) => {
            let path = match tcp::session_token_path(p) {
                Ok(path) => path,
                Err(error) => {
                    return serde_json::json!({"path": null, "present": false, "error": error.to_string()})
                }
            };
            serde_json::json!({
                "path": path.display().to_string(),
                "present": path.is_file(),
            })
        }
        None => serde_json::Value::Null,
    }
}

fn has_repo_markers(dir: &Path) -> bool {
    repo_path(dir, &["adapters", "mesen2", "launch.sh"]).is_file()
        && repo_path(dir, &["adapters", "mednafen", "launch.sh"]).is_file()
        && repo_path(dir, &["adapters", "mame-pc98", "launch.sh"]).is_file()
}

pub(crate) fn find_repo_root() -> Option<PathBuf> {
    let mut discovered = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        discovered.extend(exe.ancestors().map(Path::to_path_buf));
    }
    if let Ok(cwd) = std::env::current_dir() {
        discovered.extend(cwd.ancestors().map(Path::to_path_buf));
    }
    select_repo_root(
        std::env::var_os("EMUCAP_REPO_ROOT").map(PathBuf::from),
        discovered,
    )
}

/// An explicitly named root is the only candidate: when it lacks the adapter markers no root is
/// found, so a launch never reads adapter files from a tree the caller did not name.
fn select_repo_root(explicit: Option<PathBuf>, discovered: Vec<PathBuf>) -> Option<PathBuf> {
    match explicit.filter(|path| !path.as_os_str().is_empty()) {
        Some(path) => has_repo_markers(&path).then_some(path),
        None => discovered
            .into_iter()
            .find(|candidate| has_repo_markers(candidate)),
    }
}

fn repo_path(root: &Path, parts: &[&str]) -> PathBuf {
    let mut path = root.to_path_buf();
    for part in parts {
        path.push(part);
    }
    path
}

fn abs_path_json(root: &Path, parts: &[&str]) -> serde_json::Value {
    repo_path(root, parts).display().to_string().into()
}

pub(crate) fn runtime_paths(port: Option<u16>) -> serde_json::Value {
    let runtime_store = match emucap::live::runtime::RuntimeStore::discover() {
        Ok(store) => store,
        Err(error) => {
            return serde_json::json!({"runtime_capsule": null, "error": error.to_string()})
        }
    };
    let capsule_paths = serde_json::json!({
        "root": runtime_store.root().display().to_string(),
        "current": port.map(|p| runtime_store.current_path(p).display().to_string()),
    });
    let Some(root) = find_repo_root() else {
        return serde_json::json!({
            "repo_root": null,
            "repo_root_env": "EMUCAP_REPO_ROOT",
            "runtime_capsule": capsule_paths,
            "error": "emucap repo root not found: EMUCAP_REPO_ROOT, when set, must contain the adapter launchers; otherwise current_exe and cwd ancestors are searched",
        });
    };
    let token_file = port.map(|p| runtime_store.compatibility_token_path(p));
    serde_json::json!({
        "repo_root": root.display().to_string(),
        "repo_root_env": "EMUCAP_REPO_ROOT",
        "token_file": token_file.map(|p| p.display().to_string()),
        "runtime_capsule": capsule_paths,
        "adapters": {
            "mesen2": {
                "build": abs_path_json(&root, &["adapters", "mesen2", if cfg!(windows) { "build.ps1" } else { "build.sh" }]),
            },
            "mednafen": {
                "build": abs_path_json(&root, &["adapters", "mednafen", "build.sh"]),
            },
            "mame_pc98": {
                "build": abs_path_json(&root, &["adapters", "mame-pc98", "build.sh"]),
            },
            "np2kai": {
                "build": abs_path_json(&root, &["adapters", "np2kai", "build.sh"]),
                "adapter_binary": abs_path_json(&root, &["target", "release", if cfg!(windows) { "emucap-np2kai.exe" } else { "emucap-np2kai" }]),
                "firmware_env": "EMUCAP_NP2KAI_FIRMWARE",
            },
            "mame_neogeo": {
                "build": abs_path_json(&root, &["adapters", "mame-neogeo", "build.sh"]),
                "bridge_binary": abs_path_json(&root, &["target", "release", if cfg!(windows) { "emucap-mame-neogeo-bridge.exe" } else { "emucap-mame-neogeo-bridge" }]),
            },
            "mupen64plus": {
                "build": abs_path_json(&root, &["adapters", "mupen64plus", "build.sh"]),
                "adapter_binary": abs_path_json(&root, &["target", "release", if cfg!(windows) { "emucap-mupen64plus.exe" } else { "emucap-mupen64plus" }]),
            },
            "openmsx": {
                "build": abs_path_json(&root, &["adapters", "openmsx", "build.sh"]),
                "bridge_binary": abs_path_json(&root, &["target", "release", if cfg!(windows) { "emucap-openmsx-bridge.exe" } else { "emucap-openmsx-bridge" }]),
            },
            "flycast": {
                "build": abs_path_json(&root, &["adapters", "flycast", "build.sh"]),
            },
            "desmume_nds": {
                "build": abs_path_json(&root, &["adapters", "desmume-nds", "build.sh"]),
            },
            "ppsspp": {
                "build": abs_path_json(&root, &["adapters", "ppsspp", "build.sh"]),
            },
            "pcsx2": {
                "build": abs_path_json(&root, &["adapters", "pcsx2", "build.sh"]),
                "bios_env": "EMUCAP_PCSX2_BIOS",
            },
            "dolphin": {
                "build": abs_path_json(&root, &["adapters", "dolphin", if cfg!(windows) { "build.ps1" } else { "build.sh" }]),
            },
            "xemu": {
                "build": abs_path_json(&root, &["adapters", "xemu", "build.sh"]),
                "bridge_binary": abs_path_json(&root, &["target", "release", if cfg!(windows) { "emucap-xemu-bridge.exe" } else { "emucap-xemu-bridge" }]),
                "firmware_env": "EMUCAP_XEMU_FIRMWARE",
            }
        }
    })
}

#[path = "system_catalog.rs"]
mod system_catalog;
use system_catalog::build_supported_systems_value;

fn supported_systems_catalog() -> &'static serde_json::Value {
    static CATALOG: OnceLock<serde_json::Value> = OnceLock::new();
    CATALOG.get_or_init(build_supported_systems_value)
}

pub(crate) fn supported_systems_value() -> serde_json::Value {
    supported_systems_catalog().clone()
}

pub(crate) fn supported_system_ids_value() -> serde_json::Value {
    static IDS: OnceLock<serde_json::Value> = OnceLock::new();
    IDS.get_or_init(|| {
        serde_json::Value::Array(
            supported_systems_catalog()
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|system| system["system"].as_str())
                .map(|system| serde_json::json!(system))
                .collect(),
        )
    })
    .clone()
}

fn canonical_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(canonical_json).collect())
        }
        serde_json::Value::Object(values) => {
            let mut keys = values.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            let mut canonical = serde_json::Map::new();
            for key in keys {
                canonical.insert(key.clone(), canonical_json(&values[key]));
            }
            serde_json::Value::Object(canonical)
        }
        scalar => scalar.clone(),
    }
}

fn json_revision(value: &serde_json::Value) -> String {
    let bytes = serde_json::to_vec(&canonical_json(value))
        .expect("serializing a serde_json::Value cannot fail");
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

pub(crate) fn system_catalog_revision() -> String {
    static REVISION: OnceLock<String> = OnceLock::new();
    REVISION
        .get_or_init(|| json_revision(supported_systems_catalog()))
        .clone()
}

pub(crate) fn unknown_content_question() -> &'static str {
    "Which ROM, disc, or disk path should be used?"
}

pub(crate) fn enrich_connected_status(
    value: &mut serde_json::Value,
    link: &dyn EmulatorLink,
) -> Result<(), LinkError> {
    let base_port = link.base_port();
    let port = link.endpoint_port();
    let token = link.session_token().map(str::to_string);
    let identity = link.capabilities().identity.clone();
    let methods = link.capabilities().methods.clone();
    let memory_types = link.capabilities().memory_types.clone();
    let memory_regions = link.capabilities().memory_regions.clone();
    let breakpoint_kinds = link.capabilities().breakpoint_kinds.clone();
    let contracts = link.capabilities().contracts.clone();
    let recording = if port.is_some()
        && link.continuity().runtime_binding.state
            == emucap::live::continuity::RuntimeBindingState::Bound
    {
        link.capabilities().recording_at_status(value)?
    } else {
        None
    };
    if let Some(object) = value.as_object_mut() {
        object.remove("effective_recording_capability");
    }
    enrich_status_value(value, &methods, &memory_types, identity.system.as_deref());
    enrich_memory_regions(value, &memory_regions);
    enrich_breakpoint_kinds(value, &breakpoint_kinds);
    enrich_debug_selection(value, &identity);
    enrich_contract_status(value, &identity, &contracts);
    enrich_recording_capability(value, recording.as_ref());
    enrich_feature_capabilities(value, &link.capabilities().features);
    enrich_link_status(value, port, token.as_deref(), Some(&identity));
    enrich_listener_ports(value, base_port, port);
    enrich_continuity(value, link);
    if let Some(object) = value.as_object_mut() {
        object
            .entry("protocol_version")
            .or_insert_with(|| serde_json::json!(link.capabilities().protocol_version));
    }
    value["request_succeeded"] = serde_json::json!(true);
    Ok(())
}

pub(crate) struct ControlObservation {
    pub(crate) status: serde_json::Value,
    pub(crate) runtime: RuntimeObservation,
    pub(crate) disposition: EntryDisposition,
}

fn reconcile_runtime_instance_entry(status: &mut serde_json::Value, disposition: EntryDisposition) {
    let action = match disposition.reason {
        EntryReason::TerminalHistory if disposition.accepts_new_content() => "launch_allowed",
        EntryReason::OwnedHelperCleanupPending if disposition.accepts_new_content() => {
            "cleanup_owned_bridge_then_launch"
        }
        _ => return,
    };
    if let Some(runtime) = status
        .get_mut("runtime_instance")
        .and_then(serde_json::Value::as_object_mut)
    {
        runtime.insert("next_safe_action".into(), serde_json::json!(action));
    }
}

/// Reconcile an unfinished host-owned recording only after the live adapter identity proves that
/// it is the exact current direct-mode generation. This is intentionally part of status recovery:
/// after a Control MCP restart, agents should not need to launch or mutate the emulator merely to
/// close a capture whose adapter-side terminal state is already observable.
pub(crate) fn reconcile_connected_recording(
    link: &mut dyn EmulatorLink,
) -> Result<bool, emucap::live::recording::RecordingError> {
    reconcile_connected_recording_with_store(link, emucap::live::runtime::RuntimeStore::discover()?)
}

fn reconcile_connected_recording_with_store(
    link: &mut dyn EmulatorLink,
    store: emucap::live::runtime::RuntimeStore,
) -> Result<bool, emucap::live::recording::RecordingError> {
    let Some(port) = link.endpoint_port() else {
        return Ok(false);
    };
    let current = store
        .read_current(port)
        .map_err(|error| {
            emucap::live::recording::RecordingError::Recovery(format!(
                "runtime capsule could not be read during status recovery: {error}"
            ))
        })?
        .filter(|current| {
            link.capabilities().identity.launch_id.as_deref() == Some(current.launch_id.as_str())
        });
    let Some(current) = current else {
        return Ok(false);
    };
    emucap::live::recording::reconcile_abandoned_capture(link, store, port, &current.launch_id)
        .map(|outcome| outcome.is_some())
}

pub(crate) fn observe_control_state(
    link: &mut dyn EmulatorLink,
) -> Result<ControlObservation, LinkError> {
    let base_port = link.base_port();
    let token = link.session_token().map(str::to_string);
    let status_result = tools::status(link);
    // status may perform the first lazy bind and move from base_port to a free listener port. Read
    // the endpoint only after that operation; a pre-call value is not an assigned port.
    let port = link.endpoint_port();
    let (mut status, listener, adapter_connected, observation_uncertain) = match status_result {
        Ok(ToolOutput::Json(mut v)) => {
            enrich_connected_status(&mut v, link)?;
            (v, ListenerState::Bound, true, false)
        }
        Ok(_) => {
            let mut v = serde_json::json!({"connected": true});
            enrich_continuity(&mut v, link);
            (v, ListenerState::Bound, true, false)
        }
        Err(LinkError::NotConnected) => {
            let mut v = serde_json::json!({
                "connected": false,
                "listening_port": port,
                "request_succeeded": false,
            });
            enrich_link_status(&mut v, port, token.as_deref(), None);
            enrich_continuity(&mut v, link);
            let listener = if port.is_some() {
                ListenerState::Bound
            } else {
                ListenerState::Unavailable
            };
            (v, listener, false, false)
        }
        Err(LinkError::IdentityMismatch { identity, .. }) => {
            let mut v = occupied_graceful(&identity, port, token.as_deref());
            enrich_continuity(&mut v, link);
            (v, ListenerState::Blocked, false, false)
        }
        Err(e) if is_observation_failure(&e) => {
            let observation_uncertain = matches!(e, LinkError::Timeout | LinkError::Protocol(_));
            let mut v = serde_json::json!({
                "connected": false,
                "request_succeeded": false,
                "error_kind": e.kind(),
                "error": e.to_string(),
                "listening_port": port,
            });
            enrich_link_status(&mut v, port, token.as_deref(), None);
            enrich_continuity(&mut v, link);
            let listener = if matches!(e, LinkError::PortBusy { .. }) {
                ListenerState::Blocked
            } else if port.is_some() {
                ListenerState::Bound
            } else {
                ListenerState::Unavailable
            };
            (v, listener, false, observation_uncertain)
        }
        Err(e) => return Err(e),
    };
    enrich_listener_ports(&mut status, base_port, port);
    let mut runtime = observe_runtime(link, listener, adapter_connected);
    if observation_uncertain {
        runtime.control_observation_uncertain = true;
        runtime.transport = emucap::live::continuity::TransportState::Stalled;
    }
    let disposition = classify_entry(&runtime);
    if let Some(object) = status.as_object_mut() {
        object.insert(
            "task_entry".into(),
            serde_json::json!({
                "state": disposition.state,
                "reason": disposition.reason,
                "accepts_new_content": disposition.accepts_new_content(),
            }),
        );
    }
    reconcile_runtime_instance_entry(&mut status, disposition);
    Ok(ControlObservation {
        status,
        runtime,
        disposition,
    })
}

fn primary_action(disposition: EntryDisposition) -> serde_json::Value {
    match disposition.state {
        EntryState::ReadyForContent => serde_json::json!({
            "kind": "resolve_input",
            "required_input": ["content_path"],
            "question_if_missing": unknown_content_question(),
            "then_call": {
                "tool": "launch_plan",
                "arguments_from": ["content_path", "system?"]
            }
        }),
        EntryState::InspectFailure => serde_json::json!({
            "kind": "call_tool",
            "tool": "get_failure_context",
            "arguments": {}
        }),
        EntryState::RepairRuntimeMetadata
        | EntryState::InspectExisting
        | EntryState::ReattachExisting
        | EntryState::TransitionBlocked => serde_json::json!({
            "kind": "call_tool",
            "tool": "status",
            "arguments": {}
        }),
    }
}

pub(crate) fn make_bootstrap_value(
    link: &mut dyn EmulatorLink,
    include_systems: bool,
    include_installation: bool,
    include_runtimes: bool,
) -> Result<serde_json::Value, LinkError> {
    let observation = observe_control_state(link)?;
    let runtime_reservations = link.runtime_reservations();
    let base_port = link.base_port();
    let port = link.endpoint_port();
    let mut result = serde_json::json!({
        "listener": {
            "state": observation.runtime.listener,
            "base_port": base_port,
            "port": port,
        },
        "server_build": BUILD_HASH,
        "adapter_connection": {
            "state": observation.runtime.transport,
        },
        "entry": {
            "state": observation.disposition.state,
            "reason": observation.disposition.reason,
            "primary_action": primary_action(observation.disposition),
        },
        "supported_system_ids": supported_system_ids_value(),
        "system_catalog_revision": system_catalog_revision(),
        "runtime_reservation_count": runtime_reservations.len(),
        "optional_details": {
            "systems": "bootstrap(include=[\"systems\"])",
            "installation": "bootstrap(include=[\"installation\"])",
            "runtimes": "bootstrap(include=[\"runtimes\"])"
        }
    });
    if base_port.is_none() {
        result["listener"]
            .as_object_mut()
            .expect("listener is an object")
            .remove("base_port");
    }
    if observation.disposition.reason == EntryReason::TerminalHistory {
        result["terminal_history_available"] = serde_json::json!(true);
    }
    if observation.disposition.reason == EntryReason::ListenerBlocked
        && !runtime_reservations.is_empty()
    {
        result["entry"]["primary_action"] = serde_json::json!({
            "kind": "call_tool",
            "tool": "bootstrap",
            "arguments": {"include": ["runtimes"]},
        });
    }
    if include_systems {
        result["supported_systems"] = supported_systems_value();
    }
    if include_installation {
        result["runtime_paths"] = runtime_paths(port);
    }
    if include_runtimes {
        result["runtime_reservations"] = serde_json::Value::Array(runtime_reservations);
    }
    Ok(result)
}

fn enrich_listener_ports(
    value: &mut serde_json::Value,
    base_port: Option<u16>,
    listening_port: Option<u16>,
) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    if let Some(base_port) = base_port {
        object.insert("base_port".into(), serde_json::json!(base_port));
    }
    if let Some(listening_port) = listening_port {
        object.insert("listening_port".into(), serde_json::json!(listening_port));
    } else {
        object.remove("listening_port");
    }
}

pub(crate) fn is_observation_failure(error: &LinkError) -> bool {
    matches!(
        error,
        LinkError::NotConnected
            | LinkError::PortBusy { .. }
            | LinkError::Timeout
            | LinkError::Protocol(_)
    )
}

pub(crate) fn enrich_link_status(
    v: &mut serde_json::Value,
    port: Option<u16>,
    session_token: Option<&str>,
    identity: Option<&EmulatorIdentity>,
) {
    let Some(obj) = v.as_object_mut() else {
        return;
    };
    // 이 MCP 바이너리가 빌드된 emucap git hash(build.rs 임베드). 운영자가 `git rev-parse --short HEAD`와
    // 대조해 실행 중 서버가 최신인지 확인한다 — 재빌드 안 하면 옛 hash 그대로라 stale이 드러난다.
    obj.insert("server_build".into(), serde_json::json!(BUILD_HASH));
    obj.insert(
        "identity_guard".into(),
        serde_json::json!({
            "mode": "session_token",
            "protected": session_token.is_some(),
            "session_token_present": session_token.is_some(),
            "session_token_file": token_file_status(port),
            "mismatch_policy": "hard_fail_on_handshake",
            "launcher_contract": "Use the MCP launch tool with status.listening_port. It passes the per-port session token automatically.",
        }),
    );
    let runtime_current = port.and_then(|port| {
        emucap::live::runtime::RuntimeStore::discover()
            .and_then(|store| store.read_current(port))
            .ok()
            .flatten()
    });
    if let Some(current) = runtime_current.as_ref() {
        obj.insert("runtime_instance".into(), current.public_value());
    }
    if let Some(identity) = identity {
        // 실행 중 에뮬레이터(어댑터)가 빌드/로드된 emucap git hash — server_build와 대칭. 운영자가
        // `git rev-parse --short HEAD`와 대조해 재빌드 필요 여부를 확인한다(server_build·emulator_build 둘 다).
        if let Some(build) = identity.build.as_deref() {
            obj.insert("emulator_build".into(), serde_json::json!(build));
        }
        obj.insert("emulator_identity".into(), redact_identity(identity));
        // 소유 인스턴스 정리 정보: 이 포트의 pidfile에서 이 세션이 띄운 프로세스 PID를 재발견해준다. agent가
        // launch 응답을 지나쳐도(다음 턴 등) 여기 pids만 kill하면 되므로, 자기 것을 못 찾아 broad pkill로
        // 도망쳐 타 세션 에뮬레이터를 죽이는 사고를 막는다.
        if let (Some(p), Some(current), Some(system), Some(launch_id)) = (
            port,
            runtime_current.as_ref(),
            identity.system.as_deref(),
            identity.launch_id.as_deref(),
        ) {
            if system_has_owned_pidfiles(system) && current.launch_id == launch_id {
                obj.insert(
                    "owned_instance".into(),
                    owned_instance_json(p, &current.launch_id),
                );
            }
        }
    }
}

fn system_has_owned_pidfiles(system: &str) -> bool {
    matches!(system, "nds" | "psp" | "ps2")
}

/// Read diagnostic PID files from the exact current generation. PID files do not replace the
/// runtime manifest's launch and process-start identities.
fn owned_instance_json(port: u16, launch_id: &str) -> serde_json::Value {
    let run_dir = match emucap::live::runtime::RuntimeStore::discover() {
        Ok(store) => store.generation_dir(port, launch_id),
        Err(error) => {
            return serde_json::json!({"run_dir": null, "pids": [], "error": error.to_string()})
        }
    };
    let mut pids = Vec::new();
    let mut pidfiles = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&run_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("pid") {
                continue;
            }
            let Ok(text) = emucap::path_safety::read_bounded_utf8_regular_file_no_follow(&path, 64)
            else {
                continue;
            };
            if let Ok(pid) = text.trim().parse::<u32>() {
                pids.push(pid);
                pidfiles.push(path.display().to_string());
            }
        }
    }
    pids.sort_unstable();
    serde_json::json!({
        "run_dir": run_dir.display().to_string(),
        "pids": pids,
        "pidfiles": pidfiles,
        "cleanup": "For a managed runtime, use stop(status.runtime_instance.launch_id). These pidfiles are diagnostic fallback data and do not replace launch-generation, lease, and process-start identity verification. Never use name- or path-based broad termination such as pkill, killall, or taskkill /IM.",
    })
}
