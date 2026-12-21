//! Admission bounds for advertised recording streams and imported manifests.
use super::recording_capability::{
    RecordingCapabilityError, CORE_MAX_RECORDING_BYTES, CORE_MAX_RECORDING_EVENTS,
    CORE_MAX_RECORDING_FRAMES, CORE_MAX_RECORDING_HOST_MS, CORE_MAX_RECORDING_LINE_BYTES,
};
use crate::bundle::recording_manifest::RecordingLimits;
use std::collections::BTreeSet;

/// Core admission applies to imported manifests as well as live capabilities.
pub fn validate_recording_limits(limits: &RecordingLimits) -> Result<(), RecordingCapabilityError> {
    validate_recording_class_limits(limits, std::iter::empty())
}

pub(crate) fn recording_stream_bounds<'a>(classes: impl Iterator<Item = &'a str>) -> (u64, u64) {
    let selected = classes.collect::<BTreeSet<_>>();
    let pair = |instruction, fence| selected.contains(instruction) && selected.contains(fence);
    if selected.contains("frame_boundary") && pair(super::snes_obj::CLASS, "frame_completed") {
        // Expanded NDJSON, including non-OBJ classes in the same guest-emission stream.
        (1_000_000, 320 * 1024 * 1024)
    } else if pair("nds_arm9_instruction", "nds_arm9_instruction_fence")
        || pair("nds_arm7_instruction", "nds_arm7_instruction_fence")
        || pair(
            "nds_scheduler_instruction",
            "nds_scheduler_instruction_fence",
        )
        || pair("nds_scheduler_instruction", "nds_scheduler_launch_fence")
    {
        (1_200_004, 1024 * 1024 * 1024)
    } else if pair(
        "neogeo_scheduler_instruction",
        "neogeo_scheduler_instruction_fence",
    ) {
        (393_222, 256 * 1024 * 1024)
    } else if pair(
        crate::bundle::np2kai_reset_stream::BLOCK,
        crate::bundle::np2kai_reset_stream::FRAME,
    ) || pair(
        "pc98_np2kai_ia32_instruction",
        "pc98_np2kai_ia32_instruction_fence",
    ) || pair(
        crate::bundle::np2kai_save_boundary::CPU,
        crate::bundle::np2kai_launch::FENCE,
    ) || pair(
        "pc98_mame_i386sx_instruction",
        "pc98_mame_i386sx_instruction_fence",
    ) {
        (400_004, 512 * 1024 * 1024)
    } else if pair("xbox_x86_instruction_block", "xbox_x86_instruction_fence")
        || pair(
            crate::bundle::xbox_save_boundary::CPU,
            crate::bundle::xbox_launch::FENCE,
        )
        || pair(
            crate::bundle::xbox_save_boundary::CPU,
            crate::bundle::xbox_save_boundary::FENCE,
        )
    {
        (100_000, 1024 * 1024 * 1024)
    } else if pair("psx_cpu_instruction", "psx_instruction_fence")
        || pair(
            "psx_cpu_instruction",
            crate::bundle::psx_save_boundary::FENCE,
        )
    {
        (800_000, 768 * 1024 * 1024)
    } else if pair("psp_allegrex_instruction", "psp_allegrex_instruction_fence")
        || pair("psp_allegrex_instruction", "psp_allegrex_launch_fence")
        || pair(
            "psp_allegrex_instruction",
            crate::bundle::psp_launch_module::FENCE,
        )
        || pair(
            crate::bundle::psp_save_boundary::CPU,
            crate::bundle::psp_save_boundary::FENCE,
        )
    {
        (600_008, 1536 * 1024 * 1024)
    } else if pair("n64_rsp_instruction_block", "n64_rsp_r4300_vi_fence")
        || pair("n64_rsp_instruction_block", "n64_rsp_r4300_fence")
        || pair("n64_r4300_instruction_block", "n64_r4300_vi_fence")
        || pair("n64_r4300_instruction", "n64_r4300_vi_fence")
        || pair("n64_r4300_instruction_block", "n64_r4300_instruction_fence")
        || pair("n64_r4300_instruction_block", "n64_r4300_launch_fence")
        || pair("n64_r4300_instruction", "n64_r4300_instruction_fence")
        || pair("n64_r4300_instruction", "n64_r4300_launch_fence")
    {
        (500_004, 1024 * 1024 * 1024)
    } else if pair(
        "dolphin_ppc_instruction_block",
        "dolphin_ppc_instruction_fence",
    ) || pair("dolphin_ppc_instruction_block", "dolphin_ppc_launch_fence")
        || pair(
            crate::bundle::dolphin_save_boundary::CPU,
            crate::bundle::dolphin_save_boundary::FENCE,
        )
    {
        (1_000_000, 3 * 1024 * 1024 * 1024)
    } else if pair("ps2_ee_instruction", "ps2_ee_instruction_fence")
        || pair("ps2_vu0_micro_block", "ps2_vu0_micro_fence")
        || pair("ps2_vu1_micro_block", "ps2_vu1_micro_fence")
        || pair("ps2_iop_instruction_block", "ps2_iop_instruction_fence")
        || pair("ps2_ee_instruction_block", "ps2_ee_instruction_fence")
        || pair(
            crate::bundle::ps2_elf_entry::CPU,
            crate::bundle::ps2_elf_entry::FENCE,
        )
        || pair(
            crate::bundle::ps2_elf_entry::CPU,
            crate::bundle::ps2_elf_entry::BIOS_FENCE,
        )
        || pair(
            crate::bundle::ps2_save_boundary::CPU,
            crate::bundle::ps2_save_boundary::FENCE,
        )
    {
        (1_120_388, 3 * 1024 * 1024 * 1024)
    } else if pair(
        crate::bundle::dc_aica::ROW,
        crate::bundle::dc_aica_dma::FENCE,
    ) || pair(
        crate::bundle::dc_aica::ROW,
        crate::bundle::dc_aica::UPLOAD_FENCE,
    ) || pair(crate::bundle::dc_aica::ROW, crate::bundle::dc_aica::FENCE)
        || pair(
            "dreamcast_sh4_instruction",
            "dreamcast_sh4_instruction_fence",
        )
        || pair(
            crate::bundle::flycast_save_boundary::CPU,
            crate::bundle::flycast_save_boundary::FENCE,
        )
    {
        (2_000_008, 3 * 1024 * 1024 * 1024)
    } else if pair(
        crate::bundle::saturn_pad::EVENT,
        crate::bundle::saturn_pad::FENCE,
    ) {
        (800_000, 512 * 1024 * 1024)
    } else if pair(
        crate::bundle::saturn_save_boundary::CPU,
        crate::bundle::saturn_save_boundary::FENCE,
    ) || pair(
        crate::bundle::pcfx_save_boundary::CPU,
        crate::bundle::pcfx_save_boundary::FENCE,
    ) || pair("pcfx_cpu_instruction", "pcfx_instruction_fence")
        || pair("pcfx_v810_instruction_block", "pcfx_instruction_fence")
        || pair("ngp_tlcs_program_instruction", "ngp_tlcs_program_fence")
        || pair("pcfx_v810_program_instruction", "pcfx_v810_program_fence")
        || pair(
            "saturn_master_instruction",
            "saturn_master_instruction_fence",
        )
        || pair(
            crate::bundle::saturn_sound::OP,
            crate::bundle::saturn_sound::FENCE,
        )
        || pair("saturn_slave_instruction", "saturn_slave_instruction_fence")
        || pair(
            "saturn_scheduler_instruction",
            "saturn_scheduler_instruction_fence",
        )
    {
        (400_000, 512 * 1024 * 1024)
    } else {
        (CORE_MAX_RECORDING_EVENTS, CORE_MAX_RECORDING_BYTES)
    }
}

