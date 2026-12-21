use super::plan::adapter_log_path;
use super::*;
use crate::args::LaunchExecutionProfileArgs;

/// PPSSPP/PSP leg of `make_launch`: spawn headless PPSSPP (debugger WebSocket) + the PSP WS bridge;
/// a 2-process launch like NDS/MAME PC-98. Mirrors adapters/ppsspp/launch.sh.
pub(super) fn launch_ppsspp(
    port: u16,
    token: Option<&str>,
    runtime: RuntimeEnv<'_>,
    a: &LaunchArgs,
) -> serde_json::Value {
    let Some(root) = find_repo_root() else {
        return serde_json::json!({ "launched": false, "error": "emucap repository root was not found; set EMUCAP_REPO_ROOT" });
    };
    let display = a.display.unwrap_or(false);
    // display=true (HITL) launches the PPSSPPSDL GUI build (a real window a human sees and plays);
    // default headless launches PPSSPPHeadless. Both carry the same fork patch stack and speak the
    // same debugger WebSocket, so the agent drives either identically.
    let binary = if display {
        let Some(gui) = ppsspp_launch::resolve_gui_binary(&root) else {
            return serde_json::json!({ "launched": false, "reason": "PPSSPPSDL GUI binary was not found; for display=true, build the PPSSPPSDL target with adapters/ppsspp/build.sh or set EMUCAP_PPSSPP_GUI_BIN" });
        };
        gui
    } else {
        let Some(headless) = ppsspp_launch::resolve_binary(&root) else {
            return serde_json::json!({ "launched": false, "reason": "PPSSPPHeadless binary was not found; build it with adapters/ppsspp/build.sh or set EMUCAP_PPSSPP_BIN" });
        };
        headless
    };
    let Some(bridge) = ppsspp_launch::resolve_bridge(&root) else {
        return serde_json::json!({ "launched": false, "reason": "PSP bridge binary was not found; build emucap-ppsspp-bridge in release mode or set EMUCAP_PSP_BRIDGE_BIN" });
    };
    let log = match adapter_log_path(port, runtime, "ppsspp.log") {
        Ok(path) => path,
        Err(error) => return serde_json::json!({"launched": false, "error": error.to_string()}),
    };
    let repeatable = a.execution_profile == Some(LaunchExecutionProfileArgs::Repeatable);
    let spec = ppsspp_launch::Launch {
        start_frozen: a.start_frozen,
        repeatable,
        binary: &binary,
        bridge: &bridge,
        content: &a.content_path,
        log_path: &log,
        port,
        name: a.name.as_deref(),
        session_token: token,
        runtime: Some(runtime),
        display,
    };
    match ppsspp_launch::launch(&spec) {
        Ok(launched) => serde_json::json!({
            "launched": true,
            "adapter": "ppsspp",
            "execution_profile":repeatable.then(||emucap::live::runtime::ExecutionProfileIdentity{id:ppsspp_launch::REPEATABLE_PROFILE_ID.into(),conditions_sha256:ppsspp_launch::REPEATABLE_CONDITIONS_SHA256.into()}),
            "pid": launched.ppsspp_pid,
            "ppsspp_pid": launched.ppsspp_pid,
            "bridge_pid": launched.bridge_pid,
            "ws_port": launched.ws_port,
            "display": display,
            "port": port,
            "binary": binary.display().to_string(),
            "bridge": bridge.display().to_string(),
            "log": log.display().to_string(),
            "note": if display {
                "Two-process launch with PPSSPP GUI and the PSP debugger WebSocket bridge. Opens a HITL window for human play through PPSSPP's native input mappings. The GUI boots without startBreak so the game runs immediately. On macOS, caffeinate keeps the display awake."
            } else {
                "Two-process launch with PPSSPPHeadless and the PSP debugger WebSocket bridge. PPSSPPHeadless runs without --timeout because that option terminates independently of WebSocket activity. If bridge spawn fails after PPSSPP starts, the Rust launcher terminates PPSSPP."
            },
            "next_action": "launch returns after the adapter connects",
        }),
        Err(e) => serde_json::json!({ "launched": false, "error": e.to_string() }),
    }
}
