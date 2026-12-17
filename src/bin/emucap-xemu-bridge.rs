use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context};
use emucap::gdb_rsp::{GdbBridgeEnv, GdbRspClient};
use emucap::live::reconnect::{serve_reconnecting_controlled, BridgeReply, ProcessDependency};
use emucap::qmp::QmpClient;
use emucap::xemu_bridge::{XemuBridge, XemuMachineIdentity, XemuStateEnvironment};
use emucap::xemu_native_auth::{connect_authenticated, XemuNativeEndpoint};

fn main() -> anyhow::Result<()> {
    let args = std::env::args().collect::<Vec<_>>();
    if args.len() != 4 {
        eprintln!("usage: emucap-xemu-bridge <EMUCAP_PORT> <QMP_HOST:PORT> <GDB_HOST:PORT>");
        std::process::exit(2);
    }
    let emucap_port = parse_port(&args[1]).context("invalid EMUCAP_PORT")?;
    let (qmp_host, qmp_port) = parse_endpoint(&args[2]).context("invalid QMP endpoint")?;
    let (gdb_host, gdb_port) = parse_endpoint(&args[3]).context("invalid GDB endpoint")?;
    let screen_root = std::env::var_os("EMUCAP_XEMU_SCREEN_ROOT")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("EMUCAP_XEMU_SCREEN_ROOT is required"))?;
    let native_token = std::env::var("EMUCAP_NATIVE_DEBUG_TOKEN")
        .context("EMUCAP_NATIVE_DEBUG_TOKEN is required for xemu native authentication")?;

    eprintln!(
        "[xemu-rust] connecting qmp={qmp_host}:{qmp_port} gdb={gdb_host}:{gdb_port} emucap=127.0.0.1:{emucap_port}"
    );
    let native_timeout = Duration::from_secs(5);
    let connect_wait = Duration::from_secs(30);
    let qmp_stream = connect_authenticated(
        &qmp_host,
        qmp_port,
        &native_token,
        XemuNativeEndpoint::Qmp,
        native_timeout,
        connect_wait,
    )
    .with_context(|| format!("authenticate xemu QMP at {qmp_host}:{qmp_port}"))?;
    let qmp = QmpClient::from_authenticated_stream(qmp_stream, native_timeout)
        .with_context(|| format!("initialize xemu QMP at {qmp_host}:{qmp_port}"))?;
    let gdb_stream = connect_authenticated(
        &gdb_host,
        gdb_port,
        &native_token,
        XemuNativeEndpoint::Gdb,
        native_timeout,
        connect_wait,
    )
    .with_context(|| format!("authenticate xemu GDB at {gdb_host}:{gdb_port}"))?;
    let gdb = GdbRspClient::from_authenticated_stream(gdb_stream, native_timeout)
        .context("initialize authenticated xemu GDB stream")?;
    let controlled_start = std::env::var("EMUCAP_START_FROZEN").ok().as_deref() == Some("1");
    let machine_identity =
        XemuMachineIdentity::from_process_env().map_err(|error| anyhow!(error))?;
    let state_environment =
        XemuStateEnvironment::from_process_env().map_err(|error| anyhow!(error))?;
    let mut bridge = XemuBridge::new(
        qmp,
        gdb,
        GdbBridgeEnv::from_process_env(),
        screen_root,
        controlled_start,
        machine_identity,
        state_environment,
    );
    let dependency =
        ProcessDependency::from_process_env().context("load emulator process dependency")?;

    if std::env::var("EMUCAP_XEMU_GUEST_DISPATCH").as_deref() == Ok("1") {
        let runtime = std::env::var("EMUCAP_LAUNCH_ID")
            .context("Xbox recording needs managed launch identity")?;
        bridge.request_dispatch();
        bridge.select_snapshot_image(
            std::env::var("EMUCAP_XEMU_SNAPSHOT_SELECTED").as_deref() == Ok("1"),
        );
        return emucap::live::reconnect::owned::serve_reconnecting_owned(
            emucap_port,
            "xemu-rust",
            bridge,
            move || {
                dependency
                    .as_ref()
                    .and_then(ProcessDependency::terminal_reason)
            },
            emucap::live::reconnect::cancellation::TemporalAdmission {
                runtime,
                methods: vec![],
            },
        )
        .context("serve owned Xbox recording");
    }
    serve_reconnecting_controlled(
        emucap_port,
        "xemu-rust",
        move |request| {
            let response = bridge.handle_request(request);
            if bridge.backend_terminal() {
                BridgeReply::terminate_with(response)
            } else {
                BridgeReply::continue_with(response)
            }
        },
        move || {
            dependency
                .as_ref()
                .and_then(ProcessDependency::terminal_reason)
        },
    )
    .context("serve reconnecting xemu session")
}

fn parse_port(raw: &str) -> anyhow::Result<u16> {
    let port = raw
        .parse::<u16>()
        .map_err(|_| anyhow!("expected decimal TCP port, got {raw:?}"))?;
    if port == 0 {
        Err(anyhow!("port must be in 1..=65535"))
    } else {
        Ok(port)
    }
}

fn parse_endpoint(raw: &str) -> anyhow::Result<(String, u16)> {
    let (host, port) = raw
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("expected endpoint as HOST:PORT"))?;
    if host.is_empty() {
        return Err(anyhow!("endpoint host is empty"));
    }
    Ok((host.into(), parse_port(port)?))
}
