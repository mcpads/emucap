#[path = "debug_input.rs"]
pub(crate) mod input;

use std::sync::Arc;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::{RequestContext, RoleServer};
use serde_json::{Map, Value};

use emucap::live::tools::ToolOutput;

use crate::args::{
    BreakOnResetArgs, EmptyArgs, ExecutionSpeedArgs, FindPatternArgs, GetTraceArgs, PathArgs,
    ProbeArgs, RecordWindowArgs, ResolveTileArgs, RoutedOperationArgs, SetLayerEnableArgs,
    SetTraceArgs, WatchRegisterArgs,
};
use crate::{analysis_surface, invalid_request_result, recording, tool_output_result, Emucap};

pub(crate) fn open_recording_import(
    root: Option<&emucap::mcp_files::MemoryImportRoot>,
    path: &std::path::Path,
) -> Result<std::fs::File, CallToolResult> {
    let root = root.ok_or_else(|| {
        invalid_request_result(format!(
            "recording file import is disabled; set {} to an existing directory and restart the MCP server",
            emucap::mcp_files::EMUCAP_MEMORY_IMPORT_ROOT
        ))
    })?;
    root.open_file(path)
        .map_err(|error| invalid_request_result(format!("recording input file rejected: {error}")))
}

const OPERATIONS: &[&str] = &[
    "execution_speed",
    "calibrate_saved_dispatch",
    "gb_wram_writer",
    "gba_ewram_writer",
    "nes_wram_writer",
    "nds_main_ram_writer",
    "aica_trace",
    "set_input",
    "read_irq_transitions",
    "read_input_polls",
    "queue_input_poll_replay",
    "hold_touch",
    "release_touch",
    "pulse_touch_while_running",
    "pulse_while_running",
    "hold_until",
    "dismiss_failure",
    "find_pattern",
    "dump_memory",
    "probe",
    "power_cycle",
    "save_battery",
    "get_video_state",
    "resolve_tile",
    "set_layer_enable",
    "record_window",
    "observe_breakpoint",
    "record_audio",
    "watch_register",
    "set_trace",
    "get_trace",
    "break_on_reset",
];

#[cfg(test)]
pub(crate) fn operation_ids() -> &'static [&'static str] {
    OPERATIONS
}

pub(crate) fn supports(operation: &str) -> bool {
    OPERATIONS.contains(&operation)
}

pub(crate) fn advertised(status: &Value, operation: &str) -> bool {
    status.pointer("/contracts/state").and_then(Value::as_str) == Some("validated")
        && status
            .get("methods")
            .and_then(Value::as_array)
            .is_some_and(|methods| methods.iter().any(|method| method == operation))
}

fn add<T: schemars::JsonSchema>(
    operations: &mut Map<String, Value>,
    status: &Value,
    id: &str,
    description: &str,
) {
    if advertised(status, id) {
        operations.insert(
            id.into(),
            serde_json::json!({
                "description": description,
                "arguments_schema": schemars::schema_for!(T),
            }),
        );
    }
}

