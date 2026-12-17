use super::plan::adapter_log_path;
use super::*;
use crate::LaunchExecutionProfileArgs;

/// PCSX2/PS2 leg of `make_launch`: start the pinned PINE fork with an isolated data root and relay
/// its PINE socket through the Rust bridge.
pub(super) fn launch_pcsx2(
    port: u16,
    token: Option<&str>,
    runtime: RuntimeEnv<'_>,
    a: &LaunchArgs,
    content_graph: Option<&emucap::content_identity::ContentIdentity>,
) -> serde_json::Value {
    let Some(root) = find_repo_root() else {
        return serde_json::json!({ "launched": false, "error": "emucap repository root was not found; set EMUCAP_REPO_ROOT" });
    };
    let Some(binary) = pcsx2_launch::resolve_binary(&root) else {
        return serde_json::json!({
            "launched": false,
            "kind": "pcsx2-patch-required",
            "reason": "compatible PCSX2 binary not found; run adapters/pcsx2/build.sh or set EMUCAP_PCSX2_BIN",
        });
    };
    let host_build = match pcsx2_launch::require_compatible_build(&root, &binary) {
        Ok(build) => build,
        Err(error) => {
            return serde_json::json!({
                "launched": false,
                "kind": "pcsx2-patch-required",
                "error": error.to_string(),
                "next_action": "adapters/pcsx2/build.sh",
            });
        }
    };
    let Some(bridge) = pcsx2_launch::resolve_bridge(&root) else {
        return serde_json::json!({
            "launched": false,
            "reason": "PS2 bridge binary not found; run cargo build --release --bin emucap-pcsx2-bridge or set EMUCAP_PCSX2_BRIDGE_BIN",
        });
    };
    let bios = match pcsx2_launch::resolve_bios() {
        Ok(path) => path,
        Err(error) => {
            return serde_json::json!({
                "launched": false,
                "reason": error.to_string(),
                "required_user_input": "Set EMUCAP_PCSX2_BIOS to an absolute path for a legally obtained PS2 BIOS file.",
            });
        }
    };
    let display = a.display.unwrap_or(false);
    let log = match adapter_log_path(port, runtime, "pcsx2.log") {
        Ok(path) => path,
        Err(error) => return serde_json::json!({"launched": false, "error": error.to_string()}),
    };
    let launch = pcsx2_launch::Launch {
        binary: &binary,
        bridge: &bridge,
        bios: &bios,
        content_graph,
        content: &a.content_path,
        log_path: &log,
        port,
        name: a.name.as_deref(),
        session_token: token,
        runtime: Some(runtime),
        display,
        secondary: match a.execution_profile {
            Some(LaunchExecutionProfileArgs::Pcsx2IopInterpreter) => {
                Some(pcsx2_launch::Secondary::Iop)
            }
            Some(LaunchExecutionProfileArgs::Pcsx2Vu0Micro) => Some(pcsx2_launch::Secondary::Vu0),
            Some(LaunchExecutionProfileArgs::Pcsx2Vu1Micro) => Some(pcsx2_launch::Secondary::Vu1),
            _ => None,
        },
        bios_reset: a.execution_profile == Some(LaunchExecutionProfileArgs::Pcsx2BiosReset),
        elf_entry: a.execution_profile == Some(LaunchExecutionProfileArgs::Pcsx2ElfEntry),
    };
    match pcsx2_launch::launch(&launch) {
        Ok(launched) => serde_json::json!({
            "launched": true,
            "adapter": "pcsx2",
            "system": "ps2",
            "pid": launched.pcsx2_pid,
            "pcsx2_pid": launched.pcsx2_pid,
            "bridge_pid": launched.bridge_pid,
            "pine_slot": launched.pine_slot,
            "pine_socket": launched.pine_socket.map(|path| path.display().to_string()),
            "data_root": launched.data_root.display().to_string(),
            "display": display,
            "port": port,
            "binary": binary.display().to_string(),
            "bridge": bridge.display().to_string(),
            "host_build": host_build,
            "start_frozen": launch.elf_entry || launch.bios_reset,
            "execution_profile": launch.elf_entry.then(pcsx2_launch::elf_entry_profile).or_else(|| launch.bios_reset.then(pcsx2_launch::bios_reset_profile)).or_else(|| launch.secondary.map(pcsx2_launch::Secondary::identity)),
            "bios": bios.display().to_string(),
            "log": log.display().to_string(),
            "isolation": "PCSX2 uses a generation-owned data root. Interpreter recording stages the selected BIOS and guest media.",
            "next_action": "launch returns after the adapter connects",
        }),
        Err(error) => serde_json::json!({ "launched": false, "error": error.to_string() }),
    }
}
