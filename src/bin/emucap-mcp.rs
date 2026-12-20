use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use emucap::live::broker_link;
use emucap::live::continuity;
use emucap::live::link::{EmulatorIdentity, EmulatorLink, LinkError};
use emucap::live::tcp;
use emucap::live::tools::{self, ToolOutput};
use emucap::mcp_result::{
    boolean_outcome_result, error_result, link_error_result, tool_output_result,
};
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{tool, tool_handler, tool_router, ServerHandler, ServiceExt};

#[path = "emucap-mcp/analysis_surface.rs"]
mod analysis_surface;
#[path = "emucap-mcp/args.rs"]
mod args;
#[path = "emucap-mcp/debug_surface.rs"]
mod debug_surface;
#[path = "emucap-mcp/instructions.rs"]
mod instructions;
#[path = "emucap-mcp/launch.rs"]
mod launch;
#[path = "emucap-mcp/memory_write.rs"]
mod memory_write;
#[path = "emucap-mcp/observation_speed.rs"]
mod observation_speed;
#[path = "emucap-mcp/pointer_surface.rs"]
mod pointer_surface;
#[path = "emucap-mcp/reattach.rs"]
mod reattach;
#[path = "emucap-mcp/recording.rs"]
mod recording;
#[path = "emucap-mcp/regression.rs"]
mod regression;
#[path = "emucap-mcp/regression_import.rs"]
mod regression_import;
#[cfg(test)]
#[path = "emucap-mcp/regression_import_tests.rs"]
mod regression_import_tests;
#[path = "emucap-mcp/regression_tools.rs"]
mod regression_tools;
#[path = "emucap-mcp/request_ownership.rs"]
mod request_ownership;
#[path = "emucap-mcp/server_handler.rs"]
mod server_handler;
#[path = "emucap-mcp/state_snapshot.rs"]
mod state_snapshot;
#[path = "emucap-mcp/status.rs"]
mod status;
#[path = "emucap-mcp/stop.rs"]
mod stop;
#[path = "emucap-mcp/temporal.rs"]
mod temporal;
#[cfg(test)]
#[path = "emucap-mcp/tests.rs"]
mod tests;
#[cfg(windows)]
#[path = "emucap-mcp/windows.rs"]
mod windows;

use crate::args::*;
use crate::instructions::SERVER_INSTRUCTIONS;
use crate::launch::{apply_task_entry_transition, make_launch_plan, make_launch_with_import_root};
use crate::reattach::make_reattach;
use crate::regression::{
    default_session_port, determinism_preflight_failure, ensure_capabilities_loaded,
    ensure_capabilities_loaded_before, parse_observe_spec, prepare_case, prepare_suite,
    regression_deadline, run_prepared_case, verify_determinism_prepared_core, DetOutcome,
};
#[cfg(test)]
use crate::server_handler::{broker_session_ready, spawn_reaped};
use crate::status::{
    apply_capability_revision, content_identity_for_rom_info, make_bootstrap_value,
    normalize_rom_sha1, observe_control_state,
};
use crate::stop::make_stop;

const STATIC_MCP_METADATA_TTL_MS: u64 = 3_600_000;

type SharedLink = Arc<Mutex<dyn EmulatorLink + Send>>;

fn invalid_request_result(message: impl std::fmt::Display) -> CallToolResult {
    error_result("invalid_request", message)
}

#[derive(Clone)]
struct SurfaceStatusCache {
    identity: EmulatorIdentity,
    status: serde_json::Value,
}

#[derive(Clone)]
struct Emucap {
    link: SharedLink,
    memory_import_root: Option<emucap::mcp_files::MemoryImportRoot>,
    export_root: Option<emucap::mcp_files::McpExportRoot>,
    control_slot: Arc<tokio::sync::Semaphore>,
    connection: request_ownership::Connection,
    last_full_surface_status: Arc<Mutex<Option<SurfaceStatusCache>>>,
    tool_router: ToolRouter<Emucap>,
}

#[tool_router(router = tool_router)]
impl Emucap {
    #[cfg(test)]
    fn new(link: SharedLink) -> Self {
        Self::with_file_roots(link, None, None)
    }

    fn with_file_roots(
        link: SharedLink,
        memory_import_root: Option<emucap::mcp_files::MemoryImportRoot>,
        export_root: Option<emucap::mcp_files::McpExportRoot>,
    ) -> Self {
        Self {
            link,
            memory_import_root,
            export_root,
            control_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            connection: Default::default(),
            last_full_surface_status: Arc::new(Mutex::new(None)),
            tool_router: Self::tool_router(),
        }
    }

