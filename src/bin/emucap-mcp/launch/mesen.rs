use super::plan::adapter_log_path;
use super::*;
use crate::args::LaunchExecutionProfileArgs;
use emucap::live::runtime::ExecutionProfileIdentity;

fn mesen_display(requested: Option<bool>) -> bool {
    requested.unwrap_or(true)
}

/// Refuse to publish a generation if native initialization differs from the request.
pub(super) fn mesen_display_ready(
    status: &serde_json::Value,
    requested: Option<bool>,
) -> Result<bool, String> {
    let headless = !mesen_display(requested);
    match status
        .pointer("/launch_start/headless")
        .and_then(|value| value.as_bool())
    {
        Some(actual) if actual == headless => Ok(true),
        Some(_) => Err(format!(
            "Mesen initialized in the wrong display mode (expected headless={headless})"
        )),
        None => Err("Mesen did not report its native display mode".into()),
    }
}

/// Mesen leg of `make_launch`: resolve the binary and system adapter, then hand off to the
/// cross-platform launcher.
pub(super) fn launch_mesen(
    port: u16,
    token: Option<&str>,
    runtime: RuntimeEnv<'_>,
    system: &str,
    args: &LaunchArgs,
    battery: &super::battery::DeclaredBattery,
) -> serde_json::Value {
    let Some(root) = find_repo_root() else {
        return serde_json::json!({ "launched": false, "error": "emucap repository root was not found; set EMUCAP_REPO_ROOT" });
    };
    let Some(binary) = emucap::launch::mesen::resolve_binary(&root) else {
        return serde_json::json!({
            "launched": false,
            "kind": "mesen-patch-required",
            "reason": "compatible Mesen binary was not found; run adapters/mesen2/build.sh or build.ps1 on Windows"
        });
    };
    let host_build = match emucap::launch::mesen::require_compatible_build(&root, &binary) {
        Ok(build) => build,
        Err(error) => {
            return serde_json::json!({
                "launched": false,
                "kind": "mesen-patch-required",
                "error": error.to_string(),
                "next_action": if cfg!(windows) { "adapters/mesen2/build.ps1" } else { "adapters/mesen2/build.sh" },
            });
        }
    };
    let entry = match system {
        "gamegear" => "adapters/mesen2/emucap-sms.lua",
        "gb" | "gbc" => "adapters/mesen2/emucap-gb.lua",
        "gba" => "adapters/mesen2/emucap-gba.lua",
        "nes" => "adapters/mesen2/emucap-nes.lua",
        _ => "adapters/mesen2/emucap-snes.lua",
    };
    let lua = root.join(entry);
    let log = match adapter_log_path(port, runtime, "mesen.log") {
        Ok(path) => path,
        Err(error) => return serde_json::json!({"launched": false, "error": error.to_string()}),
    };
    let repeatable = args.execution_profile == Some(LaunchExecutionProfileArgs::Repeatable);
    let execution_profile = emucap::launch::mesen::repeatable_profile(&lua)
        .filter(|_| repeatable)
        .map(|(profile, conditions)| ExecutionProfileIdentity {
            id: profile.into(),
            conditions_sha256: conditions.into(),
        });
    let spec = emucap::launch::mesen::Launch {
        binary: &binary,
        content: &args.content_path,
        lua: &lua,
        log_path: &log,
        port,
        name: args.name.as_deref(),
        build: Some(BUILD_HASH),
        session_token: token,
        runtime: Some(runtime),
        start_frozen: args.start_frozen,
        repeatable,
        sound: args.sound.unwrap_or(false),
        battery: battery.bytes.as_deref(),
    };
    let mut build_result = serde_json::json!(host_build);
    if let Some(inventory) = &host_build.runtime_components {
        build_result["runtime_components_sha256"] = inventory.fingerprint().into();
    }
    let display = mesen_display(args.display);
    match emucap::launch::mesen::launch_with_display(&spec, display) {
        Ok(pid) => serde_json::json!({
            "launched": true,
            "adapter": "mesen2",
            "display": display,
            "pid": pid,
            "port": port,
            "binary": binary.display().to_string(),
            "host_build": build_result,
            "log": log.display().to_string(),
            "emucap_home": log.parent().map(|path| path.display().to_string()),
            "isolation": "Mesen runs from an emucap-owned portable copy; user settings.json is not edited.",
            "execution_profile": execution_profile,
            "battery_input": battery.identity.clone(),
            "next_action": "launch returns after the adapter connects",
        }),
        Err(error) => serde_json::json!({ "launched": false, "error": error.to_string() }),
    }
}