pub(crate) fn describe(status: &Value) -> Value {
    let mut operations = Map::new();
    add::<emucap::live::tools::BreakpointObservationRequest>(
        &mut operations, status, "observe_breakpoint",
        "From a frozen state collect 1..64 hits on one nonpausing CPU exec/read/write breakpoint. Stop at the last hit, another stop or max_frames. Selected events return here only. Other events stay in poll_events. Limit snapshots to 256 slices and 65536 bytes across all hits.",
    );
    add::<emucap::live::audio::RecordAudioRequest>(&mut operations, status, "record_audio",
        "Capture native SNES DSP audio from the current frozen boundary for a bounded frame interval. Writes WAV and a manifest to a fresh directory under output_root, then returns frozen. Check status and sink_outcome for interruptions; sample timing is independent of host playback and pacing.");
    add::<emucap::nds_bridge::irq::ReadIrqTransitions>(&mut operations, status, "read_irq_transitions",
        "Read accepted hardware IRQs and executed IRQ returns from the parked CPU (DS ARM9/ARM7 or GBA ARM7TDMI). Pass next_cursor to continue in the same launch and clock epoch. first_retained counts evicted transitions.");
    add::<SelectedRamWriterArgs>(&mut operations,status,"nes_wram_writer",
        "Trace one physical internal RAM byte on an NROM cartridge through all CPU aliases. Advance the frozen guest between start and finish. Each actual opcode fetch names its last observed committed write when available.");
    add::<SelectedRamWriterArgs>(&mut operations,status,"gba_ewram_writer",
        "Observe one aligned 4-byte GBA EWRAM word through any mirror. Start at a frozen boundary, advance and finish. Executed ARM and Thumb instructions refer to serviced pipeline bytes and their last observed CPU or DMA writers.");
    add::<SelectedRamWriterArgs>(&mut operations,status,"nds_main_ram_writer",
        "Observe one aligned 4-byte DS main RAM word through any mirror. Start at a frozen boundary, advance and finish. Executed ARM9 and ARM7 instructions refer to their serviced code read and the last observed CPU or DMA writer of each byte.");
    add::<GbWramWriterArgs>(&mut operations,status,"gb_wram_writer",
        "At a frozen GB/GBC boundary, start an interval of up to 16000 bus events. Advance the guest and lookup one WRAM execution address. Actual opcode fetches name the last in-interval physical-byte commit and its observed CPU dispatch. A fresh interval after load has no inherited writer history.");
    add::<AicaTraceArgs>(&mut operations,status,"aica_trace",
        "Observe the AICA ARM7 interpreter in a frozen Dreamcast session. Start with a row capacity, advance the guest, finish and read complete pages by opening epoch and ordinal. Ticks count modeled ARM decoder work; condition-failed opcodes are included.");
    input::describe(status, &mut operations);
    add::<ExecutionSpeedArgs>(&mut operations, status, "execution_speed",
        "Query host pacing with {}. Set limited with an advertised percent (100=normal, 50=half, 200=double), or unlimited with mode only. Check the returned effective policy and execution state. Rates and limits are in status.execution_speed_capability.");
    add::<EmptyArgs>(
        &mut operations,
        status,
        "dismiss_failure",
        "Dismiss preserved failure evidence only after it has been inspected.",
    );
    add::<FindPatternArgs>(
        &mut operations,
        status,
        "find_pattern",
        "Search an advertised memory region without transferring it in full.",
    );
    add::<PathArgs>(
        &mut operations,
        status,
        "dump_memory",
        "Write the backend's standard memory dump set to a new local directory.",
    );
    add::<ProbeArgs>(
        &mut operations,
        status,
        "probe",
        "Atomically restore, advance, and read one memory value; return frozen.",
    );
    add::<EmptyArgs>(
        &mut operations,
        status,
        "save_battery",
        "Have the frozen runtime write the cartridge battery file as a power-off does. Returns the file path, byte length and SHA-256 of what was written; the guest stays frozen.",
    );
    add::<EmptyArgs>(
        &mut operations,
        status,
        "power_cycle",
        "Invoke the runtime's native full-reload boundary and return only after the same launch generation and content selection reconnect. This does not prove that battery data reached storage.",
    );
    add::<EmptyArgs>(
        &mut operations,
        status,
        "get_video_state",
        "Read device-specific decoded video state.",
    );
    add::<ResolveTileArgs>(
        &mut operations,
        status,
        "resolve_tile",
        "Resolve an advertised video coordinate to backing character data.",
    );
    add::<SetLayerEnableArgs>(
        &mut operations,
        status,
        "set_layer_enable",
        "Read or change the persistent video-layer mask.",
    );
    let calibration = if status.get("system").and_then(Value::as_str) == Some("pcfx") {
        "Seal a PC-FX optical save after the first consumed V810 opcode has been observed. In the original launch save and step, then seal to a new source file. In an independent launch load that file, step until get_state reports restored_first_dispatch, then seal again to a new calibrated file. Inspect it with inspect-pcfx-save before recording in a fresh launch."
    } else {
        "Restore a pending marker in a separate managed launch and run to the next video boundary. Write the observed first CPU dispatch to a new recording-origin file. The session stays frozen at the advanced boundary."
    };
    add::<crate::args::CalibrateSavedDispatchArgs>(
        &mut operations,
        status,
        "calibrate_saved_dispatch",
        calibration,
    );
    add::<RecordWindowArgs>(
        &mut operations,
        status,
        "record_window",
        "Capture a bounded guest-time window and return frozen. Use advertised events, limits and callback scopes; omitted options keep producer defaults. input_path and save_start.path require authorized files below EMUCAP_MEMORY_IMPORT_ROOT. For state_load, first save_state(preserve_for_recording=true), then pass its frame-boundary snapshot_id and the required dense movie; this operation owns restoration. For external_save_alignment, give save_start with path, sha256, bytes, alignment_frames and the declared instruction boundary. SNES requires one neutral native PPU frame and explicit input. NES NROM/UxROM uses zero alignment frames and separate dispatch and serviced PRG read clocks. Request nes_rp2a03_dispatch and nes_save_instruction_fence with a movie, or add nes_controller_latch_with_cpu and nes_controller_latch_fence for the advertised direct port-zero poll replay. GB/GBC and GBA accept their advertised restored CPU profiles with a movie or declared poll replay. For repeatable Game Gear and Master System cartridge launches, supply alignment.saved_z80 from inspect-sms-save (omit mapper), zero alignment frames, and sms_save_instruction_fence. Use the advertised mode-specific port-read and context classes for per-read replay. On NDS, supply saved_scheduler and the separately observed first_dispatch with zero alignment frames. Add nds_key_read_with_cpu and nds_key_read_fence to the joint scheduler profile for a declared keypad replay. For openMSX raw-cartridge Z80 sessions, add msx_psg_read and msx_psg_read_fence to the frame and Z80 classes. The optional msx_psg_poll_replay_v1 plan selects connector 0 or 1 and supplies six active-low pins per guest read. On managed Neo Geo, use inspect-neogeo-save on a marked state, select neogeo_m68k_instruction, neogeo_m68k_save_fence and both frame classes with zero alignment frames. If advertised, add neogeo_controller_read and neogeo_controller_read_fence for guest port reads. neogeo_controller_poll_replay_v1 accepts selectors 0=P1, 1=P2, 2=SYSTEM with active-low controller bits in the upper byte. On a repeatable headless PSP, pass the inspect-psp-save result as save_start and select psp_allegrex_instruction, psp_allegrex_save_fence and both frame classes. Add psp_controller_event and psp_controller_fence to capture publications and copies with optional psp_controller_replay_v1 digital input at VBlank or timer samples. N64 accepts the first R4300 dispatch after restore or one rendered-task frame later. Its joint Joybus profile records port-zero responses and accepts an advertised poll_replay plan. Mega Drive requires mednafen_md_repeatable, a marked frame save, zero alignment frames, a dense input movie, md_cpu_instruction and md_save_instruction_fence. For the advertised PC Engine HuCard saved origin, use a marked frame save, zero alignment frames, the HuC6280 dispatch with MPRs, pce_save_instruction_fence, and direct port-zero poll classes. On Neo Geo Pocket, use inspect-ngp-save to inspect the parked boundary and get_state.restored_first_dispatch to obtain the actual TLCS alignment. Select ngp_save_instruction_fence, ngp_cpu_instruction, both ngp_input_shadow classes and both frame classes with a dense movie. For a CPU-phase save, the first row declares the previously sampled pad. On a standard WonderSwan cartridge use zero alignment frames, wswan_cartridge_instruction, wswan_save_instruction_fence and the keypad latch and fence classes. Supply the observed V30MZ alignment. Use wswan_cartridge_instruction_fence in subsequent frame windows. On supported hosts get_state.restored_first_dispatch exposes the observed boundary. Joint SNES CPU/latch recording also accepts its advertised poll replay format. Interpret evidence within the selected scope: integrity=complete supports complete-window claims, other integrity states support partial evidence.",
    );
    add::<WatchRegisterArgs>(
        &mut operations,
        status,
        "watch_register",
        "Arm a bounded persistent register-range watch.",
    );
    add::<SetTraceArgs>(
        &mut operations,
        status,
        "set_trace",
        "Enable or disable the backend's persistent execution trace.",
    );
    add::<GetTraceArgs>(
        &mut operations,
        status,
        "get_trace",
        "Read a bounded recent execution trace.",
    );
    add::<BreakOnResetArgs>(
        &mut operations,
        status,
        "break_on_reset",
        "Arm or disarm persistent reset-handler observation.",
    );

    let available = status.pointer("/contracts/state").and_then(Value::as_str) == Some("validated");
    let next_action = if available {
        serde_json::json!({
            "tool": "debug",
            "arguments": {
                "operation": "Select one key from operations.",
                "known_capability_revision": "Reuse capability_revision from this response.",
                "arguments": "Use the selected arguments_schema exactly."
            }
        })
    } else {
        serde_json::json!({
            "tool": "status",
            "arguments": {},
            "reason": "No validated live capability snapshot is cached."
        })
    };

    serde_json::json!({
        "surface": "debug",
        "available": available,
        "capability_revision": status.get("capability_revision"),
        "input_buttons": status.get("input_buttons"),
        "input_axes": status.get("input_axes"),
        "input_poll_capability": status.get("input_poll_capability"),
        "operations": operations,
        "next_action": next_action
    })
}

