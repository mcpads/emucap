use super::plan::*;
use super::*;
use crate::args::LaunchExecutionProfileArgs;

#[path = "transition_rejection.rs"]
mod transition_rejection;
use transition_rejection::transition_rejection;

/// Actually launch an emulator (the `launch` tool): ensure the listener, capture this session's port +
/// token, pick the adapter from the system/extension, and dispatch to that adapter's Rust orchestrator.
/// Returns a JSON outcome. A system without a Rust orchestrator yet points back at launch_plan, so no
/// existing flow breaks. The per-adapter spawn logic lives in emucap::launch::<adapter>, not here.
#[cfg(test)]
pub(crate) fn make_launch(
    link: &mut (dyn EmulatorLink + Send),
    a: &LaunchArgs,
) -> serde_json::Value {
    make_launch_with_import_root(link, a, None)
}

pub(crate) fn make_launch_with_import_root(
    link: &mut (dyn EmulatorLink + Send),
    a: &LaunchArgs,
    import_root: Option<&emucap::mcp_files::MemoryImportRoot>,
) -> serde_json::Value {
    let control = match observe_control_state(link) {
        Ok(observation) => observation,
        Err(e) => return serde_json::json!({ "launched": false, "error": e.to_string() }),
    };
    let status = control.status;
    let intent = if a.replace {
        TransitionIntent::Replace
    } else {
        TransitionIntent::Launch
    };
    let initial_admission = admit_generation_transition(&control.runtime, intent);
    if let TransitionAdmission::Rejected(reason) = initial_admission {
        return transition_rejection(reason, status, None);
    }
    let Some(port) = link.endpoint_port() else {
        return transition_rejection(EntryReason::ListenerUnavailable, status, None);
    };
    let token = link.session_token().map(str::to_string);
    let store = match RuntimeStore::discover() {
        Ok(store) => store,
        Err(error) => return serde_json::json!({"launched": false, "error": error.to_string()}),
    };
    let previous = match store.read_current(port) {
        Ok(value) => value,
        Err(e) => {
            return serde_json::json!({
                "launched": false,
                "reason": "runtime current capsule is unreadable; refusing to guess ownership",
                "error": e.to_string(),
                "listening_port": port,
            })
        }
    };

    if !Path::new(&a.content_path).exists() {
        return serde_json::json!({
            "launched": false,
            "reason": "content_path does not exist",
            "content_path": &a.content_path,
            "next_action": "Verify content_path, then call launch_plan(content_path, system) again.",
        });
    }
    let inference = infer_system(Some(&a.content_path), a.system.as_deref());
    let Some(system) = inference.get("system").and_then(|v| v.as_str()) else {
        return serde_json::json!({
            "launched": false,
            "reason": "The system is ambiguous for this media; specify system and call again.",
            "inference": inference,
        });
    };
    if a.pc98_backend.is_some() && system != "pc98" {
        return serde_json::json!({
            "launched": false,
            "reason": "pc98_backend is supported only for PC-98",
            "system": system,
        });
    }
    let (adapter, module) = adapter_for_system_and_pc98_backend(system, a.pc98_backend);
    if a.xbox_snapshot_hdd.is_some()
        && (adapter != "xemu"
            || a.execution_profile != Some(LaunchExecutionProfileArgs::InstructionRecording))
    {
        return serde_json::json!({"launched":false, "reason":"xbox_snapshot_hdd requires the Xbox instruction_recording profile"});
    }
    if adapter == "pcsx2" {
        if let Err(error) = pcsx2_launch::check_boot_media(Path::new(&a.content_path)) {
            return serde_json::json!({"launched": false, "reason": error.to_string(), "adapter": adapter});
        }
    }
    if adapter == "np2kai" && (a.display == Some(true) || a.content_path2.is_some()) {
        return serde_json::json!({
            "launched": false,
            "reason": "the NP2kai backend currently supports headless single-HDI launch only",
            "system": system,
            "adapter": adapter,
        });
    }
    if a.sound == Some(true) && !adapter_supports_sound(adapter) {
        return serde_json::json!({
            "launched": false,
            "reason": "sound:true is not supported by the selected adapter",
            "system": system,
            "adapter": adapter,
        });
    }
    if a.execution_profile == Some(LaunchExecutionProfileArgs::NdsFixedRtc)
        && (adapter != "desmume_nds" || a.display == Some(true) || !a.start_frozen)
    {
        return serde_json::json!({"launched":false,"reason":"nds_fixed_rtc requires a hidden NDS launch with start_frozen=true"});
    }
    if a.pc98_sound_board.is_some() && adapter != "mame_pc98" {
        return serde_json::json!({
            "launched": false,
            "reason": "pc98_sound_board is supported only by the PC-98 MAME backend",
            "system": system,
            "adapter": adapter,
        });
    }
    if matches!(
        a.execution_profile,
        Some(
            LaunchExecutionProfileArgs::RspLle
                | LaunchExecutionProfileArgs::RspLleRepeatable
                | LaunchExecutionProfileArgs::RspLleViRepeatable
                | LaunchExecutionProfileArgs::RspLleViJointRepeatable
        )
    ) && (adapter != "mupen64plus" || a.display == Some(true))
    {
        return serde_json::json!({"launched":false,"reason":"rsp_lle requires a hidden Nintendo 64 launch"});
    }
    if matches!(
        a.execution_profile,
        Some(
            LaunchExecutionProfileArgs::Pcsx2IopInterpreter
                | LaunchExecutionProfileArgs::Pcsx2Vu0Micro
                | LaunchExecutionProfileArgs::Pcsx2Vu1Micro
        )
    ) && (adapter != "pcsx2" || a.display == Some(true) || a.start_frozen)
    {
        return serde_json::json!({"launched":false,"reason":"the secondary interpreter profile requires a hidden PS2 launch with ordinary startup"});
    }
    if matches!(
        a.execution_profile,
        Some(
            LaunchExecutionProfileArgs::FlycastAicaInterpreter
                | LaunchExecutionProfileArgs::FlycastAicaRepeatable
        )
    ) && (adapter != "flycast" || a.display == Some(true) || a.start_frozen)
    {
        return serde_json::json!({"launched":false,"reason":"flycast_aica_interpreter requires a hidden Dreamcast launch with ordinary startup"});
    }
    let ps2_bios = a.execution_profile == Some(LaunchExecutionProfileArgs::Pcsx2BiosReset);
    if ps2_bios && (adapter != "pcsx2" || a.display == Some(true) || !a.start_frozen) {
        return serde_json::json!({"launched":false,"reason":"pcsx2_bios_reset requires a hidden PS2 launch with start_frozen=true"});
    }
    let ps2_entry = a.execution_profile == Some(LaunchExecutionProfileArgs::Pcsx2ElfEntry);
    if ps2_entry
        && (adapter != "pcsx2"
            || a.display == Some(true)
            || !a.start_frozen
            || !std::path::Path::new(&a.content_path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("elf")))
    {
        return serde_json::json!({"launched": false, "reason": "pcsx2_elf_entry requires a hidden standalone PS2 ELF and start_frozen=true"});
    }
    let repeatable = a.execution_profile == Some(LaunchExecutionProfileArgs::Repeatable);
    if a.execution_profile == Some(LaunchExecutionProfileArgs::InstructionRecording)
        && (a.display == Some(true)
            || !(adapter == "flycast"
                || adapter == "dolphin"
                || matches!(adapter, "mame_neogeo" | "mupen64plus") && a.start_frozen
                || adapter == "xemu" && cfg!(target_os = "macos") && a.start_frozen))
    {
        return serde_json::json!({
            "launched": false,
            "reason": "execution_profile=instruction_recording requires a hidden Dreamcast, headless GameCube/Wii, or a hidden Xbox (macOS), N64 or Neo Geo launch with start_frozen=true",
            "system": system,
            "adapter": adapter,
        });
    }
    if a.battery_path.is_some() && !super::battery::supported(adapter, system) {
        return serde_json::json!({
            "launched": false,
            "reason": "battery_path is not supported by the selected adapter and system",
            "system": system,
            "adapter": adapter,
        });
    }
    // Acquire byte-oriented caller input before a lease, process, or runtime generation changes.
    // The retained import-root handle fixes both the selected member and the bytes used below.
    let battery = match super::battery::declared(a, import_root) {
        Ok(battery) => battery,
        Err(error) => {
            return serde_json::json!({
                "launched": false,
                "reason": "battery_path import was rejected",
                "error": error.to_string(),
            })
        }
    };
    if a.start_frozen
        && adapter != "mesen2"
        && adapter != "mednafen"
        && adapter != "np2kai"
        && !ps2_bios
        && !ps2_entry
        && !(adapter == "mupen64plus" && !a.display.unwrap_or(false))
        && adapter != "desmume_nds"
        && adapter != "xemu"
        && !(matches!(adapter, "dolphin" | "flycast" | "mame_neogeo")
            && a.execution_profile == Some(LaunchExecutionProfileArgs::InstructionRecording))
        && !(adapter == "ppsspp" && !a.display.unwrap_or(false))
    {
        return serde_json::json!({
            "launched": false,
            "reason": "start_frozen is not supported by the selected adapter",
            "system": system,
            "adapter": adapter,
        });
    }
    if repeatable
        && !matches!(system, "nes" | "snes" | "gb" | "gbc" | "gamegear" | "md")
        && adapter != "np2kai"
        && !(adapter == "ppsspp" && !a.display.unwrap_or(false))
    {
        return serde_json::json!({
            "launched": false,
            "reason": "execution_profile=repeatable requires NES, SNES, GB/GBC, Game Gear/Master System, Mega Drive, headless PSP, or PC-98 with the NP2kai backend",
            "system": system,
            "adapter": adapter,
        });
    }
    if let Some(root) = find_repo_root() {
        let adapter_binary =
            adapter_binary_precondition_for(adapter, &root, a.display.unwrap_or(false));
        if !adapter_binary["available"].as_bool().unwrap_or(false) {
            return missing_adapter_binary_response(adapter, system, port, &root, adapter_binary);
        }
        if adapter == "mame_pc98" {
            let bridge = mame_bridge_precondition(&root);
            if !bridge["available"].as_bool().unwrap_or(false) {
                return missing_mame_bridge_response(system, port, &root, adapter_binary, bridge);
            }
        } else if adapter == "mame_neogeo" {
            let bridge = neogeo_bridge_precondition(&root);
            if !bridge["available"].as_bool().unwrap_or(false) {
                return serde_json::json!({
                    "launched": false,
                    "reason": "mame_neogeo bridge is unavailable",
                    "system": system,
                    "adapter": adapter,
                    "preconditions": {
                        "adapter_binary": adapter_binary,
                        "bridge": bridge,
                    },
                    "next_action": "build emucap-mame-neogeo-bridge and retry launch_plan",
                });
            }
        }
    }
    // Bind the approved loader-declared graph before any existing generation is signalled or a new
    // emulator starts. A layout ID or descriptor-only hash cannot detect rebuilt media.
    let content_identity = match super::media::approved_content_identity(a, adapter) {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    if initial_admission == TransitionAdmission::AcquireLease {
        let Some(current) = previous.as_ref() else {
            return transition_rejection(EntryReason::ProcessIdentityUnknown, status, None);
        };
        let lease = match link.acquire_control_lease(&current.launch_id) {
            Ok(lease) => lease,
            Err(error) => {
                return serde_json::json!({
                    "launched": false,
                    "reason": "failed to acquire the runtime generation lease",
                    "error": error.to_string(),
                })
            }
        };
        if lease.state != LeaseState::Held {
            let reason = if lease.state == LeaseState::Occupied {
                EntryReason::LeaseOccupied
            } else {
                EntryReason::LeaseUnknown
            };
            return transition_rejection(reason, status, Some(current));
        }
    }

    if let Some(current) = previous.as_ref() {
        if let Some(rejection) =
            super::recording::reconcile_previous_capture(link, &store, port, current)
        {
            return rejection;
        }
    }

    let refreshed = match store.read_current(port) {
        Ok(current) => current,
        Err(error) => {
            return serde_json::json!({
                "launched": false,
                "reason": "runtime current capsule became unreadable before generation transition",
                "error": error.to_string(),
            })
        }
    };
    let expected_launch_id = previous.as_ref().map(|current| current.launch_id.as_str());
    let refreshed_launch_id = refreshed.as_ref().map(|current| current.launch_id.as_str());
    if expected_launch_id != refreshed_launch_id {
        return serde_json::json!({
            "launched": false,
            "reason": "runtime current generation changed before launch transition; no process was signalled",
            "expected_launch_id": expected_launch_id,
            "current_launch_id": refreshed_launch_id,
        });
    }
    let adapter_connected = status
        .get("connected")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let refreshed_observation = observe_runtime(link, ListenerState::Bound, adapter_connected);
    if let TransitionAdmission::Rejected(reason) =
        admit_generation_transition(&refreshed_observation, intent)
    {
        return transition_rejection(reason, status, refreshed.as_ref());
    }
    if refreshed.is_some()
        && admit_generation_transition(&refreshed_observation, intent)
            == TransitionAdmission::AcquireLease
    {
        return transition_rejection(EntryReason::LeaseUnknown, status, refreshed.as_ref());
    }

    let prepared = match store.prepare(port) {
        Ok(prepared) => prepared,
        Err(e) => {
            return serde_json::json!({
                "launched": false,
                "reason": "failed to prepare runtime launch generation",
                "error": e.to_string(),
            })
        }
    };
    let bound_content =
        match super::media::bind_approved_content(a, adapter, content_identity.as_ref(), &prepared)
        {
            Ok(bound) => bound,
            Err(response) => return response,
        };
    let effective_args = &bound_content.args;

    let before_signal = match store.read_current(port) {
        Ok(current) => current,
        Err(error) => {
            let _ = prepared.abort();
            return serde_json::json!({
                "launched": false,
                "reason": "runtime current capsule became unreadable immediately before process transition",
                "error": error.to_string(),
            });
        }
    };
    let before_signal_launch_id = before_signal
        .as_ref()
        .map(|current| current.launch_id.as_str());
    if expected_launch_id != before_signal_launch_id {
        let _ = prepared.abort();
        return serde_json::json!({
            "launched": false,
            "reason": "runtime current generation changed immediately before process transition; no process was signalled",
            "expected_launch_id": expected_launch_id,
            "current_launch_id": before_signal_launch_id,
        });
    }

    // Verify the selected broker before a replacement could signal an
    // existing host. Shared relays have no port and direct links stage below.
    let broker_binding = match link.stage_broker_launch(prepared.launch_id()) {
        Ok(binding) => binding,
        Err(error) => {
            let _ = prepared.abort();
            return serde_json::json!({
                "launched": false,
                "reason": "dedicated broker launch rejected before process transition",
                "error": error.to_string(),
            });
        }
    };
    let mut abort_transition = || {
        if broker_binding.is_some() {
            link.finish_broker_launch(false);
        }
        let _ = prepared.abort();
    };
    if let Some(current) = before_signal.as_ref() {
        match (current.process_state(), current.bridge_process_state()) {
            (ProcessState::Unknown, _) => {
                let response = transition_rejection(
                    EntryReason::ProcessIdentityUnknown,
                    status,
                    Some(current),
                );
                abort_transition();
                return response;
            }
            (_, Some(ProcessState::Unknown)) => {
                let response =
                    transition_rejection(EntryReason::BridgeIdentityUnknown, status, Some(current));
                abort_transition();
                return response;
            }
            (ProcessState::Alive, _) => {
                if let Err(error) = current.terminate_owned_processes() {
                    abort_transition();
                    return serde_json::json!({
                        "launched": false,
                        "reason": "verified current generation could not be terminated for replacement",
                        "error": error.to_string(),
                        "runtime_instance": current.public_value(),
                    });
                }
            }
            (ProcessState::Exited, Some(ProcessState::Alive)) => {
                if let Err(error) = current.terminate_owned_processes() {
                    abort_transition();
                    return serde_json::json!({
                        "launched": false,
                        "reason": "the emulator exited but its verified bridge could not be cleaned up",
                        "error": error.to_string(),
                        "runtime_instance": current.public_value(),
                    });
                }
            }
            (ProcessState::Exited, Some(ProcessState::Exited) | None) => {}
        }
    }

    let direct_reclaim = if broker_binding.is_some() {
        None
    } else {
        match link.stage_reclaim_token(prepared.reclaim_token()) {
            Ok(true) => Some(prepared.reclaim_token()),
            Ok(false) if token.is_none() => None,
            Ok(false) => {
                let _ = prepared.abort();
                return serde_json::json!({
                    "launched": false,
                    "reason": "direct link cannot install a launch-generation reclaim capability",
                });
            }
            Err(e) => {
                let _ = prepared.abort();
                return serde_json::json!({
                    "launched": false,
                    "reason": "failed to install launch reclaim capability",
                    "error": e.to_string(),
                });
            }
        }
    };

    let failure_path = prepared.adapter_failure_path();
    let runtime = RuntimeEnv {
        launch_id: prepared.launch_id(),
        adapter_failure_path: &failure_path,
    };
    let front_boundary = if direct_reclaim.is_some() {
        emucap::live::producer_auth::Boundary::Direct
    } else {
        emucap::live::producer_auth::Boundary::BrokerProducer
    };
    let Some(front_root) = direct_reclaim.or(token.as_deref()) else {
        link.finish_broker_launch(false);
        let _ = prepared.abort();
        return serde_json::json!({
            "launched": false,
            "reason": "managed launch requires a private producer authentication root",
        });
    };
    let front_key = match emucap::live::producer_auth::derive_front_key(
        front_root,
        front_boundary,
        port,
        prepared.launch_id(),
    ) {
        Ok(key) => key,
        Err(error) => {
            let cleanup = abort_staged_reclaim(link, direct_reclaim);
            let _ = prepared.abort();
            let mut failure = serde_json::json!({
                "launched": false,
                "reason": "failed to derive the launch-bound producer authentication key",
                "error": error.to_string(),
            });
            record_token_cleanup_error(&mut failure, cleanup);
            return failure;
        }
    };
    let producer_key = Some(front_key.as_str());
    let (mut outcome, exits) = emucap::launch::startup::observe(|| match adapter {
        "mesen2" => launch_mesen(
            port,
            producer_key,
            runtime,
            system,
            effective_args,
            &battery,
        ),
        "mednafen" => launch_mednafen(
            port,
            producer_key,
            runtime,
            module,
            effective_args,
            content_identity.as_ref(),
            &battery,
        ),
        "flycast" => launch_flycast(port, producer_key, runtime, effective_args),
        "mame_pc98" => launch_mame(port, producer_key, runtime, effective_args),
        "np2kai" => launch_np2kai(port, producer_key, runtime, effective_args),
        "mame_neogeo" => super::mame_neogeo::launch_mame_neogeo(
            port,
            producer_key,
            runtime,
            system,
            effective_args,
        ),
        "mupen64plus" => launch_mupen64plus(port, producer_key, runtime, effective_args),
        "openmsx" => {
            super::openmsx::launch_openmsx(port, producer_key, runtime, system, effective_args)
        }
        "desmume_nds" => launch_desmume_nds(port, producer_key, runtime, effective_args),
        "ppsspp" => super::ppsspp::launch_ppsspp(port, producer_key, runtime, effective_args),
        "pcsx2" => super::pcsx2::launch_pcsx2(
            port,
            producer_key,
            runtime,
            effective_args,
            content_identity.as_ref(),
        ),
        "dolphin" => launch_dolphin(port, producer_key, runtime, system, effective_args),
        "xemu" => super::xemu::launch_xemu(port, producer_key, runtime, effective_args),
        _ => serde_json::json!({
            "launched": false,
            "reason": format!("system {system} is not supported by the Rust launcher"),
        }),
    });
    super::media::annotate_bound_content(&mut outcome, &bound_content);
    if !outcome
        .get("launched")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        record_token_cleanup_error(&mut outcome, abort_staged_reclaim(link, direct_reclaim));
        let _ = prepared.abort();
        return outcome;
    }

    let bridge_pid = outcome
        .get("bridge_pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok());
    let Some(emulator_pid) = outcome
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
    else {
        if let Some(bridge_pid) = bridge_pid {
            let _ = emucap::launch::terminate_detached(bridge_pid);
        }
        let token_cleanup_error = abort_staged_reclaim(link, direct_reclaim);
        let _ = prepared.abort();
        let mut failure = serde_json::json!({
            "launched": false,
            "reason": "launcher returned success without an emulator PID",
            "launcher_outcome": outcome,
        });
        record_token_cleanup_error(&mut failure, token_cleanup_error);
        return failure;
    };
    let backend_endpoint = backend_endpoint_from_launch(&outcome);
    // 즉시 exec 실패·동적 로더 오류가 이전 current를 덮지 않게 짧은 process-readiness 창을 둔다.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let runtime_content = outcome
        .get("runtime_content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&a.content_path)
        .to_owned();
    let mut manifest = prepared.manifest(ManifestSpec {
        adapter: adapter.into(),
        system: system.into(),
        content: runtime_content,
        emulator_pid,
        bridge_pid,
        backend_endpoint,
        build: Some(BUILD_HASH.to_string()),
    });
    manifest.execution_profile = outcome
        .get("execution_profile")
        .and_then(|value| serde_json::from_value(value.clone()).ok());
    manifest.content_identity = content_identity;
    manifest.initial_file_identity = outcome
        .get("initial_file_identity")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    manifest.battery_input = outcome
        .get("battery_input")
        .and_then(|value| serde_json::from_value(value.clone()).ok());
    manifest.broker_binding = broker_binding;
    manifest.start_frozen = a.start_frozen || repeatable;
    let emulator_state = manifest.process_state();
    let bridge_state = manifest.bridge_process_state();
    if emulator_state != ProcessState::Alive
        || bridge_state.is_some_and(|state| state != ProcessState::Alive)
    {
        exits.annotate(&mut outcome, emulator_pid, bridge_pid);
        if let Some(bridge_pid) = bridge_pid {
            let _ = emucap::launch::terminate_detached(bridge_pid);
        }
        let _ = emucap::launch::terminate_detached(emulator_pid);
        let log_tail = super::log_tail::read(&outcome);
        let token_cleanup_error = abort_staged_reclaim(link, direct_reclaim);
        let _ = prepared.abort();
        let mut failure = serde_json::json!({
            "launched": false,
            "reason": "a launch process was not verifiably alive before the runtime generation became current",
            "log_tail": log_tail,
            "emulator_process_state": emulator_state,
            "bridge_process_state": bridge_state,
            "launcher_outcome": outcome,
        });
        record_token_cleanup_error(&mut failure, token_cleanup_error);
        return failure;
    }
    let ready_status = match wait_for_adapter_ready(
        link,
        adapter_ready_timeout(adapter),
        || {
            let emulator_state = manifest.process_state();
            let bridge_state = manifest.bridge_process_state();
            if emulator_state != ProcessState::Alive
                || bridge_state.is_some_and(|state| state != ProcessState::Alive)
            {
                Err(format!(
                    "launch process exited before adapter hello: emulator={emulator_state:?}, bridge={bridge_state:?}"
                ))
            } else {
                Ok(())
            }
        },
        |status| {
            if adapter == "dolphin" {
                dolphin_launch::audio_output_ready(status, a.sound.unwrap_or(false))
            } else if adapter == "mesen2" {
                mesen_display_ready(status, a.display)
            } else {
                Ok(true)
            }
        },
    ) {
        Ok(status) => status,
        Err(error) => {
            exits.annotate(&mut outcome, emulator_pid, bridge_pid);
            let _ = manifest.terminate_owned_processes();
            let log_tail = super::log_tail::read(&outcome);
            let token_cleanup_error = abort_staged_reclaim(link, direct_reclaim);
            let _ = prepared.abort();
            let mut failure = serde_json::json!({
                "launched": false,
                "reason": "adapter did not become ready",
                "error": error,
                "log_tail": log_tail,
                "launcher_outcome": outcome,
            });
            record_token_cleanup_error(&mut failure, token_cleanup_error);
            return failure;
        }
    };
    if manifest.broker_binding.is_some()
        && link.capabilities().identity.launch_id.as_deref() != Some(prepared.launch_id())
    {
        let _ = manifest.terminate_owned_processes();
        link.finish_broker_launch(false);
        let _ = prepared.abort();
        return serde_json::json!({"launched":false, "reason":"broker attached a different generation"});
    }
    if let Some(reason) = controlled_launch_contract_error(
        a.start_frozen || repeatable,
        repeatable,
        &ready_status,
        manifest.execution_profile.as_ref(),
        link.capabilities(),
    ) {
        let _ = manifest.terminate_owned_processes();
        let token_cleanup_error = abort_staged_reclaim(link, direct_reclaim);
        let _ = prepared.abort();
        let mut failure = serde_json::json!({
            "launched": false,
            "reason": reason,
            "ready_status": ready_status,
            "launcher_outcome": outcome,
        });
        record_token_cleanup_error(&mut failure, token_cleanup_error);
        return failure;
    }
    if let Some(reclaim_token) = direct_reclaim {
        match link.commit_staged_reclaim_token(reclaim_token) {
            Ok(true) => {}
            Ok(false) => {
                let _ = manifest.terminate_owned_processes();
                let token_cleanup_error = abort_staged_reclaim(link, direct_reclaim);
                let _ = prepared.abort();
                let mut failure = serde_json::json!({
                    "launched": false,
                    "reason": "direct link could not commit the ready launch token",
                });
                record_token_cleanup_error(&mut failure, token_cleanup_error);
                return failure;
            }
            Err(error) => {
                let _ = manifest.terminate_owned_processes();
                let token_cleanup_error = abort_staged_reclaim(link, direct_reclaim);
                let _ = prepared.abort();
                let mut failure = serde_json::json!({
                    "launched": false,
                    "reason": "failed to commit the ready launch token",
                    "error": error.to_string(),
                });
                record_token_cleanup_error(&mut failure, token_cleanup_error);
                return failure;
            }
        }
    }
    if let Err(e) = prepared.commit(&manifest) {
        let _ = manifest.terminate_owned_processes();
        if manifest.broker_binding.is_some() {
            link.finish_broker_launch(false);
        }
        let token_cleanup_error = token
            .as_deref()
            .filter(|_| direct_reclaim.is_some())
            .and_then(|old| link.replace_reclaim_token(old).err())
            .map(|error| error.to_string());
        let _ = prepared.abort();
        let mut failure = serde_json::json!({
            "launched": false,
            "reason": "failed to publish runtime current generation",
            "error": e.to_string(),
        });
        record_token_cleanup_error(&mut failure, token_cleanup_error);
        return failure;
    }
    if manifest.broker_binding.is_some() {
        link.finish_broker_launch(true);
    }
    if let Some(obj) = outcome.as_object_mut() {
        obj.insert("launch_id".into(), serde_json::json!(prepared.launch_id()));
        obj.insert("runtime_instance".into(), manifest.public_value());
        obj.insert("ready".into(), serde_json::json!(true));
        obj.insert("connected".into(), serde_json::json!(true));
        obj.insert(
            "state".into(),
            ready_status
                .get("state")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        );
        obj.insert(
            "next_action".into(),
            serde_json::json!(
                "Inspect methods, memory_types, and state with status before starting work."
            ),
        );
    }
    outcome
}

fn abort_staged_reclaim(
    link: &mut (dyn EmulatorLink + Send),
    reclaim_token: Option<&str>,
) -> Option<String> {
    if reclaim_token.is_none() {
        link.finish_broker_launch(false);
    }
    reclaim_token.and_then(|token| {
        link.abort_staged_reclaim_token(token)
            .err()
            .map(|error| error.to_string())
    })
}

fn record_token_cleanup_error(outcome: &mut serde_json::Value, error: Option<String>) {
    let Some(error) = error else {
        return;
    };
    if let Some(object) = outcome.as_object_mut() {
        object.insert("token_cleanup_error".into(), serde_json::json!(error));
        object.insert(
            "next_safe_action".into(),
            serde_json::json!(
                "Inspect the listener token state before another launch; do not edit runtime files."
            ),
        );
    }
}

pub(super) fn adapter_ready_timeout(adapter: &str) -> std::time::Duration {
    // Both Mesen hosts load the adapter after starting the core. The GUI can also
    // need a cold display wake on macOS. Keep the same bounded readiness budget
    // while checking the live process and the authenticated native mode report.
    if adapter == "mesen2" || adapter == "xemu" {
        std::time::Duration::from_secs(30)
    } else {
        std::time::Duration::from_secs(15)
    }
}

pub(super) fn wait_for_adapter_ready<F>(
    link: &mut (dyn EmulatorLink + Send),
    timeout: std::time::Duration,
    mut check_processes: F,
    validate_status: impl Fn(&serde_json::Value) -> Result<bool, String>,
) -> Result<serde_json::Value, String>
where
    F: FnMut() -> Result<(), String>,
{
    let started = std::time::Instant::now();
    loop {
        check_processes()?;
        let last_error = match link.call("status", serde_json::json!({})) {
            Ok(status)
                if status.get("connected").and_then(serde_json::Value::as_bool) == Some(true) =>
            {
                match validate_status(&status) {
                    Ok(true) => return Ok(status),
                    Ok(false) => format!("native output is transitioning: {status}"),
                    Err(error) => return Err(format!("{error}; ready_status: {status}")),
                }
            }
            Ok(status) => format!("status did not report connected=true: {status}"),
            Err(error) => error.to_string(),
        };
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            return Err(format!(
                "adapter hello/status was not ready within {} ms; last error: {last_error}",
                timeout.as_millis()
            ));
        }
        std::thread::sleep(
            std::time::Duration::from_millis(100).min(timeout.saturating_sub(elapsed)),
        );
    }
}

pub(super) fn backend_endpoint_from_launch(outcome: &serde_json::Value) -> Option<String> {
    if let Some(path) = outcome
        .get("pine_socket")
        .and_then(serde_json::Value::as_str)
    {
        return Some(path.to_string());
    }
    if let Some(slot) = outcome.get("pine_slot").and_then(serde_json::Value::as_u64) {
        return Some(format!("pine:{slot}"));
    }
    for key in ["ws_port", "gdb_port", "arm9_gdb_port"] {
        if let Some(port) = outcome.get(key).and_then(serde_json::Value::as_u64) {
            return Some(format!("127.0.0.1:{port}"));
        }
    }
    None
}

/// Nintendo 64 leg of `make_launch`: run the native adapter against the pinned debugger core.
pub(super) fn launch_mupen64plus(
    port: u16,
    token: Option<&str>,
    runtime: RuntimeEnv<'_>,
    a: &LaunchArgs,
) -> serde_json::Value {
    let Some(root) = find_repo_root() else {
        return serde_json::json!({ "launched": false, "error": "emucap repo root not found; set EMUCAP_REPO_ROOT" });
    };
    let display = a.display.unwrap_or(false);
    let Some(binary) = mupen64plus_launch::resolve_binary(&root) else {
        return serde_json::json!({
            "launched": false,
            "reason": "emucap-mupen64plus binary not found",
            "next_action": "build emucap-mupen64plus and run adapters/mupen64plus/build.sh",
        });
    };
    let plugin_root = std::env::var_os("EMUCAP_M64P_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| mupen64plus_launch::default_root(&root));
    let host_build = match mupen64plus_launch::require_compatible_root(&root, &plugin_root, display)
    {
        Ok(build) => build,
        Err(error) => {
            return serde_json::json!({
                "launched": false,
                "reason": "compatible debugger-enabled Mupen64Plus build not found",
                "error": error.to_string(),
                "next_action": "run adapters/mupen64plus/build.sh",
            })
        }
    };
    let content = Path::new(&a.content_path);
    let log = match adapter_log_path(port, runtime, "mupen64plus.log") {
        Ok(path) => path,
        Err(error) => return serde_json::json!({"launched": false, "error": error.to_string()}),
    };
    let launch = mupen64plus_launch::Launch {
        binary: &binary,
        repo_root: &root,
        root: &plugin_root,
        content,
        log_path: &log,
        port,
        name: a.name.as_deref(),
        session_token: token,
        runtime: Some(runtime),
        display,
    };
    let rsp = match a.execution_profile {
        Some(LaunchExecutionProfileArgs::InstructionRecording) => {
            Some(mupen64plus_launch::RspProfile::HleRecording)
        }
        Some(LaunchExecutionProfileArgs::RspLleViJointRepeatable) => {
            Some(mupen64plus_launch::RspProfile::ViJointRepeatable)
        }
        Some(LaunchExecutionProfileArgs::RspLleViRepeatable) => {
            Some(mupen64plus_launch::RspProfile::ViRepeatable)
        }
        Some(LaunchExecutionProfileArgs::RspLle) => Some(mupen64plus_launch::RspProfile::Lle),
        Some(LaunchExecutionProfileArgs::RspLleRepeatable) => {
            Some(mupen64plus_launch::RspProfile::Repeatable)
        }
        _ => None,
    };
    match mupen64plus_launch::launch_with_rsp_mode(&launch, a.start_frozen, rsp) {
        Ok(launched) => serde_json::json!({
            "launched": true,
            "adapter": "mupen64plus",
            "pid": launched.pid,
            "display": display,
            "port": port,
            "binary": binary.display().to_string(),
            "plugin_root": plugin_root.display().to_string(),
            "execution_profile":rsp.map(mupen64plus_launch::RspProfile::identity),
            "emucap_home": launched.runtime_home.display().to_string(),
            "host_build": host_build,
            "log": log.display().to_string(),
            "isolation": "Mupen64Plus uses an emucap-owned launch-generation configuration and does not read or change the user's emulator settings.",
            "next_action": "launch returns after the adapter connects",
        }),
        Err(error) => serde_json::json!({ "launched": false, "error": error.to_string() }),
    }
}

/// DeSmuME/NDS leg of `make_launch`: spawn headless desmume-cli (ARM9/ARM7 GDB stubs) + the NDS GDB
/// bridge; a 2-process launch like MAME PC-98. Mirrors adapters/desmume-nds/launch.sh.
pub(super) fn launch_desmume_nds(
    port: u16,
    token: Option<&str>,
    runtime: RuntimeEnv<'_>,
    a: &LaunchArgs,
) -> serde_json::Value {
    let Some(root) = find_repo_root() else {
        return serde_json::json!({ "launched": false, "error": "emucap repository root was not found; set EMUCAP_REPO_ROOT" });
    };
    let Some(binary) = desmume_nds_launch::resolve_binary(&root) else {
        return serde_json::json!({ "launched": false, "reason": "desmume-cli binary was not found; build it with adapters/desmume-nds/build.sh or set EMUCAP_DESMUME_BIN" });
    };
    let Some(bridge) = desmume_nds_launch::resolve_bridge(&root) else {
        return serde_json::json!({ "launched": false, "reason": "NDS bridge binary was not found; build emucap-desmume-nds-bridge in release mode or set EMUCAP_NDS_BRIDGE_BIN" });
    };
    let log = match adapter_log_path(port, runtime, "desmume-nds.log") {
        Ok(path) => path,
        Err(error) => return serde_json::json!({"launched": false, "error": error.to_string()}),
    };
    let display = a.display.unwrap_or(false);
    let spec = desmume_nds_launch::Launch {
        start_frozen: a.start_frozen,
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
    let fixed_rtc = a.execution_profile == Some(LaunchExecutionProfileArgs::NdsFixedRtc);
    match desmume_nds_launch::launch_with_clock(&spec, fixed_rtc) {
        Ok(launched) => serde_json::json!({
            "launched": true,
            "adapter": "desmume_nds",
            "execution_profile": fixed_rtc.then(desmume_nds_launch::fixed_rtc_profile),
            "pid": launched.desmume_pid,
            "desmume_pid": launched.desmume_pid,
            "bridge_pid": launched.bridge_pid,
            "arm9_gdb_port": launched.arm9_gdb_port,
            "arm7_gdb_port": launched.arm7_gdb_port,
            "display": display,
            "port": port,
            "binary": binary.display().to_string(),
            "bridge": bridge.display().to_string(),
            "log": log.display().to_string(),
            "note": "DeSmuME + NDS GDB bridge 2-process launch. If the bridge spawn fails after DeSmuME spawn, the Rust launcher terminates DeSmuME.",
            "next_action": "launch returns after the adapter connects",
        }),
        Err(e) => serde_json::json!({ "launched": false, "error": e.to_string() }),
    }
}

/// Flycast leg of `make_launch` (Dreamcast): resolve the built app and hand off with the isolated
/// config seeding. Mute defaults on and the GDB stub off (the exec-BP path enables it explicitly).
pub(super) fn launch_flycast(
    port: u16,
    token: Option<&str>,
    runtime: RuntimeEnv<'_>,
    a: &LaunchArgs,
) -> serde_json::Value {
    let Some(binary) = emucap::launch::flycast::resolve_binary() else {
        return serde_json::json!({ "launched": false, "reason": "Flycast binary was not found; build it with adapters/flycast/build.sh or set FLYCAST_APP to an executable or macOS Flycast.app path" });
    };
    let log = match adapter_log_path(port, runtime, "flycast.log") {
        Ok(path) => path,
        Err(error) => return serde_json::json!({"launched": false, "error": error.to_string()}),
    };
    let spec = emucap::launch::flycast::Launch {
        binary: &binary,
        content: &a.content_path,
        log_path: &log,
        port,
        name: a.name.as_deref(),
        session_token: token,
        runtime: Some(runtime),
        mute: !a.sound.unwrap_or(false),
        gdb: false,
    };
    let recording = a.execution_profile == Some(LaunchExecutionProfileArgs::InstructionRecording);
    let fixed_aica = a.execution_profile == Some(LaunchExecutionProfileArgs::FlycastAicaRepeatable);
    let aica = fixed_aica
        || a.execution_profile == Some(LaunchExecutionProfileArgs::FlycastAicaInterpreter);
    match emucap::launch::flycast::launch_interpreters(
        &spec,
        recording || fixed_aica,
        a.start_frozen,
        aica,
    ) {
        Ok(pid) => serde_json::json!({
            "launched": true,
            "adapter": "flycast",
            "execution_profile": if fixed_aica {Some(emucap::launch::flycast::aica_repeatable_profile())} else {recording.then(emucap::launch::flycast::instruction_recording_profile)},
            "sound": a.sound.unwrap_or(false),
            "pid": pid,
            "port": port,
            "binary": binary.display().to_string(),
            "log": log.display().to_string(),
            "next_action": "launch returns after the adapter connects",
        }),
        Err(e) => serde_json::json!({ "launched": false, "error": e.to_string() }),
    }
}

/// Dolphin leg of `make_launch`: select the compatible no-GUI or DolphinQt fork, copy it into the
/// generation-owned runtime, and launch with an isolated `--user` directory.
pub(super) fn launch_dolphin(
    port: u16,
    token: Option<&str>,
    runtime: RuntimeEnv<'_>,
    system: &str,
    a: &LaunchArgs,
) -> serde_json::Value {
    let Some(root) = find_repo_root() else {
        return serde_json::json!({ "launched": false, "error": "emucap repository root was not found; set EMUCAP_REPO_ROOT" });
    };
    let display = a.display.unwrap_or(false);
    let Some(binary) = dolphin_launch::resolve_binary(&root, display) else {
        return serde_json::json!({
            "launched": false,
            "kind": "dolphin-patch-required",
            "reason": if display {
                "compatible DolphinQt binary not found; run adapters/dolphin/build.sh or set EMUCAP_DOLPHIN_GUI_BIN"
            } else {
                "compatible dolphin-emu-nogui binary not found; run adapters/dolphin/build.sh or set EMUCAP_DOLPHIN_HEADLESS_BIN"
            },
        });
    };
    let host_build = match dolphin_launch::require_compatible_build(&root, &binary) {
        Ok(build) => build,
        Err(error) => {
            return serde_json::json!({
                "launched": false,
                "kind": "dolphin-patch-required",
                "error": error.to_string(),
                "next_action": if cfg!(windows) { "adapters/dolphin/build.ps1" } else { "adapters/dolphin/build.sh" },
            });
        }
    };
    let log = match adapter_log_path(port, runtime, "dolphin.log") {
        Ok(path) => path,
        Err(error) => return serde_json::json!({"launched": false, "error": error.to_string()}),
    };
    let launch = dolphin_launch::Launch {
        binary: &binary,
        content: &a.content_path,
        system,
        log_path: &log,
        port,
        name: a.name.as_deref(),
        session_token: token,
        runtime: Some(runtime),
        display,
        sound: a.sound.unwrap_or(false),
    };
    let recording = a.execution_profile == Some(LaunchExecutionProfileArgs::InstructionRecording);
    match dolphin_launch::launch_recording_at_entry(&launch, recording, a.start_frozen) {
        Ok(pid) => serde_json::json!({
            "launched": true,
            "adapter": "dolphin",
            "start_frozen":a.start_frozen,
            "execution_profile": recording.then(|| dolphin_launch::recording_profile_for_host(system, host_build.host_api)),
            "system": system,
            "pid": pid,
            "display": display,
            "sound": a.sound.unwrap_or(false),
            "port": port,
            "binary": binary.display().to_string(),
            "host_build": host_build,
            "log": log.display().to_string(),
            "emucap_home": log.parent().map(|path| path.display().to_string()),
            "isolation": "Dolphin runs from an emucap-owned portable copy with a launch-generation --user directory.",
            "next_action": "launch returns after the adapter connects",
        }),
        Err(error) => serde_json::json!({ "launched": false, "error": error.to_string() }),
    }
}

/// IdentityMismatch is a recoverable listener state, so report it without discarding diagnostics.
/// The response stays disconnected, preserves the listening port, and describes the occupant.
pub(crate) fn occupied_graceful(
    occupant: &EmulatorIdentity,
    port: Option<u16>,
    token: Option<&str>,
) -> serde_json::Value {
    // 점유자가 *이 세션 소유*(echo 토큰의 cwd_hash 일치)인데도 mismatch면, 토큰파일 유실/스윕으로
    // 서버 토큰만 새로 발급된 경우다 — foreign이 아니라 stale-own. 재연결로는 못 고치고(파일이 이미
    // 새 토큰) save_state 후 relaunch가 복구다. foreign과 다르게 안내해야 무한 재연결 루프를 막는다.
    let stale_own = occupant
        .session_token
        .as_deref()
        .map(emucap::live::tcp::session_token_is_own)
        .unwrap_or(false);
    let recovery = if stale_own {
        "The emulator on this port belongs to this session, but its token no longer matches, likely because the token file was lost or swept. Reconnection cannot repair this. Preserve state if needed, then relaunch on the same port so the new token file is adopted."
    } else {
        "An emulator from another session occupies this port; inspect occupant. A stale connection from the same session is reclaimed automatically when MCP reconnects with the same token. For an unrelated orphan, verify occupant.content and system, terminate only that PID, and retry, or launch this session on another port. Do not use a broad kill."
    };
    let mut v = serde_json::json!({
        "connected": false,
        "occupied_by_foreign": !stale_own,
        "stale_own_token": stale_own,
        "listening_port": port,
        "first_tool_if_unknown": "bootstrap",
        "occupant": {
            "system": occupant.system,
            "adapter": occupant.adapter,
            "name": occupant.name,
            "content": occupant.content,
        },
        "recovery": recovery
    });
    enrich_link_status(&mut v, port, token, None);
    v
}
