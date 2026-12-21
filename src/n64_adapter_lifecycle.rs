//! Readiness, callbacks, and owned shutdown for the N64 frontend.

use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AdapterReadiness {
    WaitingForDebugger,
    WaitingForInitialRelease,
    WaitingForFirstRenderedFrame,
    Ready,
    Terminated,
}

impl AdapterReadiness {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::WaitingForDebugger => "waiting_for_debugger",
            Self::WaitingForInitialRelease => "waiting_for_initial_release",
            Self::WaitingForFirstRenderedFrame => "waiting_for_first_rendered_frame",
            Self::Ready => "ready",
            Self::Terminated => "terminated",
        }
    }

    pub(super) fn is_ready(self) -> bool {
        self == Self::Ready
    }
}

pub(super) fn readiness_for(
    _display: bool,
    debugger_ready: bool,
    initial_released: bool,
    execution_terminal: bool,
    rendered_frame_seen: bool,
) -> AdapterReadiness {
    if execution_terminal {
        AdapterReadiness::Terminated
    } else if !debugger_ready {
        AdapterReadiness::WaitingForDebugger
    } else if !initial_released {
        AdapterReadiness::WaitingForInitialRelease
    } else if !rendered_frame_seen {
        AdapterReadiness::WaitingForFirstRenderedFrame
    } else {
        AdapterReadiness::Ready
    }
}

pub(super) fn current_readiness(display: bool) -> AdapterReadiness {
    readiness_for(
        display,
        DEBUG_READY.load(Ordering::Acquire),
        INITIAL_RELEASED.load(Ordering::Acquire),
        EXECUTION_TERMINAL.load(Ordering::Acquire),
        FRAME_SEEN.load(Ordering::Acquire),
    )
}

// Mupen64Plus 2.6.0 sends DEBUG_UI_INIT before creating the semaphore
// used by DebugStep. The first DEBUG_UI_UPDATE comes from the interpreter
// after init_debugger has returned, while execution is still paused.
pub(super) fn initial_stop_seen(initialized: bool, updates: u64) -> bool {
    initialized && updates != 0
}

impl Mupen64PlusHost {
    pub fn release_initial_pause(&self) -> N64Result<()> {
        wait_until("first debugger stop", OPERATION_DEADLINE, || {
            initial_stop_seen(
                DEBUG_READY.load(Ordering::Acquire),
                UPDATE_COUNT.load(Ordering::Acquire),
            ) && (!self.entry_requested || self.cold_entry(0).is_some())
        })?;
        if self.entry_requested {
            return Ok(());
        }
        check_core("DebugSetRunState(running)", unsafe {
            (self.api.debug_set_run_state)(M64P_DBG_RUNSTATE_RUNNING)
        })?;
        check_core("DebugStep(initial release)", unsafe {
            (self.api.debug_step)()
        })?;
        INITIAL_RELEASED.store(true, Ordering::Release);
        Ok(())
    }

    pub(super) fn readiness(&self) -> lifecycle::AdapterReadiness {
        if self.entry_requested
            && UPDATE_COUNT.load(Ordering::Acquire) != 0
            && !EXECUTION_TERMINAL.load(Ordering::Acquire)
        {
            lifecycle::AdapterReadiness::Ready
        } else {
            current_readiness(self.display)
        }
    }
    pub(super) fn describe_cold_launch(&self, value: &mut Value) {
        if self.entry_requested {
            value["host_features"] = json!(["scoped_controller_input", "controlled_start"]);
            if let Some(f) = self.cold_entry(0) {
                value["launch_start"] = json!({"controlled":true,"boundary":"pre_first_instruction",
                    "boot":"pif_hle_cartridge_ipl3_in_sp_dmem","pc":0xa4000040u32,"physical_address":0x04000040,
                    "entry_opcode":f[4],"ipl3_copy_source":self.recording_identity.as_ref().and_then(|v|v.fetch_source(0x10000040,f[4])),"ordinal":0,"epoch":f[1],"tick":f[3]});
                if self.recording_identity.as_ref().is_some_and(|identity| {
                    let components = &identity.host["runtime_components"];
                    components["randomize_pi_si_interrupt"] == false
                        && components["save_storage"] == "empty_generation"
                        && components["mempak_seed"] == 0
                        && components["plugins"]["mupen64plus-rsp-hle"].is_string()
                }) {
                    let profile = crate::launch::mupen64plus::RspProfile::HleRecording.identity();
                    value["launch_start"]["execution_profile"] = json!(profile.id);
                    value["launch_start"]["conditions_sha256"] = json!(profile.conditions_sha256);
                }
            }
        }
    }
}