    fn apply_file_authority(&self, value: &mut serde_json::Value) {
        let import_enabled = self.memory_import_root.is_some();
        value["host_file_authority"] = serde_json::json!({
            "memory_import": {
                "enabled": import_enabled,
                "root_env": emucap::mcp_files::EMUCAP_MEMORY_IMPORT_ROOT,
                "purposes": [
                    "write_memory.input_file",
                    "launch.battery_path",
                    "record_window.input_path",
                    "record_window.save_start.path",
                    "analysis.regression_run.suite_dir",
                    "analysis.verify_determinism.case_dir",
                    "snapshot_receipt.path"
                ],
                "file_policy": "regular_single_link_no_symlink_components",
                "directory_policy": "existing_real_no_symlink_directory_with_bounded_retained_handle_staging",
            },
            "export": {
                "enabled": self.export_root.is_some(),
                "root_env": emucap::mcp_files::EMUCAP_EXPORT_ROOT,
                "destination_policy": "create_new_under_existing_parent",
            }
        });
        if let Some(constraints) = value
            .pointer_mut("/contracts/constraints")
            .and_then(serde_json::Value::as_object_mut)
        {
            constraints.insert(
                "memory.write.input_sources".into(),
                if import_enabled {
                    serde_json::json!(["hex", "file"])
                } else {
                    serde_json::json!(["hex"])
                },
            );
            constraints.insert(
                "memory.write.file_root_env".into(),
                serde_json::json!(emucap::mcp_files::EMUCAP_MEMORY_IMPORT_ROOT),
            );
            constraints.insert(
                "memory.write.file_policy".into(),
                serde_json::json!("regular_single_link_no_symlink_components"),
            );
        }
    }

    fn admit_export_file(
        &self,
        path: &str,
    ) -> Result<emucap::mcp_files::McpExportSlot, CallToolResult> {
        let root = self.export_root.as_ref().ok_or_else(|| {
            invalid_request_result(format!(
                "file export is disabled; set {} to an existing directory and restart the MCP server",
                emucap::mcp_files::EMUCAP_EXPORT_ROOT
            ))
        })?;
        root.admit_new_file(std::path::Path::new(path))
            .map_err(|error| invalid_request_result(format!("file export rejected: {error}")))
    }

    fn authorize_export_directory(
        &self,
        path: &std::path::Path,
    ) -> Result<emucap::mcp_files::McpExportDirectory, CallToolResult> {
        let root = self.export_root.as_ref().ok_or_else(|| {
            invalid_request_result(format!(
                "file export is disabled; set {} to an existing directory and restart the MCP server",
                emucap::mcp_files::EMUCAP_EXPORT_ROOT
            ))
        })?;
        root.admit_existing_directory(path)
            .map_err(|error| invalid_request_result(format!("export directory rejected: {error}")))
    }

    fn admit_export_directory_leaf(
        &self,
        path: &str,
    ) -> Result<emucap::mcp_files::McpExportDirectorySlot, CallToolResult> {
        let root = self.export_root.as_ref().ok_or_else(|| {
            invalid_request_result(format!(
                "directory export is disabled; set {} to an existing directory and restart the MCP server",
                emucap::mcp_files::EMUCAP_EXPORT_ROOT
            ))
        })?;
        root.admit_new_directory(std::path::Path::new(path))
            .map_err(|error| invalid_request_result(format!("directory export rejected: {error}")))
    }

    fn visible_tools(&self) -> Vec<rmcp::model::Tool> {
        self.tool_router.list_all()
    }

    /// 포이즌 내성 lock. 한 도구가 lock을 쥔 채 panic하면 뮤텍스가 poisoned되는데, 이후 모든
    /// `lock().unwrap()`이 panic해 서버 전체가 죽고 세션 재시작을 강요한다. poison을 무시하고
    /// 가드를 회수해 서버를 살린다 — 링크 상태가 어긋났어도 다음 호출의 ensure_connected/raw_call이
    /// 재동기화한다(죽은 conn이면 비우고 재수락).
    fn link(&self) -> std::sync::MutexGuard<'_, dyn EmulatorLink + Send + 'static> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn current_surface_status(&self) -> Result<serde_json::Value, CallToolResult> {
        let mut link = self.link();
        self.surface_status_with_link(&mut *link)
    }

