use emucap::live::recording_capability::RecordingCapabilityOrigin;
use emucap::live::runtime::ExecutionProfileIdentity;

pub(super) fn controlled_launch_contract_error(
    controlled_start: bool,
    repeatable: bool,
    ready_status: &serde_json::Value,
    execution_profile: Option<&ExecutionProfileIdentity>,
    capabilities: &emucap::live::link::Capabilities,
) -> Option<String> {
    use emucap::launch::{desmume_nds, mupen64plus};
    let timed_entry = match execution_profile.map(|p| p.id.as_str()) {
        Some(mupen64plus::HLE_RECORDING_PROFILE) => Some((
            mupen64plus::RspProfile::HleRecording.identity(),
            "pif_hle_cartridge_ipl3_in_sp_dmem",
            "Mupen64Plus did not attest fixed PI/SI timing at HLE entry",
        )),
        Some(desmume_nds::FIXED_RTC_PROFILE) => Some((
            desmume_nds::fixed_rtc_profile(),
            "direct_cartridge",
            "DeSmuME did not attest the fixed scheduler RTC at direct entry",
        )),
        _ => None,
    };
    if let Some((expected, boot, message)) = timed_entry {
        let start = &ready_status["launch_start"];
        if !controlled_start
            || start["boot"] != boot
            || start["execution_profile"] != expected.id
            || start["conditions_sha256"] != expected.conditions_sha256
            || execution_profile != Some(&expected)
        {
            return Some(message.into());
        }
    }
    if execution_profile.is_some_and(|p| p.id == "flycast_aica_repeatable") {
        let attested = ready_status
            .pointer("/recording/execution_profile")
            .and_then(|v| serde_json::from_value::<ExecutionProfileIdentity>(v.clone()).ok());
        let cap = capabilities
            .recording
            .as_ref()
            .and_then(|c| c.repeatability.as_ref());
        if attested.as_ref() != execution_profile
            || !cap.is_some_and(|c| {
                Some(c.profile.as_str()) == execution_profile.map(|p| p.id.as_str())
                    && Some(c.conditions_sha256.as_str())
                        == execution_profile.map(|p| p.conditions_sha256.as_str())
                    && c.origins == [RecordingCapabilityOrigin::NextFrameBoundary]
                    && !c.requires_input_movie
            })
        {
            return Some(
                "Flycast did not attest the fixed AICA RTC and neutral controller conditions"
                    .into(),
            );
        }
    }
    if execution_profile.is_some_and(|p| p.id == "flycast_sh4_instruction_recording") {
        let attested = ready_status
            .pointer("/recording/execution_profile")
            .and_then(|v| serde_json::from_value::<ExecutionProfileIdentity>(v.clone()).ok());
        if attested.as_ref() != execution_profile
            || !capabilities
                .methods
                .iter()
                .any(|m| m == "save_state_marked")
        {
            return Some(
                "Flycast did not attest the selected fixed-boot-RTC interpreter profile".into(),
            );
        }
    }
    if execution_profile.is_some_and(|profile| profile.id == "dolphin_ppc_instruction_recording") {
        let ready = capabilities.recording.as_ref().is_some_and(|capability| {
            [
                "dolphin_ppc_instruction_block",
                "dolphin_ppc_instruction_fence",
            ]
            .iter()
            .all(|class| {
                capability
                    .event_classes
                    .iter()
                    .any(|item| item.id == *class)
            })
        });
        if !ready
            || !ready_status
                .get("recording")
                .is_some_and(|value| value.is_object())
        {
            return Some("Dolphin did not verify the requested native recording profile".into());
        }
    }
    if let Some(profile) =
        execution_profile.filter(|p| p.id == emucap::launch::xemu::INSTRUCTION_RECORDING_PROFILE_ID)
    {
        let actual = ready_status
            .pointer("/recording/execution_profile")
            .and_then(|v| serde_json::from_value::<ExecutionProfileIdentity>(v.clone()).ok());
        let exact_classes = capabilities.recording.as_ref().is_some_and(|cap| {
            ["xbox_x86_instruction_block", "xbox_x86_instruction_fence"]
                .iter()
                .all(|name| cap.event_classes.iter().any(|c| c.id == *name && c.exact))
        });
        if !controlled_start || actual.as_ref() != Some(profile) || !exact_classes {
            return Some(
                "Xbox did not verify the requested TCG instruction recording conditions".into(),
            );
        }
    }
    if let Some(profile) = execution_profile
        .filter(|p| matches!(p.id.as_str(), "pcsx2_elf_entry" | "pcsx2_bios_reset"))
    {
        let bios = profile.id == "pcsx2_bios_reset";
        let actual = ready_status
            .pointer("/recording/execution_profile")
            .and_then(|v| serde_json::from_value::<ExecutionProfileIdentity>(v.clone()).ok());
        let exact = capabilities.recording.as_ref().is_some_and(|cap| {
            cap.origins.contains(&if bios {
                RecordingCapabilityOrigin::ResetRelease
            } else {
                RecordingCapabilityOrigin::LaunchFirstInstruction
            }) && [
                "ps2_ee_instruction_block",
                if bios {
                    "ps2_ee_bios_reset_fence"
                } else {
                    "ps2_ee_elf_entry_fence"
                },
            ]
            .iter()
            .all(|id| cap.event_classes.iter().any(|c| c.id == *id && c.exact))
        });
        let entry = &ready_status["launch_start"];
        let word = |key: &str| entry[key].as_u64().and_then(|n| u32::try_from(n).ok());
        if !controlled_start
            || actual.as_ref() != execution_profile
            || !exact
            || entry["kind"]
                != (if bios {
                    "bios_reset_vector"
                } else {
                    "direct_elf_entry"
                })
            || (bios
                && (word("pc") != Some(0xbfc00000) || entry["ordinal"] != 0 || entry["frame"] != 0))
            || !word("pc").is_some_and(|x| x.is_multiple_of(4))
            || word("opcode").is_none()
            || !entry["epoch"].as_u64().is_some_and(|x| x > 0)
            || ["frame", "ordinal", "tick"]
                .iter()
                .any(|k| entry[*k].as_u64().is_none())
        {
            return Some(
                "PCSX2 did not attest the requested interpreter ELF entry boundary".into(),
            );
        }
    }
    if let Some(required) = execution_profile.and_then(|p| match p.id.as_str() {
        "pcsx2_iop_interpreter" => Some(["ps2_iop_instruction_block", "ps2_iop_instruction_fence"]),
        "pcsx2_vu0_micro" => Some(["ps2_vu0_micro_block", "ps2_vu0_micro_fence"]),
        "pcsx2_vu1_micro" => Some(["ps2_vu1_micro_block", "ps2_vu1_micro_fence"]),
        _ => None,
    }) {
        let profile = ready_status
            .pointer("/recording/execution_profile")
            .and_then(|v| serde_json::from_value::<ExecutionProfileIdentity>(v.clone()).ok());
        if profile.as_ref() != execution_profile
            || !capabilities.recording.as_ref().is_some_and(|cap| {
                required.iter().all(|name| {
                    cap.event_classes
                        .iter()
                        .any(|item| item.id == *name && item.exact)
                })
            })
        {
            return Some("PCSX2 did not attest its selected secondary interpreter".into());
        }
    }
    if !controlled_start {
        return None;
    }
    if ready_status
        .get("state")
        .and_then(serde_json::Value::as_str)
        != Some("frozen")
    {
        return Some("controlled launch connected without a frozen guest entry boundary".into());
    }
    let launch_start = ready_status.get("launch_start");
    if launch_start
        .and_then(|value| value.get("controlled"))
        .and_then(serde_json::Value::as_bool)
        != Some(true)
        || launch_start
            .and_then(|value| value.get("boundary"))
            .and_then(serde_json::Value::as_str)
            != Some("pre_first_instruction")
    {
        return Some("controlled launch host did not prove its guest entry boundary".into());
    }

    let required_feature = if repeatable {
        "repeatable_recording"
    } else {
        "controlled_start"
    };
    if !capabilities
        .identity
        .host_features
        .iter()
        .any(|feature| feature == required_feature)
    {
        return Some(format!("controlled launch host lacks {required_feature}"));
    }
    if !repeatable {
        return None;
    }

    let Some(expected_profile) = execution_profile else {
        return Some("repeatable launch outcome lacks the selected execution identity".into());
    };
    if expected_profile.id == emucap::launch::mesen::GB_REPEATABLE_PROFILE_ID {
        let start = &ready_status["launch_start"];
        let cpu = &ready_status["processor_observation"];
        if start["execution_profile"] != "repeatable"
            || start["conditions_sha256"] != expected_profile.conditions_sha256
            || cpu["pc"] != 0
            || cpu["instruction_ordinal"] != 1
            || cpu["clock"]["domain"] != "gb.sm83_cycle"
            || cpu["clock"]["value"] != 10
        {
            return Some(
                "Mesen did not confirm the first SM83 boot instruction and its power-on conditions"
                    .into(),
            );
        }
    }
    let (required_origin, requires_input_movie) = if matches!(
        expected_profile.id.as_str(),
        emucap::launch::mesen::GB_REPEATABLE_PROFILE_ID
            | emucap::launch::mesen::SMS_REPEATABLE_PROFILE_ID
            | emucap::launch::mesen::NES_REPEATABLE_PROFILE_ID
            | emucap::launch::np2kai::REPEATABLE_PROFILE_ID
            | emucap::launch::ppsspp::REPEATABLE_PROFILE_ID
    ) {
        (RecordingCapabilityOrigin::NextFrameBoundary, false)
    } else {
        (RecordingCapabilityOrigin::ResetRelease, true)
    };
    let live = capabilities
        .recording
        .as_ref()
        .and_then(|recording| recording.repeatability.as_ref());
    if live.is_none_or(|live| {
        live.profile.as_str() != expected_profile.id.as_str()
            || live.conditions_sha256.as_str() != expected_profile.conditions_sha256.as_str()
            || (expected_profile.id == emucap::launch::mesen::GB_REPEATABLE_PROFILE_ID
                && live.origins
                    != [
                        RecordingCapabilityOrigin::LaunchFirstInstruction,
                        RecordingCapabilityOrigin::NextFrameBoundary,
                    ])
            || (expected_profile.id == emucap::launch::mesen::SMS_REPEATABLE_PROFILE_ID
                && live.origins != [RecordingCapabilityOrigin::NextFrameBoundary])
            || (matches!(
                expected_profile.id.as_str(),
                emucap::launch::mesen::NES_REPEATABLE_PROFILE_ID
                    | emucap::launch::ppsspp::REPEATABLE_PROFILE_ID
            ) && !live
                .origins
                .contains(&RecordingCapabilityOrigin::LaunchFirstInstruction))
            || !live.origins.contains(&required_origin)
            || live.requires_input_movie != requires_input_movie
    }) {
        return Some(
            "repeatable launch host did not advertise the exact selected recording conditions"
                .into(),
        );
    }
    None
}

