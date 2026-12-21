//! Native N64 handshake and the methods available in the selected profile.
use super::*;

impl Mupen64PlusHost {
    pub(super) fn hello(&self) -> N64Result<Value> {
        let methods = self.methods();
        let active_exceptions = self.active_exceptions();
        let mut value = json!({
            "protocol_version": PROTOCOL_VERSION,
            "system": "n64",
            "adapter": "mupen64plus-native",
            "backend": "mupen64plus-core",
            "debugger": true,
            "methods": methods,
            "memory_types": ["rdram"],
            "state_groups": ["cpu"],
            "cpu_targets": [{
                "id":"main", "aliases":["r4300", "maincpu", "mips"], "default":true,
                "disassembly_modes":["auto", "mips"]
            }],
            "region_sizes": {"rdram": RDRAM_SIZE},
            "breakpoint_kinds": debug::breakpoint_kinds(),
            "input_buttons": INPUT_BUTTONS,
            "input_axes": input::axes_capability(),
            "input_poll_capability":poll::capability(),
            "processor_clock_capability":debug::clock_capability(self.recording_identity.is_some()),
            "input_poll_count":poll::POLL_COUNT.load(Ordering::Acquire),
            "host_features": if self.launch_id.is_some() { vec!["scoped_controller_input"] } else { vec![] },
            "execution_limits": Self::execution_limits(),
            "contracts": crate::contracts::advertisement_value(&active_exceptions),
            "capability_notes": {
                "implemented_methods": methods,
                "step_units": json!(["frames", "instructions", "input_polls", "vertical_interrupts"]),
                "step_cpus": ["r4300"],
                "execution_mode": "pure_interpreter",
                "recording_boundary": if self.trace_on_vi { "vertical_interrupt" } else { "rendered_frame_callback" },
                "rsp_observation": if self.records_rsp() {
                    "dispatch_order_recording"
                } else {
                    "not_exposed"
                },
                "frame_source": "rendered_frame_callback",
                "display": self.display
            },
            "content": self.rom_path.display().to_string(),
            "build": self.build,
            "memory_batch_capability": Self::memory_batch_capability(),
            "execution_speed_capability": Self::execution_speed_capability(),
        });
        if self.recording_ready() {
            value["recording"] = json!(self.recording);
            value["host_build"] = self.recording_identity.as_ref().unwrap().host.clone();
        }
        if self.entry_requested {
            value["host_features"] = json!(["scoped_controller_input", "controlled_start"]);
        }
        let object = value.as_object_mut().expect("N64 hello object");
        if let Some(name) = &self.name {
            object.insert("name".into(), json!(name));
        }
        if let Some(launch_id) = &self.launch_id {
            object.insert("launch_id".into(), json!(launch_id));
        }
        Ok(value)
    }

    pub(super) fn execution_limits() -> Value {
        json!({
            "max_sync_advance_count": MAX_STEP_COUNT,
            "max_sync_operation_ms": crate::live::temporal::MAX_SYNC_OPERATION_TIME.as_millis() as u64,
            "frame": { "max_count": MAX_STEP_COUNT },
            "vertical_interrupts": {
                "max_count": MAX_STEP_COUNT,
                "clock": "vi_count",
                "boundary": "native_vi_callback"
            }
        })
    }

    pub(super) fn methods(&self) -> Vec<&'static str> {
        let mut result = methods_for(self.display);
        if self.rsp_profile.is_some() {
            result.retain(|m| !matches!(*m, "save_state" | "load_state"));
        } else if self.recording_identity.is_some() {
            result.push("load_state_verified");
        }
        if self.recording_ready() {
            result.push("record_window");
        }
        result
    }

    fn active_exceptions(&self) -> Vec<&'static str> {
        exceptions_for(self.display)
    }
}