pub(crate) async fn execute(
    server: &Emucap,
    arguments: RoutedOperationArgs,
    context: RequestContext<RoleServer>,
) -> CallToolResult {
    if arguments.operation == "describe" {
        if arguments
            .arguments
            .as_ref()
            .is_some_and(|values| !values.is_empty())
            || arguments.known_capability_revision.is_some()
        {
            return invalid_request_result(
                "debug operation=describe accepts no arguments or capability revision",
            );
        }
        return match server.surface_description_status() {
            Ok(status) => tool_output_result(ToolOutput::Json(describe(&status))),
            Err(error) => error,
        };
    }

    if matches!(
        arguments.operation.as_str(),
        "execution_speed"
            | "calibrate_saved_dispatch"
            | "aica_trace"
            | "gb_wram_writer"
            | "gba_ewram_writer"
            | "nes_wram_writer"
            | "nds_main_ram_writer"
    ) {
        return execute_locked(server, arguments);
    }

    let status = match server.current_surface_status() {
        Ok(status) => status,
        Err(error) => return error,
    };
    if let Err(error) = server.validate_routed_operation(
        &status,
        "debug",
        &arguments.operation,
        arguments.known_capability_revision.as_deref(),
        supports(&arguments.operation),
        advertised(&status, &arguments.operation),
    ) {
        return error;
    }
    let operation = arguments.operation;
    match operation.as_str() {
        "read_irq_transitions" => {
            let args = match analysis_surface::parse_arguments::<
                emucap::nds_bridge::irq::ReadIrqTransitions,
            >(&operation, arguments.arguments)
            {
                Ok(args) => args,
                Err(error) => return invalid_request_result(error),
            };
            let mut link = match server.link.try_lock() {
                Ok(link) => link,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    return crate::link_error_result(emucap::live::link::LinkError::Busy)
                }
            };
            match link.call(&operation, serde_json::json!(args)) {
                Ok(value) => tool_output_result(ToolOutput::Json(value)),
                Err(error) => crate::link_error_result(error),
            }
        }
        "read_input_polls"
        | "queue_input_poll_replay"
        | "set_input"
        | "hold_touch"
        | "release_touch"
        | "pulse_touch_while_running"
        | "pulse_while_running"
        | "hold_until" => input::execute(server, &status, &operation, arguments.arguments).await,
        "dismiss_failure" => {
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => server.dismiss_failure(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            }
        }
        "find_pattern" => {
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => server.find_pattern(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            }
        }
        "dump_memory" => match analysis_surface::parse_arguments(&operation, arguments.arguments) {
            Ok(values) => server.dump_memory(Parameters(values)).await,
            Err(error) => invalid_request_result(error),
        },
        "probe" => match analysis_surface::parse_arguments(&operation, arguments.arguments) {
            Ok(values) => server.probe(Parameters(values)).await,
            Err(error) => invalid_request_result(error),
        },
        "save_battery" => {
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => server.save_battery(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            }
        }
        "power_cycle" => match analysis_surface::parse_arguments(&operation, arguments.arguments) {
            Ok(values) => server.power_cycle(Parameters(values)).await,
            Err(error) => invalid_request_result(error),
        },
        "get_video_state" => {
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => server.get_video_state(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            }
        }
        "resolve_tile" => {
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => server.resolve_tile(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            }
        }
        "set_layer_enable" => {
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => server.set_layer_enable(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            }
        }
        "observe_breakpoint" => {
            if status["state"] != "frozen" {
                return invalid_request_result("observe_breakpoint requires a frozen runtime");
            }
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => {
                    crate::temporal::execute(
                        Arc::clone(&server.link),
                        crate::temporal::Operation::ObserveBreakpoint(values),
                        context,
                    )
                    .await
                }
                Err(error) => invalid_request_result(error),
            }
        }
        "record_audio" => {
            match analysis_surface::parse_arguments::<emucap::live::audio::RecordAudioRequest>(
                &operation,
                arguments.arguments,
            ) {
                Ok(mut values) => {
                    let output = match server.authorize_export_directory(&values.output_root) {
                        Ok(output) => output,
                        Err(error) => return error,
                    };
                    values.output_root = output.path().to_owned();
                    crate::temporal::execute(
                        Arc::clone(&server.link),
                        crate::temporal::Operation::RecordAudio(values, output),
                        context,
                    )
                    .await
                }
                Err(error) => invalid_request_result(error),
            }
        }
        "record_window" => match analysis_surface::parse_arguments::<RecordWindowArgs>(
            &operation,
            arguments.arguments,
        ) {
            Ok(values) => {
                let output = match server
                    .authorize_export_directory(std::path::Path::new(&values.output_root))
                {
                    Ok(output) => output,
                    Err(error) => return error,
                };
                let input_file = match values.input_path.as_deref() {
                    Some(path) => match open_recording_import(
                        server.memory_import_root.as_ref(),
                        std::path::Path::new(path),
                    ) {
                        Ok(file) => Some(file),
                        Err(error) => return error,
                    },
                    None => None,
                };
                let save_start_file = match values.save_start.as_ref() {
                    Some(start) => {
                        match open_recording_import(server.memory_import_root.as_ref(), &start.path)
                        {
                            Ok(file) => Some(file),
                            Err(error) => return error,
                        }
                    }
                    None => None,
                };
                recording::run_record_window(
                    Arc::clone(&server.link),
                    values,
                    input_file,
                    save_start_file,
                    output,
                    context,
                )
                .await
            }
            Err(error) => invalid_request_result(error),
        },
        "watch_register" => {
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => server.watch_register(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            }
        }
        "set_trace" => match analysis_surface::parse_arguments(&operation, arguments.arguments) {
            Ok(values) => server.set_trace(Parameters(values)).await,
            Err(error) => invalid_request_result(error),
        },
        "get_trace" => match analysis_surface::parse_arguments(&operation, arguments.arguments) {
            Ok(values) => server.get_trace(Parameters(values)).await,
            Err(error) => invalid_request_result(error),
        },
        "break_on_reset" => {
            match analysis_surface::parse_arguments(&operation, arguments.arguments) {
                Ok(values) => server.break_on_reset(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            }
        }
        _ => invalid_request_result(format!(
            "unknown debug operation: {operation}; call operation=describe"
        )),
    }
}