pub(super) fn start_frozen_contract(
    adapter: &str,
    system: &str,
    content_path: &str,
) -> serde_json::Value {
    let dolphin_entry = adapter == "dolphin"
        && emucap::launch::dolphin::supports_executable_entry(std::path::Path::new(content_path));
    let flycast_entry = adapter == "flycast"
        && std::path::Path::new(content_path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("elf"));
    let ps2_entry = adapter == "pcsx2"
        && std::path::Path::new(content_path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("elf"));
    let neogeo_entry = adapter == "mame_neogeo";
    let supported = dolphin_entry
        || flycast_entry
        || ps2_entry
        || neogeo_entry
        || matches!(
            adapter,
            "mesen2" | "mednafen" | "np2kai" | "xemu" | "ppsspp" | "desmume_nds" | "mupen64plus"
        );
    serde_json::json!({
        "supported": supported,
        "boundary": supported.then_some("pre_first_instruction"),
        "request_with": if ps2_entry { "launch(..., display:false, execution_profile:pcsx2_elf_entry, start_frozen:true)" } else if dolphin_entry || flycast_entry || neogeo_entry { "launch(..., display:false, execution_profile:instruction_recording, start_frozen:true)" } else if adapter == "mupen64plus" { "launch(..., display:false, start_frozen:true)" } else { "launch(..., start_frozen:true)" },
        "repeatable_initial_conditions": matches!(system, "nes" | "snes" | "gb" | "gbc" | "md" | "gamegear") || matches!(adapter, "np2kai" | "ppsspp")
    })
}
