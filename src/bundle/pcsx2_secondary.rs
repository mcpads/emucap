//! Qualified PS2 secondary interpreter identities and microprogram clock accounting.
use super::event::EventEnvelope;
use super::recording_manifest::RecordingManifest;
use crate::launch::pcsx2::Secondary;
use anyhow::{ensure, Context, Result};

pub(super) fn verify_profile(class: &str, manifest: &RecordingManifest) -> Result<()> {
    let cpu = match class {
        "ps2_iop_instruction_block" => Secondary::Iop,
        "ps2_vu0_micro_block" => Secondary::Vu0,
        "ps2_vu1_micro_block" => Secondary::Vu1,
        _ => return Ok(()),
    };
    let r = &manifest.runtime;
    ensure!(
        r.execution_profile.as_ref() == Some(&cpu.identity())
            && [
                r.content.sha256.as_deref(),
                r.firmware_manifest_sha256.as_deref()
            ]
            .into_iter()
            .all(|digest| digest.is_some_and(|value| super::publish::valid_hex_digest(value, 32))),
        "secondary interval requires an identified interpreter, media and firmware"
    );
    Ok(())
}

#[derive(Default)]
pub(super) struct PairClock {
    next: Option<u64>,
    vif: Option<VifObservation>,
}

impl PairClock {
    pub fn fence(&mut self, event: &EventEnvelope) -> Result<()> {
        if matches!(
            event.class.as_str(),
            "ps2_vu0_micro_fence" | "ps2_vu1_micro_fence"
        ) {
            if event.payload["closing"] == true {
                ensure!(
                    self.next == Some(event.clock.tick),
                    "{} closing work clock differs from decoded pair costs",
                    if event.class == "ps2_vu1_micro_fence" {
                        "VU1"
                    } else {
                        "VU0"
                    }
                );
            } else {
                self.next = Some(event.clock.tick);
            }
        }
        Ok(())
    }

    pub fn row(&mut self, tick: u64, state: &[u8], vu1: bool) -> Result<()> {
        if vu1 {
            let current = VifObservation::read(state)?;
            ensure!(
                self.vif.as_ref().is_none_or(|old| current.follows(old)),
                "VU1 invocation or VIF sequence regressed"
            );
            self.vif = Some(current);
        }
        ensure!(
            self.next == Some(tick),
            "microprogram work clock differs from preceding pair cost"
        );
        let before = u64::from_le_bytes(state[16..24].try_into()?);
        let after = u64::from_le_bytes(state[24..32].try_into()?);
        self.next = Some(
            tick.checked_add(
                after
                    .checked_sub(before)
                    .context("microprogram clock reversal")?,
            )
            .context("microprogram work overflow")?,
        );
        Ok(())
    }
}

struct VifObservation {
    program: u64,
    start_sequence: u64,
    start_coordinate: u64,
    latest_sequence: u64,
}

impl VifObservation {
    fn read(state: &[u8]) -> Result<Self> {
        let word = |i: usize| -> Result<u64> {
            Ok(u64::from_le_bytes(state[i * 4..i * 4 + 8].try_into()?))
        };
        Ok(Self {
            program: word(8)?,
            start_sequence: word(193)?,
            start_coordinate: word(191)?,
            latest_sequence: word(201)?,
        })
    }

    fn follows(&self, old: &Self) -> bool {
        self.latest_sequence >= old.latest_sequence
            && if self.program == old.program {
                self.start_sequence == old.start_sequence
                    && self.start_coordinate == old.start_coordinate
            } else {
                self.program > old.program && self.start_sequence > old.latest_sequence
            }
    }
}