// Admission, capability validation and mutation share one nonblocking lease acquisition.
pub(crate) fn execute_locked(server: &Emucap, arguments: RoutedOperationArgs) -> CallToolResult {
    let operation = arguments.operation.as_str();
    let mut link = match server.link.try_lock() {
        Ok(link) => link,
        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return emucap::mcp_result::error_result(
            "busy", "active_operation: finish or cancel the active Control operation before changing emulator state"),
    };
    let status = match server.surface_status_with_link(&mut *link) {
        Ok(status) => status,
        Err(error) => return error,
    };
    if let Err(error) = server.validate_routed_operation(
        &status,
        "debug",
        operation,
        arguments.known_capability_revision.as_deref(),
        true,
        advertised(&status, operation),
    ) {
        return error;
    }
    if matches!(
        operation,
        "gba_ewram_writer" | "nes_wram_writer" | "nds_main_ram_writer"
    ) {
        let args = match analysis_surface::parse_arguments::<SelectedRamWriterArgs>(
            operation,
            arguments.arguments,
        ) {
            Ok(args) => args,
            Err(error) => return invalid_request_result(error),
        };
        return match link.call(operation, serde_json::json!(args)) {
            Ok(value) => tool_output_result(ToolOutput::Json(value)),
            Err(error) => crate::link_error_result(error),
        };
    }
    if operation == "gb_wram_writer" {
        let args = match analysis_surface::parse_arguments::<GbWramWriterArgs>(
            operation,
            arguments.arguments,
        ) {
            Ok(args) => args,
            Err(error) => return invalid_request_result(error),
        };
        return match link.call(operation, serde_json::json!(args)) {
            Ok(value) => tool_output_result(ToolOutput::Json(value)),
            Err(error) => crate::link_error_result(error),
        };
    }
    if operation == "aica_trace" {
        let args = match analysis_surface::parse_arguments::<AicaTraceArgs>(
            operation,
            arguments.arguments,
        ) {
            Ok(args) => args,
            Err(error) => return invalid_request_result(error),
        };
        return match link.call(operation, serde_json::json!(args)) {
            Ok(value) => tool_output_result(ToolOutput::Json(value)),
            Err(error) => crate::link_error_result(error),
        };
    }
    if operation == "calibrate_saved_dispatch" {
        let mut args = match analysis_surface::parse_arguments::<
            crate::args::CalibrateSavedDispatchArgs,
        >(operation, arguments.arguments)
        {
            Ok(args) => args,
            Err(error) => return invalid_request_result(error),
        };
        if !std::path::Path::new(&args.path).is_absolute()
            || !std::path::Path::new(&args.output_path).is_absolute()
            || args.path == args.output_path
        {
            return invalid_request_result(
                "calibration requires distinct absolute input and output paths",
            );
        }
        let export = match server.admit_export_file(&args.output_path) {
            Ok(slot) => slot,
            Err(error) => return error,
        };
        args.output_path = match crate::state_snapshot::marked_output_path(
            &export,
            link.capabilities().identity.adapter.as_deref(),
        ) {
            Ok(path) => path,
            Err(error) => return crate::link_error_result(error),
        };
        return match link.call(operation, serde_json::json!(args)) {
            Ok(value) => tool_output_result(ToolOutput::Json(value)),
            Err(error) => crate::link_error_result(error),
        };
    }
    match analysis_surface::parse_arguments(operation, arguments.arguments) {
        Ok(values) => crate::observation_speed::execution_speed_locked(&mut *link, values),
        Err(error) => invalid_request_result(error),
    }
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AicaTraceArgs {
    Position,
    Start {
        capacity: u32,
    },
    Finish,
    Read {
        epoch: u64,
        first_ordinal: u64,
        offset: u32,
        count: u32,
    },
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum GbWramWriterArgs {
    Start { capacity: u32 },
    Lookup { address: u16 },
    Cancel,
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum SelectedRamWriterArgs {
    Start { address: u32, capacity: u32 },
    Finish,
    Cancel,
}
