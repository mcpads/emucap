use crate::bundle::dc_aica::fixed_clock_build;
use crate::content_identity::hash_regular_file;
use crate::live::dispatch_recording::{profiles_capability, Profile};
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};

const LOCK: &str = include_str!("../../../adapters/flycast/upstream.lock");
pub(super) fn stage(
    source: &Path,
    executable: &Path,
    original: &Path,
    home: &Path,
    fixed_rtc: bool,
    elf_entry: bool,
) -> io::Result<Option<(PathBuf, Value)>> {
    let unsupported = !original
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| {
            ["elf", "cdi", "chd"]
                .iter()
                .any(|ext| s.eq_ignore_ascii_case(ext))
        });
    if unsupported {
        return Ok(None);
    }
    let sidecar = super::super::native_build_metadata_path(source, "emucap-flycast-build.json");
    let raw = match crate::path_safety::read_bounded_regular_file_no_follow(&sidecar, 4096) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let build: Value = serde_json::from_slice(&raw)?;
    let lock = |key: &str| {
        LOCK.lines()
            .find_map(|l| l.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
    };
    let patchset = build["patchset_sha256"].as_str();
    let supports_elf = patchset.is_some_and(fixed_clock_build)
        || (patchset.is_some()
            && [
                lock("FLYCAST_RECORDING_ELF_PATCHSET_SHA256"),
                lock("FLYCAST_RECORDING_AICA_DIAG_PATCHSET_SHA256"),
                lock("FLYCAST_RECORDING_AICA_WINDOW_PATCHSET_SHA256"),
                lock("FLYCAST_RECORDING_AICA_DMA_PATCHSET_SHA256"),
            ]
            .contains(&patchset));
    let supports_maple = supports_elf
        || (patchset.is_some() && patchset == lock("FLYCAST_RECORDING_MAPLE_PATCHSET_SHA256"));
    let supported_patchset = supports_maple
        || (patchset.is_some()
            && [
                lock("FLYCAST_RECORDING_LEGACY_PATCHSET_SHA256"),
                lock("FLYCAST_RECORDING_SAVED_PATCHSET_SHA256"),
            ]
            .contains(&patchset));
    if build["upstream"] != "flycast"
        || build["commit"].as_str() != lock("FLYCAST_COMMIT")
        || !supported_patchset
        || build["binary_sha256"] != hash_regular_file(executable, u64::MAX)?.1
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Flycast recording build identity mismatch",
        ));
    }
    if elf_entry && !supports_elf {
        return Err(io::Error::other(
            "Flycast host lacks the native ELF entry fence",
        ));
    }
    let maple = fixed_rtc && supports_maple;
    if fixed_rtc && !maple && patchset != lock("FLYCAST_RECORDING_SAVED_PATCHSET_SHA256") {
        return Err(io::Error::other(
            "Flycast host lacks the fixed boot RTC and marked restore",
        ));
    }
    let dir = home.join("recording-media");
    std::fs::create_dir(&dir)?;
    let path = dir.join(
        original
            .file_name()
            .ok_or_else(|| io::Error::other("missing media name"))?,
    );
    crate::path_safety::atomic_copy_file(&std::fs::canonicalize(original)?, &path)?;
    let (sha1, sha256, bytes) = hash_regular_file(&path, u64::MAX)?;
    let entry_opcode = if elf_entry {
        Some(crate::bundle::dc_elf_fetch::launch_opcode(&path).map_err(io::Error::other)?)
    } else {
        None
    };
    let cpu = Profile {
        opcode: "dreamcast_sh4_instruction",
        fence: "dreamcast_sh4_instruction_fence",
        clock: "flycast.sh4_interpreter",
        page: 1,
        rows: 2_000_008,
    };
    let mut views = vec![cpu];
    if fixed_rtc {
        views.push(Profile {
            fence: "dreamcast_sh4_save_fence",
            ..cpu
        });
    }
    if elf_entry {
        views.push(Profile {
            fence: crate::bundle::dc_maple::ELF_FENCE,
            ..cpu
        });
    }
    if maple {
        views.push(Profile {
            opcode: crate::bundle::dc_maple::PUBLICATION,
            fence: crate::bundle::dc_maple::FENCE,
            clock: crate::bundle::dc_maple::CLOCK,
            ..cpu
        });
    }
    let mut cap = profiles_capability(&views, 2_000_008, 3 * 1024 * 1024 * 1024, 120_000)
        .map_err(io::Error::other)?;
    if fixed_rtc {
        cap.origins.push(
            crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment,
        );
        if elf_entry {
            cap.origins.push(crate::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction);
        }
        if maple {
            use crate::live::recording_capability::RecordingCapabilityOrigin as Origin;
            cap.poll_replay =
                Some(crate::bundle::recording_manifest::PollReplayFormat::DreamcastMapleV1);
            cap.poll_replay_origins =
                vec![Origin::ExternalSaveAlignment, Origin::NextFrameBoundary];
        }
        cap.revision = cap.computed_revision().map_err(io::Error::other)?;
        cap.validate(
            &crate::event_contracts::EventContractRegistry::builtin().map_err(io::Error::other)?,
        )
        .map_err(io::Error::other)?;
    }
    let contract = json!({"elf_entry":elf_entry,"entry_opcode":entry_opcode,"execution_profile":fixed_rtc.then(super::instruction_recording_profile),"path":path,"host_build":build,"capability":cap,"content":{"sha1":sha1,"sha256":sha256,"bytes":bytes}});
    Ok(Some((path, contract)))
}

