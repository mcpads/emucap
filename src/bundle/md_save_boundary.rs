//! Mega Drive state origin at the first successful 68000 opcode fetch after restore.
use super::event::{EventEnvelope, EventStreamReport};
use super::recording_manifest::{EventClassIdentity, RuntimeIdentity};
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FENCE: &str = "md_save_instruction_fence";
pub(crate) const INSTRUCTION: &str = "md_cpu_instruction";
pub(crate) use crate::launch::mednafen::MD_REPEATABLE_PROFILE_ID as PROFILE;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct M68kBoundary {
    pub cpu: String,
    pub content_md5: String,
    pub content_sha256: String,
    pub save_sha256: String,
    pub clock_tick: u64,
    pub pc: u32,
    pub opcode: u16,
    pub sr: u16,
    pub usp: u32,
    pub ssp: u32,
    pub d: [u32; 8],
    pub a: [u32; 8],
}

pub(crate) fn full_profile(classes: &[EventClassIdentity]) -> bool {
    (classes.len() == 4
        || (classes.len() == 6
            && ["md_port0_transaction", "md_port0_transaction_fence"]
                .iter()
                .all(|id| classes.iter().any(|c| c.id == *id))))
        && ["frame_boundary", INSTRUCTION, FENCE, "frame_completed"]
            .iter()
            .all(|id| classes.iter().any(|c| c.id == *id))
}

pub(crate) fn input_profile(
    classes: &[EventClassIdentity],
    movie: bool,
    plan: Option<&super::recording_manifest::ControllerPollReplay>,
) -> bool {
    full_profile(classes)
        && match (classes.len(), movie, plan) {
            (4 | 6, true, None) => true,
            (6, false, Some(p)) => {
                p.format == super::recording_manifest::PollReplayFormat::MdPort0V1 && p.valid()
            }
            _ => false,
        }
}

impl M68kBoundary {
    pub(super) fn validate(&self, frames: u64, save: &str) -> Result<()> {
        let lower_hex = |s: &str, bytes| {
            super::publish::valid_hex_digest(s, bytes) && !s.bytes().any(|c| c.is_ascii_uppercase())
        };
        ensure!(
            frames == 0 && self.cpu == "m68000" && self.pc & 1 == 0,
            "expected an immediate restored M68000 opcode boundary"
        );
        ensure!(
            self.save_sha256 == save
                && lower_hex(&self.content_md5, 16)
                && lower_hex(&self.content_sha256, 32),
            "invalid M68000 save or cartridge identity"
        );
        Ok(())
    }

    pub(super) fn matches_runtime(&self, runtime: &RuntimeIdentity) -> bool {
        runtime.system == "md"
            && runtime.adapter_id == "mednafen"
            && runtime.content.sha256.as_deref() == Some(self.content_sha256.as_str())
            && runtime.execution_profile.as_ref().is_some_and(|p| {
                p.id == PROFILE
                    && p.conditions_sha256 == crate::launch::mednafen::MD_SAVE_CONDITIONS_SHA256
            })
    }

    pub(super) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        ensure!(
            class == INSTRUCTION
                && domain == "md.m68k_clock"
                && tick == self.clock_tick
                && p["ordinal"] == 0
                && p["pc"] == self.pc
                && p["opcode"] == self.opcode
                && p["sr"] == self.sr
                && p["usp"] == self.usp
                && p["ssp"] == self.ssp
                && self
                    .d
                    .iter()
                    .enumerate()
                    .all(|(i, n)| p[format!("d{i}")] == *n)
                && self
                    .a
                    .iter()
                    .enumerate()
                    .all(|(i, n)| p[format!("a{i}")] == *n),
            "first actual M68000 fetch differs from declared save alignment"
        );
        Ok(())
    }

    pub(super) fn matches_fences(
        &self,
        stream: &EventStreamReport,
        bytes: u64,
        start: u64,
        end: u64,
    ) -> bool {
        matches_fences(
            stream,
            bytes,
            start,
            end,
            FENCE,
            INSTRUCTION,
            "md.m68k_clock",
            &self.content_md5,
            &self.content_sha256,
            &self.save_sha256,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn matches_fences(
    stream: &EventStreamReport,
    bytes: u64,
    start: u64,
    end: u64,
    fence: &str,
    instruction: &str,
    domain: &str,
    md5: &str,
    content: &str,
    save: &str,
) -> bool {
    let (Some(first), [open, close]) = (&stream.first_save_dispatch, stream.save_fences.as_slice())
    else {
        return false;
    };
    let same_source = |f: &EventEnvelope| {
        f.clock.domain == domain
            && f.payload["save_bytes"] == bytes
            && f.payload["content_md5"] == md5
            && f.payload["content_sha256"] == content
            && f.payload["save_sha256"] == save
            && f.payload["epoch"] == first.payload["epoch"]
    };
    stream.class_counts.get(fence) == Some(&2)
        && open.sequence == 1
        && close.sequence.checked_add(2) == Some(stream.records)
        && open.frame == start
        && close.frame.checked_add(1) == Some(end)
        && open.sequence < first.sequence
        && first.sequence < close.sequence
        && open.payload["closing"] == false
        && close.payload["closing"] == true
        && open.payload["ordinal"] == 0
        && close.payload["ordinal"].as_u64() == stream.class_counts.get(instruction).copied()
        && open.clock.tick <= first.clock.tick
        && first.clock.tick <= close.clock.tick
        && same_source(open)
        && same_source(close)
}
