use super::add;
use crate::args::{
    HoldTouchArgs, HoldUntilArgs, InputArgs, PressArgs, PulseTouchArgs, ReleaseTouchArgs, TouchArgs,
};
use crate::{analysis_surface, invalid_request_result, Emucap};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use serde_json::{Map, Value};

pub(crate) use emucap::live::controller_input::validate_controller_axes;

use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadInputPollsArgs {
    #[serde(default)]
    after_sequence: u64,
    #[serde(default)]
    limit: Option<u64>,
}
#[derive(serde::Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueueInputPollReplayArgs {
    generation: String,
    clock_epoch: u64,
    after_sequence: u64,
    /// NES physical device generation returned by the native poll cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    topology_generation: Option<u64>,
    entries: Vec<ControllerPollSample>,
}
#[derive(serde::Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ControllerPollSample {
    selector: u16,
    /// Complete response word in the encoding advertised by input_poll_capability.
    controller_word: u32,
}

pub(super) fn describe(status: &Value, operations: &mut Map<String, Value>) {
    add::<ReadInputPollsArgs>(operations, status, "read_input_polls", "Read native controller responses after an exclusive sequence cursor. Consult input_poll_capability for the poll boundary, clock and word encoding. Check the generation, clock epoch and dropped_before_cursor before joining samples.");
    add::<QueueInputPollReplayArgs>(operations, status, "queue_input_poll_replay", "Queue ordered port 0 controller samples at the current frozen generation, clock epoch and sequence. Empty entries cancel pending input. Inspect read_input_polls for consumption or selector mismatch.");
    add::<InputArgs>(
        operations,
        status,
        "set_input",
        "Set button, key, or advertised controller-axis state across separate debugger calls. The caller owns release: empty buttons and axes release native ownership. For timed controller input, use tap.",
    );
    add::<HoldTouchArgs>(
        operations,
        status,
        "hold_touch",
        "Hold one touch-screen coordinate until release_touch or generation termination.",
    );
    add::<ReleaseTouchArgs>(
        operations,
        status,
        "release_touch",
        "Release persistent touch-screen ownership without advancing guest time.",
    );
    add::<PulseTouchArgs>(
        operations,
        status,
        "pulse_touch_while_running",
        "Hold one touch-screen coordinate for a real-time frame duration, release it, and leave guest execution running.",
    );
    add::<PressArgs>(
        operations,
        status,
        "pulse_while_running",
        "Hold buttons for a real-time frame duration, release them, and leave guest execution running.",
    );
    add::<HoldUntilArgs>(
        operations,
        status,
        "hold_until",
        "Advance while holding buttons until watched memory changes, then release and return frozen.",
    );
}

pub(crate) async fn execute(
    server: &Emucap,
    status: &Value,
    operation: &str,
    arguments: Option<Map<String, Value>>,
) -> CallToolResult {
    match operation {
        "read_input_polls" | "queue_input_poll_replay" => {
            let params = if operation == "read_input_polls" {
                analysis_surface::parse_arguments::<ReadInputPollsArgs>(operation, arguments).map(
                    |a| {
                        let mut params = serde_json::json!({"after_sequence": a.after_sequence});
                        if let Some(limit) = a.limit {
                            params["limit"] = serde_json::json!(limit);
                        }
                        params
                    },
                )
            } else {
                analysis_surface::parse_arguments::<QueueInputPollReplayArgs>(operation, arguments)
                    .map(|a| serde_json::json!(a))
            };
            let params = match params {
                Ok(params) => params,
                Err(error) => return invalid_request_result(error),
            };
            let mut link = match server.link.try_lock() {
                Ok(link) => link,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    return crate::link_error_result(emucap::live::link::LinkError::Busy)
                }
            };
            match link.call(operation, params) {
                Ok(value) => {
                    crate::tool_output_result(emucap::live::tools::ToolOutput::Json(value))
                }
                Err(error) => crate::link_error_result(error),
            }
        }
        "set_input" => match analysis_surface::parse_arguments::<InputArgs>(operation, arguments) {
            Ok(values) => match validate_controller_axes(status, values.port, &values.axes) {
                Ok(()) => server.set_input(Parameters(values)).await,
                Err(error) => invalid_request_result(error),
            },
            Err(error) => invalid_request_result(error),
        },
        "hold_touch" => {
            match analysis_surface::parse_arguments::<HoldTouchArgs>(operation, arguments) {
                Ok(values) => {
                    server
                        .touch(Parameters(TouchArgs {
                            port: values.port,
                            x: Some(values.x),
                            y: Some(values.y),
                            frames: None,
                            release: false,
                        }))
                        .await
                }
                Err(error) => invalid_request_result(error),
            }
        }
        "release_touch" => {
            match analysis_surface::parse_arguments::<ReleaseTouchArgs>(operation, arguments) {
                Ok(values) => {
                    server
                        .touch(Parameters(TouchArgs {
                            port: values.port,
                            x: None,
                            y: None,
                            frames: None,
                            release: true,
                        }))
                        .await
                }
                Err(error) => invalid_request_result(error),
            }
        }
        "pulse_touch_while_running" => {
            match analysis_surface::parse_arguments::<PulseTouchArgs>(operation, arguments) {
                Ok(values) => {
                    server
                        .touch(Parameters(TouchArgs {
                            port: values.port,
                            x: Some(values.x),
                            y: Some(values.y),
                            frames: Some(values.frames),
                            release: false,
                        }))
                        .await
                }
                Err(error) => invalid_request_result(error),
            }
        }
        "pulse_while_running" => match analysis_surface::parse_arguments(operation, arguments) {
            Ok(values) => server.pulse_while_running(Parameters(values)).await,
            Err(error) => invalid_request_result(error),
        },
        "hold_until" => match analysis_surface::parse_arguments(operation, arguments) {
            Ok(values) => server.hold_until(Parameters(values)).await,
            Err(error) => invalid_request_result(error),
        },
        _ => invalid_request_result(format!("unknown debug input operation: {operation}")),
    }
}

#[cfg(test)]
#[path = "debug_input_tests.rs"]
mod tests;