pub(super) fn supports_aica(identity: &Value) -> bool {
    identity["host_build"]["patchset_sha256"]
        .as_str()
        .is_some_and(fixed_clock_build)
        || [
            "FLYCAST_RECORDING_AICA_DMA_PATCHSET_SHA256=",
            "FLYCAST_RECORDING_AICA_WINDOW_PATCHSET_SHA256=",
            "FLYCAST_RECORDING_AICA_DIAG_PATCHSET_SHA256=",
        ]
        .iter()
        .any(|key| {
            LOCK.lines()
                .find_map(|line| line.strip_prefix(key))
                .is_some_and(|pin| identity["host_build"]["patchset_sha256"] == pin)
        })
}

pub(super) fn select_aica(identity: &mut Value, fixed: bool) -> io::Result<()> {
    if !supports_aica(identity) {
        return Err(io::Error::other(
            "verified Flycast AICA interpreter required",
        ));
    }
    let previous = LOCK
        .lines()
        .find_map(|line| line.strip_prefix("FLYCAST_RECORDING_AICA_WINDOW_PATCHSET_SHA256="));
    let pin = identity["host_build"]["patchset_sha256"].as_str();
    let dma = LOCK
        .lines()
        .find_map(|line| line.strip_prefix("FLYCAST_RECORDING_AICA_DMA_PATCHSET_SHA256="));
    let supports_fixed = pin.is_some_and(fixed_clock_build);
    if fixed && !supports_fixed {
        return Err(io::Error::other(
            "Flycast host lacks verified fixed AICA clock and neutral topology",
        ));
    }
    if supports_fixed || pin == previous || pin == dma {
        use crate::bundle::dc_aica::{CLOCK, FENCE, ROW, UPLOAD, UPLOAD_FENCE};
        let profile = Profile {
            opcode: ROW,
            fence: FENCE,
            clock: CLOCK,
            page: 1,
            rows: 2_000_008,
        };
        let mut profiles = vec![
            profile,
            Profile {
                opcode: UPLOAD,
                fence: UPLOAD_FENCE,
                ..profile
            },
        ];
        if supports_fixed || pin == dma {
            profiles.push(Profile {
                opcode: crate::bundle::dc_aica_dma::ROW,
                fence: crate::bundle::dc_aica_dma::FENCE,
                ..profile
            });
        }
        let mut cap = profiles_capability(&profiles, 2_000_008, 3 * 1024 * 1024 * 1024, 120_000)
            .map_err(io::Error::other)?;
        cap.default_event_classes = ["frame_boundary", ROW, FENCE, "frame_completed"]
            .map(str::to_owned)
            .to_vec();
        if fixed {
            use crate::live::recording_capability::{
                RecordingCapabilityOrigin, RecordingRepeatabilityCapability,
            };
            let profile = super::aica_repeatable_profile();
            cap.repeatability = Some(RecordingRepeatabilityCapability {
                profile: profile.id.clone(),
                conditions_sha256: profile.conditions_sha256.clone(),
                origins: vec![RecordingCapabilityOrigin::NextFrameBoundary],
                requires_input_movie: false,
            });
            identity["execution_profile"] = json!(profile);
        }
        cap.revision = cap.computed_revision().map_err(io::Error::other)?;
        cap.validate(
            &crate::event_contracts::EventContractRegistry::builtin().map_err(io::Error::other)?,
        )
        .map_err(io::Error::other)?;
        identity["capability"] = json!(cap);
        identity["aica_archive"] = json!(true);
    }
    Ok(())
}