impl Drop for Mupen64PlusHost {
    fn drop(&mut self) {
        frame::shutdown_frame_gate();
        if !self.started {
            for plugin in self.plugins.drain(..).rev() {
                unsafe {
                    let _ = (self.api.core_detach_plugin)(plugin.kind);
                    let _ = (plugin.shutdown)();
                    close_library(plugin.handle);
                }
            }
            unsafe {
                let _ = (self.api.core_do_command)(M64CMD_ROM_CLOSE, 0, ptr::null_mut());
                let _ = (self.api.core_shutdown)();
                close_library(self.core_handle);
            }
            return;
        }
        let _ = self.publish_controller(Default::default());
        if self.started && !EXECUTION_TERMINAL.load(Ordering::Acquire) {
            unsafe {
                let _ = (self.api.core_do_command)(M64CMD_STOP, 0, ptr::null_mut());
            }
        }
        if EXECUTION_TERMINAL.load(Ordering::Acquire) {
            for plugin in self.plugins.drain(..).rev() {
                unsafe {
                    let _ = (self.api.core_detach_plugin)(plugin.kind);
                    let _ = (plugin.shutdown)();
                    close_library(plugin.handle);
                }
            }
            unsafe {
                let _ = (self.api.core_do_command)(M64CMD_ROM_CLOSE, 0, ptr::null_mut());
                let _ = (self.api.core_shutdown)();
                close_library(self.core_handle);
            }
        }
    }
}

pub(super) fn reset_observation_state() {
    reset_frame_gate();
    poll::reset();
    DEBUG_READY.store(false, Ordering::Release);
    INITIAL_RELEASED.store(false, Ordering::Release);
    EXECUTION_TERMINAL.store(false, Ordering::Release);
    UPDATE_COUNT.store(0, Ordering::Release);
    FRAME_COUNT.store(0, Ordering::Release);
    FRAME_SEEN.store(false, Ordering::Release);
    VI_COUNT.store(0, Ordering::Release);
    LAST_PC.store(0, Ordering::Release);
    STATE_SAVE_RESULT.store(-1, Ordering::Release);
    STATE_LOAD_RESULT.store(-1, Ordering::Release);
    SCREENSHOT_RESULT.store(-1, Ordering::Release);
}

pub(super) extern "C" fn debug_log_callback(
    _context: *mut c_void,
    level: c_int,
    message: *const c_char,
) {
    if message.is_null() {
        return;
    }
    let message = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    eprintln!("[mupen64plus:{level}] {message}");
}

pub(super) extern "C" fn state_callback(_context: *mut c_void, parameter: c_int, value: c_int) {
    match parameter {
        M64CORE_STATE_LOADCOMPLETE => STATE_LOAD_RESULT.store(value, Ordering::Release),
        M64CORE_STATE_SAVECOMPLETE => STATE_SAVE_RESULT.store(value, Ordering::Release),
        M64CORE_SCREENSHOT_CAPTURED => SCREENSHOT_RESULT.store(value, Ordering::Release),
        _ => {}
    }
}

pub(super) extern "C" fn debug_init_callback() {
    DEBUG_READY.store(true, Ordering::Release);
}

pub(super) extern "C" fn debug_update_callback(pc: u32) {
    LAST_PC.store(pc, Ordering::Release);
    let update = UPDATE_COUNT.fetch_add(1, Ordering::AcqRel) + 1;
    frame::notify_debug_update(update);
}

pub(super) extern "C" fn debug_vi_callback() {
    let sequence = VI_COUNT.fetch_add(1, Ordering::AcqRel) + 1;
    frame::vi_callback(sequence);
}
