//! Reset-vector evidence for the single-instruction TCG recording profile.
use super::instruction_block::{self, Schema};
use crate::xemu_bridge::XemuMachineIdentity;
use anyhow::{ensure, Context, Result};
use sha2::{block_api::compress256, Digest, Sha256};

pub(crate) const FENCE: &str = "xbox_x86_launch_fence";
pub(crate) const PATCH: &str = "c82b55d9ede192536d86263100a265137992182a1485ce2599697f76e43def64";
pub(crate) const PIC_IRQ3_PATCH: &str =
    "18be971cd1215cec02375f5c860570329d4a966187546a915b4c0addad23d9d2";
const XEMU_0_8_141_PATCH: &str = "49d9ebfd022e7a2338250481e8fc5b590c5eff4cbd118ccb5d1f26ce2e8890f6";

pub(crate) fn supports_pic_irq3(pin: &str) -> bool {
    matches!(pin, PIC_IRQ3_PATCH | XEMU_0_8_141_PATCH)
}

pub(crate) fn supported_patch(pin: &str) -> bool {
    pin == PATCH || supports_pic_irq3(pin)
}

const IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

pub(crate) fn proof(mcpx: &[u8], machine: &XemuMachineIdentity) -> Result<String> {
    ensure!(
        mcpx.len() == 512 && Some(hex::encode(Sha256::digest(mcpx))) == machine.mcpx_sha256,
        "staged MCPX differs"
    );
    let mut state = IV;
    for block in mcpx[..448].as_chunks::<64>().0 {
        compress256(&mut state, std::slice::from_ref(block));
    }
    let mut raw: Vec<u8> = state.into_iter().flat_map(u32::to_be_bytes).collect();
    raw.extend_from_slice(&mcpx[448..]);
    for hash in [
        &machine.flash_sha256,
        &machine.hdd_template_sha256,
        &machine.eeprom_initial_sha256,
    ] {
        let digest = hex::decode(hash.as_ref().context("missing Xbox boot component")?)?;
        ensure!(digest.len() == 32, "invalid Xbox component digest");
        raw.extend_from_slice(&digest);
    }
    Ok(hex::encode(raw))
}

pub(crate) fn reset_bytes(proof: &str, firmware: &str) -> Result<[u8; 16]> {
    ensure!(proof.len() == 384, "invalid Xbox boot proof length");
    let raw = hex::decode(proof)?;
    let mut state =
        std::array::from_fn(|i| u32::from_be_bytes(raw[4 * i..4 * i + 4].try_into().unwrap()));
    let last: &[u8; 64] = raw[32..96].try_into()?;
    let mut padding = [0u8; 64];
    padding[0] = 0x80;
    padding[56..].copy_from_slice(&4096u64.to_be_bytes());
    compress256(&mut state, &[*last, padding]);
    let digest: Vec<u8> = state.into_iter().flat_map(u32::to_be_bytes).collect();
    let machine = XemuMachineIdentity {
        mcpx_sha256: Some(hex::encode(digest)),
        flash_sha256: Some(hex::encode(&raw[96..128])),
        hdd_template_sha256: Some(hex::encode(&raw[128..160])),
        eeprom_initial_sha256: Some(hex::encode(&raw[160..192])),
    };
    ensure!(
        hex::encode(Sha256::digest(serde_json::to_vec(&machine)?)) == firmware,
        "Xbox MCPX proof differs from firmware identity"
    );
    Ok(last[48..].try_into()?)
}

pub(crate) fn check_first(raw: &[u8], reset: &[u8; 16]) -> Result<()> {
    let h = instruction_block::decode(Schema::Xbox, raw, |ordinal, _, _, cells| {
        if ordinal == 0 {
            let word = |i: usize| u32::from_le_bytes(cells[4 * i..4 * i + 4].try_into().unwrap());
            let length = word(6) as usize;
            ensure!(
                (1..=15).contains(&length)
                    && word(0) == 0xfffffff0
                    && word(1) == 0xfff0
                    && word(2) == 0xfffffff0
                    && word(3) == 0
                    && word(4) == 0xffffffef + length as u32
                    && word(5) == 0
                    && word(144) == 1
                    && word(13) == 16
                    && word(14) == 0
                    && word(63) & 1 == 0
                    && word(31) == 0xf000
                    && word(32) == 0xffff0000
                    && cells[28..28 + length] == reset[..length],
                "first TCG decode differs from MCPX reset-vector address, CS or bytes"
            );
        }
        Ok(())
    })?;
    ensure!(
        h.ordinal == 0 && h.tick == 1,
        "Xbox launch needs ordinal zero at the first one-instruction TCG debit"
    );
    Ok(())
}

pub(crate) fn validate_scope(
    fence: &str,
    manifest: &super::recording_manifest::RecordingManifest,
    cpu_only: bool,
) -> Result<()> {
    if fence == FENCE {
        let r = &manifest.request;
        let known_clock = (0..=3)
            .filter_map(|shift| crate::xemu_bridge::XemuClockProfile::candidate(shift).ok())
            .any(|clock| {
                manifest.runtime.execution_profile.as_ref()
                    == Some(&crate::launch::xemu::instruction_recording_profile(&clock))
            });
        ensure!(
            cpu_only
                && known_clock
                && supported_patch(&manifest.runtime.emulator_patchset_sha256)
                && manifest.runtime.firmware_manifest_sha256.is_some()
                && manifest.runtime.runtime_components_sha256.is_some()
                && manifest.runtime.content.sha256.is_some()
                && r.warmup_frames == 0
                && r.initial_state.is_none()
                && r.input_movie.is_none()
                && r.poll_replay.is_none()
                && r.save_start.is_none()
                && r.start_on.is_none()
                && r.stop_on.is_none()
                && r.event_filters.is_empty()
                && r.event_arming.is_empty(),
            "Xbox launch requires an untouched managed MCPX interval"
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "xbox_launch_tests.rs"]
mod tests;
