//! Cold PIF-HLE cartridge entry at IPL3 in SP DMEM.
use super::{
    number, DispatchInterval, EventEnvelope, InstructionProfile, RecordingManifest, RecordingOrigin,
};
use anyhow::{ensure, Context, Result};
pub(in crate::bundle) const VI_FENCE: &str = "n64_r4300_vi_fence";
// First version whose native dispatch counters seal at the actual VI callback.
pub(in crate::bundle) const VI_PATCHSET: &str =
    "c3384666cb2b8f7d18f9e9130270a1ccabb6cba926b726ba75d0cfca669ffda8";
pub(super) const RSP_LAUNCH: &str = "n64_rsp_launch_fence";
pub(super) const FENCE: &str = "n64_r4300_launch_fence";
pub(super) fn profile(manifest: &RecordingManifest) -> Result<InstructionProfile> {
    let selected = |id: &str| manifest.request.event_classes.iter().any(|c| c.id == id);

    let vi_profile = crate::launch::mupen64plus::RspProfile::ViRepeatable.identity();
    let vi_origin = manifest.scope.origin == RecordingOrigin::NextVerticalInterrupt;
    let joint_fence = crate::bundle::n64_rsp_clock::VI_FENCE;
    let joint_profile = crate::launch::mupen64plus::RspProfile::ViJointRepeatable.identity();
    let vi_joint = selected(joint_fence)
        || selected(crate::bundle::n64_rsp_tasks::VI_BOUNDARY)
        || manifest.runtime.execution_profile.as_ref() == Some(&joint_profile);
    if selected(VI_FENCE)
        || vi_joint
        || vi_origin
        || manifest.runtime.execution_profile.as_ref() == Some(&vi_profile)
    {
        let class = if selected("n64_r4300_instruction_block") {
            "n64_r4300_instruction_block"
        } else {
            "n64_r4300_instruction"
        };
        ensure!(
            vi_origin
                && manifest.runtime.execution_profile.as_ref()
                    == Some(if vi_joint {
                        &joint_profile
                    } else {
                        &vi_profile
                    })
                && manifest.runtime.adapter_id == "mupen64plus-native"
                && matches!(
                    manifest.runtime.emulator_patchset_sha256.as_str(),
                    VI_PATCHSET
                        | crate::launch::mupen64plus::RICE_PATCHSET
                        | crate::launch::mupen64plus::MEMPAK_PATCHSET
                )
                && manifest
                    .runtime
                    .runtime_components_sha256
                    .as_ref()
                    .is_some_and(|s| s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
            "R4300 VI requires the native callback build and its repeatable VI execution profile"
        );
        let request = &manifest.request;
        let shape = if vi_joint {
            request.event_classes.len() == 7
                && crate::bundle::n64_rsp_clock::VI_JOINT_CLASSES
                    .into_iter()
                    .all(selected)
                && manifest.scope.event_order.is_none()
        } else {
            request.event_classes.len() == 4
                && ["frame_boundary", "frame_completed", class, VI_FENCE]
                    .into_iter()
                    .all(selected)
                && manifest.scope.event_order
                    == Some(crate::bundle::recording_manifest::EventOrder::GuestEmission)
        };
        ensure!(
            shape
                && request.event_filters.is_empty()
                && request.event_arming.is_empty()
                && request.warmup_frames == 0
                && request.input_movie.is_none()
                && request.poll_replay.is_none()
                && request.save_start.is_none()
                && request.start_on.is_none()
                && request.stop_on.is_none(),
            "R4300 VI requires the full unfiltered callback interval"
        );
        return Ok(if vi_joint {
            InstructionProfile {
                cpu: "rsp",
                class: "n64_rsp_instruction_block",
                fence: Some(joint_fence),
            }
        } else {
            InstructionProfile {
                cpu: "r4300",
                class,
                fence: Some(VI_FENCE),
            }
        });
    }
    let parent = selected(crate::bundle::n64_rsp_clock::FENCE);
    let packed = selected("n64_rsp_instruction_block");
    let rsp_class = if packed {
        "n64_rsp_instruction_block"
    } else {
        "n64_rsp_instruction"
    };
    let task_rows = selected(crate::bundle::n64_rsp_tasks::ROW);
    let task_bounds = selected(crate::bundle::n64_rsp_tasks::BOUNDARY);
    if packed
        || task_rows
        || task_bounds
        || selected("n64_rsp_instruction")
        || selected("n64_rsp_instruction_fence")
        || selected(RSP_LAUNCH)
        || parent
    {
        use crate::launch::mupen64plus::RspProfile;
        let joint = selected(crate::bundle::n64_joint::BLOCK);
        let cold = selected(RSP_LAUNCH)
            || (parent && manifest.scope.origin == RecordingOrigin::LaunchFirstInstruction);
        let fence = if parent {
            crate::bundle::n64_rsp_clock::FENCE
        } else if cold {
            RSP_LAUNCH
        } else {
            "n64_rsp_instruction_fence"
        };
        let identity = manifest.runtime.execution_profile.as_ref();
        let matches = |kind: RspProfile| identity == Some(&kind.identity());
        ensure!(
            (if cold {
                manifest.scope.origin == RecordingOrigin::LaunchFirstInstruction
                    && manifest.scope.f_start == 0
            } else {
                manifest.scope.origin == RecordingOrigin::NextFrameBoundary
            }) && manifest.runtime.adapter_id == "mupen64plus-native"
                && manifest.runtime.runtime_components_sha256.is_some()
                && (matches(RspProfile::Repeatable)
                    || (!cold && !parent && matches(RspProfile::Lle)))
                && (!packed || (joint && task_rows))
                && task_rows == task_bounds
                && (!task_rows || parent)
                && (!joint || (task_rows && manifest.scope.event_order.is_none()))
                && manifest.request.event_classes.len()
                    == if joint {
                        7
                    } else if task_rows {
                        6
                    } else {
                        4
                    }
                && manifest.request.event_filters.is_empty()
                && ["frame_boundary", "frame_completed", rsp_class, fence]
                    .into_iter()
                    .all(selected),
            "RSP capture requires matching classes, LLE profile and origin"
        );
        return Ok(InstructionProfile {
            cpu: "rsp",
            class: rsp_class,
            fence: Some(fence),
        });
    }
    let compact = selected("n64_r4300_instruction_block");
    let class = if compact {
        "n64_r4300_instruction_block"
    } else {
        "n64_r4300_instruction"
    };
    let launch = manifest.scope.origin == RecordingOrigin::LaunchFirstInstruction;
    if launch {
        ensure!(
            manifest.runtime.adapter_id == "mupen64plus-native"
                && manifest.scope.f_start == 0
                && manifest.request.event_classes.len() == 4
                && manifest.request.event_filters.is_empty()
                && [
                    "frame_boundary",
                    "frame_completed",
                    class,
                    "n64_r4300_launch_fence"
                ]
                .into_iter()
                .all(selected),
            "R4300 launch requires the full cold CPU trace"
        );
    } else {
        ensure!(
            !selected("n64_r4300_launch_fence"),
            "R4300 launch fence requires cold origin"
        );
    }
    if compact {
        ensure!(
            manifest.runtime.adapter_id == "mupen64plus-native"
                && manifest.request.event_classes.len() == 4
                && manifest.request.event_filters.is_empty()
                && manifest.request.save_start.is_none()
                && [
                    class,
                    "frame_boundary",
                    "frame_completed",
                    if launch {
                        FENCE
                    } else {
                        "n64_r4300_instruction_fence"
                    }
                ]
                .into_iter()
                .all(selected),
            "incomplete R4300 block class selection"
        );
    }
    ensure!(
        (launch
            || manifest.scope.origin == RecordingOrigin::NextFrameBoundary
            || (manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                && manifest
                    .request
                    .save_start
                    .as_ref()
                    .is_some_and(|s| s.r4300().is_some()))),
        "R4300 trace requires a native rendered-task or verified external-save boundary"
    );
    Ok(InstructionProfile {
        cpu: "r4300",
        class,
        fence: Some(if launch {
            "n64_r4300_launch_fence"
        } else {
            "n64_r4300_instruction_fence"
        }),
    })
}
impl DispatchInterval {
    pub(super) fn observe_r4300_launch_fence(
        &mut self,
        event: &EventEnvelope,
        closing: bool,
        ordinal: u64,
        epoch: u64,
    ) -> Result<()> {
        let opcode = number(event, "entry_opcode")?;
        if closing {
            ensure!(
                self.launch_first_seen && self.launch_opcode == Some(opcode),
                "R4300 closing launch declaration differs"
            );
        } else {
            ensure!(
                ordinal == 0 && epoch > 0 && event.frame == 0 && event.clock.tick == 0,
                "invalid R4300 launch coordinates"
            );
            self.launch_pc = Some(0xa4000040);
            self.launch_opcode = Some(opcode);
        }
        Ok(())
    }
}
pub(super) fn check_launch(
    event: &EventEnvelope,
    ordinal: u64,
    pc: u64,
    opcode: u64,
) -> Result<()> {
    ensure!(
        ordinal == 0 && event.clock.tick == 0,
        "R4300 first dispatch coordinates differ"
    );
    if event.class == "n64_r4300_instruction_block" {
        return check_first_block(event, opcode);
    }
    ensure!(
        number(event, "pc")? == pc,
        "first R4300 PC differs from launch"
    );
    check_first(event, opcode)
}
pub(super) fn check_first(event: &EventEnvelope, op: u64) -> Result<()> {
    ensure!(
        number(event, "opcode")? == op
            && number(event, "physical_address")? == 0x04000040
            && event.payload["delay_slot"] == false
            && number(event, "r19")? == 0
            && number(event, "r21")? == 0
            && number(event, "cp0_12")? == 0x34000000
            && number(event, "cp0_16")? == 0x7006e463,
        "R4300 first dispatch differs from cold HLE cartridge entry"
    );
    Ok(())
}

pub(in crate::bundle) fn check_first_block(event: &EventEnvelope, opcode: u64) -> Result<()> {
    use anyhow::Context;
    let bytes = event.payload["block_hex"]
        .as_str()
        .and_then(|s| s.get(..1416))
        .context("truncated R4300 entry block")?;
    let data = hex::decode(bytes)?;
    let cell = |i: usize| u32::from_le_bytes(data[24 + 4 * i..28 + 4 * i].try_into().unwrap());
    ensure!(
        event.clock.tick == 0
            && cell(0) == 0xa4000040
            && cell(1) == 0x04000040
            && u64::from(cell(2)) == opcode
            && cell(3) == 0
            && cell(42) == 0
            && cell(43) == 0
            && cell(46) == 0
            && cell(47) == 0
            && cell(84) == 0x34000000
            && cell(88) == 0x7006e463,
        "R4300 first EIB1 row differs from cold HLE cartridge entry"
    );
    Ok(())
}

pub(super) fn check_rsp_order(class: &str, event: &EventEnvelope, ordinal: u64) -> Result<()> {
    if matches!(class, "n64_rsp_instruction" | "n64_rsp_instruction_block") {
        ensure!(
            event.clock.tick == ordinal,
            "RSP dispatch order differs from native ordinal"
        );
        if event.class == class {
            if class == "n64_rsp_instruction_block" {
                return Ok(());
            }
            let pc = number(event, "pc")?;
            ensure!(
                (0x04001000..=0x04001ffc).contains(&pc) && pc % 4 == 0,
                "invalid RSP IMEM fetch"
            );
        } else {
            ensure!(
                number(event, "gfx_bypasses")? == 0 && number(event, "audio_bypasses")? == 0,
                "RSP LLE interval includes bypassed tasks"
            );
        }
    }
    Ok(())
}

pub(super) fn check_rsp_power_on(event: &EventEnvelope, ordinal: u64) -> Result<()> {
    if event.class == "n64_rsp_instruction_block" {
        let state = event.payload["block_hex"]
            .as_str()
            .and_then(|s| s.get(48..1472))
            .context("missing first RSP register bank")?;
        let state = hex::decode(state)?;
        ensure!(
            ordinal == 0 && event.clock.tick == 0 && state[8..].iter().all(|v| *v == 0),
            "RSP first block differs from repeatable power-on registers"
        );
        return Ok(());
    }
    ensure!(
        ordinal == 0 && event.clock.tick == 0 && event.payload["delay_slot"] == false,
        "RSP first dispatch is late or in a delay slot"
    );
    for (field, bytes) in [("gpr_le", 128), ("vectors_le", 512), ("accumulator_le", 48)] {
        ensure!(
            event.payload[field]
                .as_str()
                .is_some_and(|v| v.len() == 2 * bytes && v.bytes().all(|b| b == b'0')),
            "RSP first dispatch has unexpected register image in {field}"
        );
    }
    ensure!(
        ["vco", "vcc", "vce"]
            .into_iter()
            .all(|k| event.payload[k] == 0),
        "RSP first dispatch has nonzero vector condition flags"
    );
    Ok(())
}

pub(super) fn cold_receipt(
    dispatch: &DispatchInterval,
    cpu: &str,
    manifest: &RecordingManifest,
) -> Option<crate::bundle::instruction_receipt::R4300HleEntry> {
    if manifest.scope.origin != RecordingOrigin::LaunchFirstInstruction {
        return None;
    }
    let opcode = match cpu {
        "r4300" => dispatch.launch_opcode?,
        "rsp" => dispatch.rsp_r4300?.start.opcode,
        _ => return None,
    };
    Some(crate::bundle::instruction_receipt::R4300HleEntry {
        pc: 0xa4000040,
        sp_dmem_physical: 0x04000040,
        opcode,
        cartridge: manifest.runtime.content.clone(),
        verified_ipl3_word_file_offsets: None,
    })
}
