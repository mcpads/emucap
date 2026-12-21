//! Collect a bounded prefix of hits within one owned frame advance.
use super::*;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BreakpointObservationRequest {
    /// Current status.runtime_instance.launch_id. Breakpoint IDs are local to a launch.
    pub launch_id: String,
    /// Existing CPU exec, read or write breakpoint installed with pause_on_hit=false.
    pub breakpoint_id: u64,
    /// Stop at this occurrence (1 through 64).
    #[schemars(range(min = 1, max = 64))]
    pub hits: u64,
    /// Frame budget (1 through 5000). Return partial observations on exhaustion.
    #[schemars(range(min = 1, max = 5000))]
    pub max_frames: u64,
}

fn invalid() -> LinkError {
    LinkError::Protocol("invalid breakpoint observation or stop boundary".into())
}

impl BreakpointObservationRequest {
    fn validate(&self, link: &dyn EmulatorLink) -> Result<(), LinkError> {
        validate_positive_sync_advance("observation frame", self.max_frames)?;
        if self.breakpoint_id == 0 || !(1..=64).contains(&self.hits) {
            return Err(bad_params(
                "expected a positive breakpoint_id and 1 to 64 hits",
            ));
        }
        let caps = link.capabilities();
        if self.launch_id.is_empty() || caps.identity.launch_id.as_ref() != Some(&self.launch_id) {
            return Err(bad_params(
                "breakpoint observation belongs to another launch",
            ));
        }
        if !caps.methods.iter().any(|m| m == "observe_breakpoint") {
            return Err(LinkError::Emulator {
                kind: "unsupported".into(),
                message: "breakpoint observation is unavailable".into(),
            });
        }
        Ok(())
    }

    fn check_events(&self, events: &[Value], generation: u64) -> Result<(), LinkError> {
        let mut previous = None;
        let mut bytes = 0;
        let mut slices = 0;
        for event in events {
            let sample = &event["processor_observation"];
            let clock = &sample["clock"];
            let ticks = clock["value"].as_u64().ok_or_else(invalid)?;
            let epoch = sample["clock_epoch"].as_u64().ok_or_else(invalid)?;
            let domain = clock["domain"]
                .as_str()
                .filter(|x| !x.is_empty())
                .ok_or_else(invalid)?;
            let cpu = event["cpu"]
                .as_str()
                .filter(|x| !x.is_empty())
                .ok_or_else(invalid)?;
            let kind = event["kind"].as_str().ok_or_else(invalid)?;
            if event["type"] != "breakpoint_hit"
                || event["breakpoint_id"] != self.breakpoint_id
                || !matches!(kind, "exec" | "read" | "write")
                || !event["pc"].is_u64()
                || !event["address"].is_u64()
                || !event["frame"].is_u64()
                || event["regs"]["pc"] != event["pc"]
                || sample["pc"] != event["pc"]
                || sample["cpu"] != cpu
                || sample["runtime_generation"] != self.launch_id
                || sample["debugger_generation"] != generation
                || sample["boundary"] != "cpu_callback"
                || clock["valid"] != true
                || clock["unit"] != "native_cpu_cycle"
                || previous
                    .is_some_and(|(which, t)| which != (cpu, kind, domain, epoch) || ticks < t)
            {
                return Err(invalid());
            }
            previous = Some(((cpu, kind, domain, epoch), ticks));
            if let Some(values) = event.get("snapshot") {
                for slice in values.as_array().ok_or_else(invalid)? {
                    let data = slice["hex"].as_str().ok_or_else(invalid)?;
                    slices += 1;
                    bytes += data.len() / 2;
                    if slices > 256
                        || bytes > 65536
                        || !slice["address"].is_u64()
                        || !slice["memory_type"].is_string()
                        || data.is_empty()
                        || !data.len().is_multiple_of(2)
                        || !data.bytes().all(|x| x.is_ascii_hexdigit())
                    {
                        return Err(invalid());
                    }
                }
            }
        }
        Ok(())
    }

    // ControlledTool already verified a frozen terminal and bounded frame progress.
    fn output(&self, mut reply: Value) -> Result<ToolOutput, LinkError> {
        let batch = reply["observation"].take();
        let events = batch["events"].as_array().ok_or_else(invalid)?;
        let observed = events.len() as u64;
        let complete = observed == self.hits;
        let target_stop = reply["breakpoint_id"] == self.breakpoint_id;
        if batch["breakpoint_id"] != self.breakpoint_id
            || batch["requested_hits"] != self.hits
            || !batch["other_events_dropped"].is_u64()
            || !reply["frame"].is_u64()
            || observed > self.hits
            || complete != target_stop
            || (target_stop && reply["status"] != "completed" && reply["reason"] != "breakpoint")
            || (reply["reason"] == "breakpoint" && !reply["breakpoint_id"].is_u64())
        {
            return Err(invalid());
        }
        self.check_events(events, reply["generation"].as_u64().ok_or_else(invalid)?)?;
        let reason = if complete {
            "hit_count"
        } else if reply["status"] == "completed" {
            "frame_limit"
        } else {
            reply["reason"].as_str().ok_or_else(invalid)?
        };
        Ok(ToolOutput::Json(json!({
            "status":if complete {"completed"}else{"interrupted"},
            "reason":reason, "state":"frozen", "launch_id":self.launch_id,
            "breakpoint_id":self.breakpoint_id, "stop_breakpoint_id":reply["breakpoint_id"],
            "frame":reply["frame"],"frames_advanced":reply["count"],"max_frames":self.max_frames,
            "requested_hits":self.hits, "observed_hits":observed,
            "events":events, "other_events_dropped":batch["other_events_dropped"]
        })))
    }
}

pub fn observe_breakpoint_with_cancellation(
    link: &mut dyn EmulatorLink,
    request: &BreakpointObservationRequest,
    cancellation: RequestCancellation,
    owner: &str,
) -> Result<ToolOutput, LinkError> {
    request.validate(link)?;
    let mut scope = ControlledTool::admit(link, "step", cancellation, owner)?;
    let result = scope
        .advance(
            "step",
            json!({
                "frames":request.max_frames,
                "_observe_breakpoint":{"breakpoint_id":request.breakpoint_id,"hits":request.hits}
            }),
        )
        .and_then(|reply| {
            if !scope.advance_dispatched && scope.cancellation.is_cancelled() {
                return Err(LinkError::Cancelled);
            }
            request.output(reply)
        });
    let result = if scope.advance_dispatched && !matches!(result, Err(LinkError::Cancelled)) {
        let runtime = scope.runtime.clone();
        super::super::finish_frozen(&mut scope, Some(&runtime), result)
    } else {
        result
    };
    scope.finish(result)
}

#[cfg(test)]
#[path = "observation_tests.rs"]
mod tests;