    fn surface_status_with_link(
        &self,
        link: &mut dyn EmulatorLink,
    ) -> Result<serde_json::Value, CallToolResult> {
        match observe_control_state(link) {
            Ok(mut observation) => {
                self.apply_file_authority(&mut observation.status);
                apply_capability_revision(&mut observation.status, None);
                if observation
                    .status
                    .get("connected")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
                {
                    self.remember_surface_status(
                        &link.capabilities().identity,
                        &observation.status,
                    );
                }
                Ok(observation.status)
            }
            Err(error) => Err(link_error_result(error)),
        }
    }

    fn remember_surface_status(&self, identity: &EmulatorIdentity, status: &serde_json::Value) {
        *self
            .last_full_surface_status
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(SurfaceStatusCache {
            identity: identity.clone(),
            status: status.clone(),
        });
    }

    fn surface_description_status(&self) -> Result<serde_json::Value, CallToolResult> {
        let mut link = self.link();
        let connected = link.continuity().transport.state
            == emucap::live::continuity::TransportState::Connected;
        if connected {
            let current_identity = &link.capabilities().identity;
            if let Some(cached) = self
                .last_full_surface_status
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .filter(|cached| &cached.identity == current_identity)
            {
                return Ok(cached.status.clone());
            }
            // A successful launch negotiates identity before any public status call.
            // Populate this generation's full catalog on first discovery.
            return self.surface_status_with_link(&mut *link);
        }
        let mut status = serde_json::json!({
            "connected": false,
            "methods": [],
            "contracts": {
                "catalog": emucap::contracts::CATALOG_ID,
                "state": "unreported"
            }
        });
        self.apply_file_authority(&mut status);
        apply_capability_revision(&mut status, None);
        Ok(status)
    }

    fn validate_routed_operation(
        &self,
        status: &serde_json::Value,
        surface: &str,
        operation: &str,
        known_revision: Option<&str>,
        supported: bool,
        advertised: bool,
    ) -> Result<(), CallToolResult> {
        if !supported {
            return Err(invalid_request_result(format!(
                "unknown {surface} operation: {operation}; call operation=describe"
            )));
        }
        let Some(current_revision) = status
            .get("capability_revision")
            .and_then(serde_json::Value::as_str)
        else {
            return Err(invalid_request_result(
                "current capability revision is unavailable; call status and describe again",
            ));
        };
        if known_revision != Some(current_revision) {
            return Err(link_error_result(LinkError::Emulator {
                kind: "bad_state".into(),
                message: format!(
                    "{surface} capability revision changed or was omitted; call operation=describe and retry with known_capability_revision={current_revision}"
                ),
            }));
        }
        if !advertised {
            return Err(link_error_result(LinkError::Emulator {
                kind: "unsupported".into(),
                message: format!(
                    "{operation} is not available in capability revision {current_revision}; call {surface}(operation=describe)"
                ),
            }));
        }
        Ok(())
    }

