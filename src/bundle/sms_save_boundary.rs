//! The saved Z80 boundary precedes the serviced M1 and its refresh register increment.
use super::event::EventStreamReport;
use super::recording_manifest::{
    ControllerPollReplay, EventClassIdentity, PollReplayFormat, RuntimeIdentity,
};
use super::sms_saved_state::SmsCoordinate;
use anyhow::{ensure, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const FENCE: &str = "sms_save_instruction_fence";
pub(crate) const OP: &str = "sms_z80_dispatch";
const CLOCK: &str = "mesen_main_cycle";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SmsStart {
    pub saved_z80: SmsCoordinate,
}

pub(crate) fn input_profile(
    classes: &[EventClassIdentity],
    movie: bool,
    plan: Option<&ControllerPollReplay>,
    model: &str,
) -> bool {
    let joint = if model == "gg" {
        "gg_controller_read_with_cpu"
    } else {
        "sms_controller_read_with_cpu"
    };
    let profile = super::portable_input::for_class(joint).expect("registered Z80 input profile");
    super::portable_input::saved_input_profile(
        classes,
        movie,
        plan,
        FENCE,
        profile,
        PollReplayFormat::SmsPortV1,
    ) && plan.is_none_or(|p| {
        p.entries
            .iter()
            .all(|e| (profile.valid_selector)(u64::from(e.selector), u64::from(e.controller_word)))
    })
}

impl SmsStart {
    pub(super) fn validate(&self, frames: u64, bytes: u64, digest: &str) -> Result<()> {
        let a = &self.saved_z80;
        ensure!(
            frames == 0
                && a.save_sha256 == digest
                && a.save_bytes as u64 == bytes
                && matches!(a.model.as_str(), "sms" | "gg")
                && a.repeatable_start
                && a.bios_sha256
                    == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                && super::publish::valid_hex_digest(&a.content_sha256, 32)
                && a.clock_tick < (1 << 53) - 4
                && a.pc < 0xc000
                && a.prg_offset.checked_add(a.copier_header_bytes) == Some(a.content_offset)
                && a.content_offset < a.cartridge_bytes,
            "invalid saved Z80 cartridge boundary, repeatable profile or identity"
        );
        Ok(())
    }
    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        let a = &self.saved_z80;
        r.system == "gamegear"
            && r.adapter_id == "mesen2-live"
            && r.content.sha256.as_ref() == Some(&a.content_sha256)
            && r.content.bytes == u64::from(a.cartridge_bytes)
            && r.runtime_components_sha256.is_some()
            && r.execution_profile
                .as_ref()
                .is_some_and(|p| p.id == "mesen_sms_repeatable")
    }
    pub(super) fn check_dispatch(
        &self,
        class: &str,
        domain: &str,
        tick: u64,
        p: &Value,
    ) -> Result<()> {
        let a = &self.saved_z80;
        ensure!(
            class == OP
                && domain == CLOCK
                && tick == a.clock_tick
                && p["ordinal"] == 0
                && p["pc"] == a.pc
                && p["opcode_prefix"] == a.opcode
                && a.registers.iter().all(|(k, v)| p.get(k) == Some(v)),
            "first restored Z80 dispatch differs from saved registers or clock"
        );
        Ok(())
    }
    pub(super) fn matches_fences(&self, stream: &EventStreamReport, start: u64, end: u64) -> bool {
        let ([lo, hi], Some(first), Some(&count)) = (
            stream.save_fences.as_slice(),
            &stream.first_save_dispatch,
            stream.class_counts.get(OP),
        ) else {
            return false;
        };
        let a = &self.saved_z80;
        let span = |key: &str| {
            hi.payload[key]
                .as_u64()?
                .checked_sub(lo.payload[key].as_u64()?)
        };
        let pending = hi.payload["pending_m1"] == true;
        let fetch_tick = a.clock_tick.checked_add(4);
        let last = stream.last_mesen_save_dispatch;
        count > 0
            && start == u64::from(a.native_frame)
            && lo.frame == start
            && hi.frame.checked_add(1) == Some(end)
            && lo.sequence == 1
            && first.sequence
                == if stream.class_counts.contains_key("gg_controller_read_fence")
                    || stream
                        .class_counts
                        .contains_key("sms_controller_read_fence")
                {
                    3
                } else {
                    2
                }
            && hi.sequence.checked_add(2) == Some(stream.records)
            && first.sequence < hi.sequence
            && lo.clock.tick == a.clock_tick
            && hi.clock.tick >= fetch_tick.unwrap_or(u64::MAX)
            && lo.payload["closing"] == false
            && hi.payload["closing"] == true
            && lo.payload["pending_m1"] == false
            && lo.payload["ordinal"] == 0
            && hi.payload["ordinal"] == count
            && span("native_count") == Some(count)
            && span("primary_reads") == count.checked_sub(u64::from(pending))
            && (!pending
                || last.is_some_and(|(pc, tick)| {
                    hi.payload["pending_pc"] == pc && hi.payload["pending_tick"] == tick
                }))
            && [lo, hi].iter().all(|e| {
                e.class == FENCE
                    && e.clock.domain == CLOCK
                    && e.payload["epoch"] == first.payload["epoch"]
                    && e.payload["first_fetch_tick"].as_u64() == fetch_tick
                    && e.payload["opcode"] == a.opcode
                    && e.payload["content_offset"] == a.content_offset
                    && e.payload["save_sha256"] == a.save_sha256
                    && e.payload["content_sha256"] == a.content_sha256
                    && e.payload["save_bytes"] == a.save_bytes
                    && (e.payload["pending_m1"] == true
                        || (e.payload["pending_pc"] == 0 && e.payload["pending_tick"] == 0))
            })
    }
}