pub(crate) fn validate_recording_class_limits<'a>(
    limits: &RecordingLimits,
    classes: impl Iterator<Item = &'a str>,
) -> Result<(), RecordingCapabilityError> {
    let (events, bytes) = recording_stream_bounds(classes);
    if limits.max_frames == 0 || limits.max_frames > CORE_MAX_RECORDING_FRAMES {
        return Err(RecordingCapabilityError::Invalid(
            "max_frames is outside the Core bound".into(),
        ));
    }
    if limits.max_events < limits.max_frames || limits.max_events > events {
        return Err(RecordingCapabilityError::Invalid(
            "max_events is outside the Core bound".into(),
        ));
    }
    if limits.max_bytes == 0 || limits.max_bytes > bytes {
        return Err(RecordingCapabilityError::Invalid(
            "max_bytes is outside the Core bound".into(),
        ));
    }
    if limits.max_line_bytes == 0
        || limits.max_line_bytes > CORE_MAX_RECORDING_LINE_BYTES
        || limits.max_line_bytes > limits.max_bytes
    {
        return Err(RecordingCapabilityError::Invalid(
            "max_line_bytes is outside the Core bound".into(),
        ));
    }
    if limits.max_host_ms == 0 || limits.max_host_ms > CORE_MAX_RECORDING_HOST_MS {
        return Err(RecordingCapabilityError::Invalid(
            "max_host_ms is outside the Core bound".into(),
        ));
    }
    if limits.progress_interval_ms < 10 || limits.progress_interval_ms >= limits.max_host_ms {
        return Err(RecordingCapabilityError::Invalid(
            "progress_interval_ms must be in 10..max_host_ms".into(),
        ));
    }
    Ok(())
}

/// An R4300 window in this coordinate ends at actual VI interrupts. The frame
/// marker envelope counts those native interrupts for this profile.
pub(crate) fn vertical_interrupt_classes<'a>(ids: impl IntoIterator<Item = &'a str>) -> bool {
    let ids: Vec<_> = ids.into_iter().collect();
    let exact =
        |wanted: &[&str]| ids.len() == wanted.len() && wanted.iter().all(|id| ids.contains(id));
    exact(&[
        "frame_boundary",
        "frame_completed",
        "n64_r4300_instruction",
        "n64_r4300_vi_fence",
    ]) || exact(&[
        "frame_boundary",
        "frame_completed",
        "n64_r4300_instruction_block",
        "n64_r4300_vi_fence",
    ]) || exact(&crate::bundle::n64_rsp_clock::VI_JOINT_CLASSES)
}