    #[tool(
        description = "Start here. Establishes the listener and returns compact task routing. Use include for the full system catalog or installation paths."
    )]
    async fn bootstrap(&self, Parameters(a): Parameters<BootstrapArgs>) -> CallToolResult {
        let mut link = self.link();
        match make_bootstrap_value(
            &mut *link,
            a.includes(BootstrapDetail::Systems),
            a.includes(BootstrapDetail::Installation),
            a.includes(BootstrapDetail::Runtimes),
        ) {
            Ok(mut v) => {
                self.apply_file_authority(&mut v);
                tool_output_result(ToolOutput::Json(v))
            }
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Plan an adapter launch without starting it; returns validated arguments or required user input."
    )]
    async fn launch_plan(&self, Parameters(a): Parameters<LaunchPlanArgs>) -> CallToolResult {
        let mut link = self.link();
        match make_bootstrap_value(&mut *link, false, false, false) {
            Ok(mut bootstrap) => {
                self.apply_file_authority(&mut bootstrap);
                let port = bootstrap
                    .pointer("/listener/port")
                    .and_then(|v| v.as_u64())
                    .and_then(|p| u16::try_from(p).ok());
                let mut plan = make_launch_plan(port, &a);
                apply_task_entry_transition(&mut plan, &a, &bootstrap);
                tool_output_result(ToolOutput::Json(plan))
            }
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Launch with the resolved adapter, start its managed bridge if needed, wait for readiness, and return process identity and outcome."
    )]
    async fn launch(&self, Parameters(a): Parameters<LaunchArgs>) -> CallToolResult {
        let mut link = self.link();
        boolean_outcome_result(
            make_launch_with_import_root(&mut *link, &a, self.memory_import_root.as_ref()),
            "launched",
        )
    }

    #[tool(
        description = "Reattach one exact managed generation after its former control lease has been returned."
    )]
    async fn reattach(&self, Parameters(a): Parameters<ReattachArgs>) -> CallToolResult {
        let mut link = self.link();
        boolean_outcome_result(make_reattach(&mut *link, &a), "reattached")
    }

    #[tool(description = "Terminate the exact managed launch generation after ownership checks.")]
    async fn stop(&self, Parameters(a): Parameters<StopArgs>) -> CallToolResult {
        let mut link = self.link();
        boolean_outcome_result(make_stop(&mut *link, &a), "stopped")
    }

    #[tool(description = "Read a byte range from the running game's memory.")]
    async fn read_memory(&self, Parameters(a): Parameters<ReadMemoryArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::read_memory(&mut *link, &a.memory_type, a.address.get(), a.length.get()) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Read ordered memory ranges together at one frozen boundary. Pause first if running. Use the windows and limits in status.memory_batch_capability; success returns every requested range."
    )]
    async fn read_memory_batch(
        &self,
        Parameters(a): Parameters<ReadMemoryBatchArgs>,
    ) -> CallToolResult {
        observation_speed::read_memory_batch(&mut *self.link(), a)
    }

    async fn probe(&self, Parameters(a): Parameters<ProbeArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::probe(
            &mut *link,
            &a.state,
            a.frame,
            &a.memory_type,
            a.address.get(),
            a.length.get(),
        ) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn find_pattern(&self, Parameters(a): Parameters<FindPatternArgs>) -> CallToolResult {
        let export = match a.output_path.as_deref() {
            Some(path) => match self.admit_export_file(path) {
                Ok(slot) => Some(slot),
                Err(error) => return error,
            },
            None => None,
        };
        let mut link = self.link();
        match tools::find_pattern(
            &mut *link,
            &a.memory_type,
            &a.hex,
            a.start.map(Num::get).unwrap_or(0),
            a.length.map(Num::get),
            a.max_matches,
            a.align,
        ) {
            Ok(ToolOutput::Json(v)) => match export.as_ref() {
                Some(slot) => match emucap::offload::offload_result_to_slot(&v, slot) {
                    Ok(s) => tool_output_result(ToolOutput::Json(s)),
                    Err(e) => link_error_result(LinkError::Protocol(e)),
                },
                None => tool_output_result(ToolOutput::Json(v)),
            },
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Capture the screen with a hash and available frame and freshness provenance."
    )]
    async fn screenshot(&self, Parameters(a): Parameters<ScreenshotArgs>) -> CallToolResult {
        let export = match a.save_path.as_deref() {
            Some(path) => match self.admit_export_file(path) {
                Ok(slot) => Some(slot),
                Err(error) => return error,
            },
            None => None,
        };
        let mut link = self.link();
        match tools::screenshot(&mut *link, None) {
            Ok(mut output) => {
                if let Some(slot) = export.as_ref() {
                    let ToolOutput::Image {
                        png_base64,
                        saved_path,
                        ..
                    } = &mut output
                    else {
                        return link_error_result(LinkError::Protocol(
                            "screenshot returned a non-image result".into(),
                        ));
                    };
                    let bytes = match base64::engine::general_purpose::STANDARD
                        .decode(png_base64.as_bytes())
                    {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            return link_error_result(LinkError::Protocol(format!(
                                "failed to decode verified screenshot: {error}"
                            )))
                        }
                    };
                    if let Err(error) = slot.publish_new(&bytes) {
                        return link_error_result(LinkError::Protocol(format!(
                            "failed to publish screenshot: {error}"
                        )));
                    }
                    *saved_path = Some(slot.path().display().to_string());
                }
                tool_output_result(output)
            }
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "Read emulator state registers, optionally filtered by group.")]
    async fn get_state(&self, Parameters(a): Parameters<StateArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::get_state(&mut *link, &a.groups, a.cpu.as_deref()) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn get_video_state(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::get_video_state(&mut *link) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn resolve_tile(&self, Parameters(a): Parameters<ResolveTileArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::resolve_tile(&mut *link, a.nbg, a.x, a.y) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn set_layer_enable(
        &self,
        Parameters(a): Parameters<SetLayerEnableArgs>,
    ) -> CallToolResult {
        let mut link = self.link();
        let layers = a.layers.unwrap_or_default();
        match tools::set_layer_enable(&mut *link, &layers, a.mask) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Read the running content identity and its normalized Tracking identifier. Establish actual loader consumption using separate runtime evidence."
    )]
    async fn get_rom_info(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let (result, endpoint_port, live_launch_id) = {
            let mut link = self.link();
            let result = tools::get_rom_info(&mut *link);
            let endpoint_port = link.endpoint_port();
            let live_launch_id = link.capabilities().identity.launch_id.clone();
            (result, endpoint_port, live_launch_id)
        };
        match result {
            Ok(ToolOutput::Json(mut v)) => {
                let content_identity = match content_identity_for_rom_info(
                    &v,
                    endpoint_port,
                    live_launch_id.as_deref(),
                ) {
                    Ok(identity) => identity,
                    Err(error) => return error_result("content_identity_error", error),
                };
                normalize_rom_sha1(&mut v, content_identity.as_ref());
                tool_output_result(ToolOutput::Json(v))
            }
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Mount or eject one live media device while frozen. Read device IDs from status.media_devices; provide exactly one of path or eject=true."
    )]
    async fn change_media(&self, Parameters(a): Parameters<ChangeMediaArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::change_media(
            &mut *link,
            &a.device,
            a.path.as_deref(),
            a.eject,
            a.expected_sha1.as_deref(),
        ) {
            Ok(output) => tool_output_result(output),
            Err(error) => link_error_result(error),
        }
    }

    #[tool(
        description = "Read live state and capabilities. Pass the prior capability_revision to omit an unchanged catalog while retaining live state."
    )]
    async fn status(&self, Parameters(a): Parameters<StatusArgs>) -> CallToolResult {
        let mut link = self.link();
        match observe_control_state(&mut *link) {
            Ok(mut observation) => {
                let connected = observation
                    .status
                    .get("connected")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if connected {
                    match status::reconcile_connected_recording(&mut *link) {
                        Ok(true) => match observe_control_state(&mut *link) {
                            Ok(refreshed) => observation = refreshed,
                            Err(error) => {
                                observation.status["recording_recovery"] = serde_json::json!({
                                    "state": "reconciled_but_refresh_failed",
                                    "error": error.to_string(),
                                    "next_action": "Call status again; do not edit capture metadata by hand."
                                });
                            }
                        },
                        Ok(false) => {}
                        Err(error) => {
                            observation.status["recording_recovery"] = serde_json::json!({
                                "state": "blocked",
                                "error": error.to_string(),
                                "next_action": "Keep the exact generation isolated and call status again after its former controller has exited or cleanup becomes verifiable."
                            });
                        }
                    }
                    let mut full_status = observation.status.clone();
                    self.apply_file_authority(&mut full_status);
                    apply_capability_revision(&mut full_status, None);
                    self.remember_surface_status(&link.capabilities().identity, &full_status);
                    self.apply_file_authority(&mut observation.status);
                    apply_capability_revision(
                        &mut observation.status,
                        a.known_capability_revision.as_deref(),
                    );
                } else {
                    self.apply_file_authority(&mut observation.status);
                    apply_capability_revision(
                        &mut observation.status,
                        a.known_capability_revision.as_deref(),
                    );
                }
                tool_output_result(ToolOutput::Json(observation.status))
            }
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Read the last known-good status and preserved transport or adapter failure capsule. This does not contact the emulator and remains available after disconnection."
    )]
    async fn get_failure_context(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let mut link = self.link();
        tool_output_result(ToolOutput::Json(link.failure_context()))
    }

    async fn dismiss_failure(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let mut link = self.link();
        if !link
            .capabilities()
            .methods
            .iter()
            .any(|method| method == "dismiss_failure")
        {
            return link_error_result(LinkError::Emulator {
                kind: "unsupported".into(),
                message: "connected adapter does not advertise dismiss_failure".into(),
            });
        }
        match tools::dismiss_failure(&mut *link) {
            Ok(output) => tool_output_result(output),
            Err(error) => link_error_result(error),
        }
    }

    #[tool(
        description = "Write bounded bytes from inline hex or an MCP-host raw-file slice to an advertised memory region."
    )]
    async fn write_memory(&self, Parameters(a): Parameters<WriteMemoryArgs>) -> CallToolResult {
        let generation = if a.input_file.is_some() {
            memory_write::generation_marker(self.link().capabilities())
        } else {
            None
        };
        let prepared = match memory_write::prepare_write(&a, self.memory_import_root.as_ref()).await
        {
            Ok(prepared) => prepared,
            Err(error) => return link_error_result(error),
        };
        let mut l = self.link();
        if generation.is_some() && generation != memory_write::generation_marker(l.capabilities()) {
            return link_error_result(LinkError::Emulator {
                kind: "bad_state".into(),
                message: "runtime generation changed while staging file input; retry against the current status".into(),
            });
        }
        match tools::write_memory_bytes(&mut *l, &a.memory_type, a.address.get(), &prepared.bytes) {
            Ok(o) => tool_output_result(memory_write::with_provenance(o, &prepared)),
            Err(e) => link_error_result(e),
        }
    }

    async fn set_input(&self, Parameters(a): Parameters<InputArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::set_controller_state(&mut *l, a.port, &a.buttons, &a.axes) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn pulse_while_running(&self, Parameters(a): Parameters<PressArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::press_buttons(&mut *l, a.port, &a.buttons, a.frames) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn move_pointer(&self, Parameters(a): Parameters<MovePointerArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::move_pointer(&mut *link, a.port, a.dx, a.dy, a.frames) {
            Ok(output) => tool_output_result(output),
            Err(error) => link_error_result(error),
        }
    }

    async fn click_pointer(&self, Parameters(a): Parameters<ClickPointerArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::click_pointer(
            &mut *link,
            a.port,
            &a.button,
            a.press_frames,
            a.after_frames,
        ) {
            Ok(output) => tool_output_result(output),
            Err(error) => link_error_result(error),
        }
    }

    async fn drag_pointer(&self, Parameters(a): Parameters<DragPointerArgs>) -> CallToolResult {
        let mut link = self.link();
        match tools::drag_pointer(
            &mut *link,
            a.port,
            &a.button,
            a.dx,
            a.dy,
            a.move_frames,
            a.after_frames,
        ) {
            Ok(output) => tool_output_result(output),
            Err(error) => link_error_result(error),
        }
    }

    #[tool(
        description = "Move, click, or drag an advertised mouse or relative pointer. Use tap for button/key input. Call operation=describe first; execution stays in this Control session and requires the returned capability revision."
    )]
    async fn pointer(&self, Parameters(a): Parameters<RoutedOperationArgs>) -> CallToolResult {
        pointer_surface::execute(self, a).await
    }

    async fn touch(&self, Parameters(a): Parameters<TouchArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::touch(&mut *l, a.port, a.x, a.y, a.frames, a.release) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Apply buttons and supported stick axes for press_frames, then release this input and advance after_frames. Use timing={unit:input_polls,press:N,after:M} instead for advertised poll timing. Supports long holds and simultaneous controls. Returns frozen. Read controls and limits from full status."
    )]
    async fn tap(
        &self,
        Parameters(a): Parameters<TapArgs>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        temporal::execute(self.link.clone(), temporal::Operation::Tap(a), context).await
    }

    async fn hold_until(&self, Parameters(a): Parameters<HoldUntilArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::hold_until(
            &mut *l,
            a.port,
            &a.buttons,
            &a.memory_type,
            a.address.get(),
            a.length.get(),
            a.max_frames,
        ) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Save emulator state. Profiles advertising instruction_snapshot_capture require snapshot_key and issue a retained instruction receipt without recording. Reusing a key observes the original attempt. preserve_for_recording requires advertised state_load. Use mark_external_origin at an advertised screen boundary. Neo Geo previews the first dispatch and returns to the saved state. Dolphin writes a pending marker for calibration on a separate managed launch."
    )]
    async fn save_state(
        &self,
        Parameters(a): Parameters<SaveStateArgs>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        if a.mark_external_origin && (a.preserve_for_recording || a.snapshot_key.is_some()) {
            return invalid_request_result(
                "mark_external_origin is distinct from recording and instruction receipts",
            );
        }
        if a.preserve_for_recording && a.snapshot_key.is_some() {
            return invalid_request_result(
                "snapshot_key and preserve_for_recording are distinct receipt classes",
            );
        }
        let export_root = match self.export_root.clone() {
            Some(root) => root,
            None => {
                return invalid_request_result(format!(
                    "file export is disabled; set {} to an existing directory and restart the MCP server",
                    emucap::mcp_files::EMUCAP_EXPORT_ROOT
                ))
            }
        };
        state_snapshot::save(self.link.clone(), a, export_root, context).await
    }

    #[tool(
        description = "Reverify a producer-retained instruction snapshot receipt and optional copy. Works after emulator shutdown without a live lease. This verifies producer issuance and bytes, not decoded-state semantics or consumer claims."
    )]
    async fn snapshot_receipt(
        &self,
        Parameters(a): Parameters<SnapshotReceiptArgs>,
    ) -> CallToolResult {
        let copy = match state_snapshot::read_snapshot_copy(
            self.memory_import_root.as_ref(),
            a.path.as_deref(),
        ) {
            Ok(copy) => copy,
            Err(error) => return error,
        };
        match emucap::live::snapshot::verify_with_copy_bytes(
            &a.snapshot_key,
            copy.as_deref(),
            a.expected_launch_id.as_deref(),
        ) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Load emulator state from a file. With expected_sha256, require status.verified_state_load and restore the exact matching bytes."
    )]
    async fn load_state(&self, Parameters(a): Parameters<LoadStateArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::load_state_with_digest(&mut *l, &a.path, a.expected_sha256.as_deref()) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "Freeze at the next supported execution boundary.")]
    async fn pause(&self, Parameters(a): Parameters<CpuArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::pause(&mut *l, a.cpu.as_deref()) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Advance by an exact number of advertised frame, instruction, or input-poll boundaries and return frozen. A configured pausing debugger stop preempts the advance and returns status=interrupted with its stop evidence. Read allowed units and bounds from the live contract."
    )]
    async fn step(
        &self,
        Parameters(a): Parameters<StepArgs>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        temporal::execute(self.link.clone(), temporal::Operation::Step(a), context).await
    }

    #[tool(description = "Resume normal execution from a frozen state.")]
    async fn resume(&self, Parameters(a): Parameters<CpuArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::resume(&mut *l, a.cpu.as_deref()) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Reset the game while preserving loaded ROM bytes. Adapters that recreate the control connection during reset return only after the new connection is ready and verified."
    )]
    async fn reset(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::reset(&mut *l) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn power_cycle(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::power_cycle(&mut *l) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn save_battery(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::save_battery(&mut *l) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "Install one advertised breakpoint kind.")]
    async fn set_breakpoint(&self, Parameters(a): Parameters<BreakpointArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::set_breakpoint(
            &mut *l,
            &a.kind,
            &a.memory_type,
            a.start.get(),
            a.end.get(),
            a.pause_on_hit,
            a.auto_savestate,
            a.pc_min.map(Num::get),
            a.pc_max.map(Num::get),
            a.value.map(Num::get),
            a.value_mask.map(Num::get),
            a.value_len.map(Num::get),
            &a.snapshot,
        ) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "Decode instructions from an advertised address domain.")]
    async fn disassemble(&self, Parameters(a): Parameters<DisassembleArgs>) -> CallToolResult {
        let export = match a.output_path.as_deref() {
            Some(path) => match self.admit_export_file(path) {
                Ok(slot) => Some(slot),
                Err(error) => return error,
            },
            None => None,
        };
        let mut l = self.link();
        match tools::disassemble(
            &mut *l,
            a.address.get(),
            a.count,
            a.cpu.as_deref(),
            a.mode.as_deref(),
        ) {
            Ok(ToolOutput::Json(v)) => match export.as_ref() {
                Some(slot) => match emucap::offload::offload_result_to_slot(&v, slot) {
                    Ok(s) => tool_output_result(ToolOutput::Json(s)),
                    Err(e) => link_error_result(LinkError::Protocol(e)),
                },
                None => tool_output_result(ToolOutput::Json(v)),
            },
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn watch_register(&self, Parameters(a): Parameters<WatchRegisterArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::watch_register(
            &mut *l,
            &a.register,
            a.min.get(),
            a.max.get(),
            a.pause_on_hit,
            a.max_instructions,
        ) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "Remove one breakpoint by ID.")]
    async fn clear_breakpoint(&self, Parameters(a): Parameters<ClearBpArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::clear_breakpoint(&mut *l, a.id) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "List active breakpoints.")]
    async fn list_breakpoints(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::list_breakpoints(&mut *l) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "Remove every active breakpoint during cleanup.")]
    async fn clear_all_breakpoints(&self, Parameters(_): Parameters<EmptyArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::clear_all_breakpoints(&mut *l) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "Drain queued debugger events once.")]
    async fn poll_events(&self, Parameters(a): Parameters<PollEventsArgs>) -> CallToolResult {
        let export = match a.output_path.as_deref() {
            Some(path) => match self.admit_export_file(path) {
                Ok(slot) => Some(slot),
                Err(error) => return error,
            },
            None => None,
        };
        let mut l = self.link();
        match tools::poll_events(&mut *l) {
            Ok(ToolOutput::Json(v)) => match export.as_ref() {
                Some(slot) => match emucap::offload::offload_result_to_slot(&v, slot) {
                    Ok(s) => tool_output_result(ToolOutput::Json(s)),
                    Err(e) => link_error_result(LinkError::Protocol(e)),
                },
                None => tool_output_result(ToolOutput::Json(v)),
            },
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn set_trace(&self, Parameters(a): Parameters<SetTraceArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::set_trace(&mut *l, a.enabled) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn get_trace(&self, Parameters(a): Parameters<GetTraceArgs>) -> CallToolResult {
        let export = match a.output_path.as_deref() {
            Some(path) => match self.admit_export_file(path) {
                Ok(slot) => Some(slot),
                Err(error) => return error,
            },
            None => None,
        };
        let mut l = self.link();
        match tools::get_trace(&mut *l, a.count) {
            Ok(ToolOutput::Json(v)) => match export.as_ref() {
                Some(slot) => match emucap::offload::offload_result_to_slot(&v, slot) {
                    Ok(s) => tool_output_result(ToolOutput::Json(s)),
                    Err(e) => link_error_result(LinkError::Protocol(e)),
                },
                None => tool_output_result(ToolOutput::Json(v)),
            },
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(description = "Read the current call chain at its advertised authority level.")]
    async fn call_stack(&self, Parameters(a): Parameters<CallStackArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::call_stack(&mut *l, a.cpu.as_deref()) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn break_on_reset(&self, Parameters(a): Parameters<BreakOnResetArgs>) -> CallToolResult {
        let mut l = self.link();
        match tools::break_on_reset(&mut *l, a.enabled) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    async fn dump_memory(&self, Parameters(a): Parameters<PathArgs>) -> CallToolResult {
        let export = match self.admit_export_directory_leaf(&a.path) {
            Ok(slot) => slot,
            Err(error) => return error,
        };
        let mut l = self.link();
        match tools::dump_memory(&mut *l, &export.path().display().to_string()) {
            Ok(o) => tool_output_result(o),
            Err(e) => link_error_result(e),
        }
    }

    #[tool(
        description = "Open debugger operations, including persistent input, touch, and running-time pulses. Ordinary button/key input uses tap. Call operation=describe first; execution stays in this Control session and requires the returned capability revision."
    )]
    async fn debug(
        &self,
        Parameters(a): Parameters<RoutedOperationArgs>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        debug_surface::execute(self, a, context).await
    }

    #[tool(
        description = "Lazy entrypoint for optional live regression and reproducibility analysis. Call operation=describe first, then call this same tool with the selected operation and its returned argument schema. Execution stays in the current Control session."
    )]
    async fn analysis(&self, Parameters(a): Parameters<AnalysisArgs>) -> CallToolResult {
        match a.operation {
            AnalysisOperation::Describe => {
                if a.arguments
                    .as_ref()
                    .is_some_and(|arguments| !arguments.is_empty())
                {
                    return invalid_request_result("operation=describe does not accept arguments");
                }
                tool_output_result(ToolOutput::Json(analysis_surface::describe()))
            }
            AnalysisOperation::RegressionRun => {
                match analysis_surface::parse_arguments("regression_run", a.arguments) {
                    Ok(arguments) => self.regression_run_impl(arguments),
                    Err(error) => invalid_request_result(error),
                }
            }
            AnalysisOperation::VerifyDeterminism => {
                match analysis_surface::parse_arguments("verify_determinism", a.arguments) {
                    Ok(arguments) => self.verify_determinism_impl(arguments),
                    Err(error) => invalid_request_result(error),
                }
            }
        }
    }

    fn regression_run_impl(&self, a: RegressionRunArgs) -> CallToolResult {
        regression_tools::regression_run(self, a)
    }

    fn verify_determinism_impl(&self, a: VerifyDeterminismArgs) -> CallToolResult {
        regression_tools::verify_determinism(self, a)
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    #[cfg(windows)]
    windows::isolate_stdio()?;
    let memory_import_root = emucap::mcp_files::memory_import_root_from_env()?;
    let export_root = emucap::mcp_files::mcp_export_root_from_env()?;
    let link = server_handler::open_link()?;
    let server = Emucap::with_file_roots(link, memory_import_root, export_root);
    let transport = server
        .connection
        .transport(emucap::mcp_stdio::bounded_stdio());
    let service = server.serve(transport).await?;
    service.waiting().await?;
    Ok(())
}
