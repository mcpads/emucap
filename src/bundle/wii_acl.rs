//! Emulated Wii Remote 1 data reports delivered to a guest IOS bulk-IN endpoint.
use super::recording_manifest::{ControllerPollReplay, EventClassIdentity, PollReplayFormat};

pub(crate) const PUBLICATION: &str = "dolphin_wii_acl_publication";
pub(crate) const FENCE: &str = "dolphin_wii_acl_fence";
pub(crate) const DIGITAL: u32 = 0x9f1f;

pub(crate) fn classes(saved: bool) -> [&'static str; 6] {
    let mut classes = super::gc_si::classes(saved);
    classes[4] = PUBLICATION;
    classes[5] = FENCE;
    classes
}

pub(crate) fn matches_profile(ids: &[EventClassIdentity], saved: bool) -> bool {
    ids.len() == 6
        && classes(saved)
            .iter()
            .all(|id| ids.iter().any(|c| c.id == *id))
}

pub(crate) fn saved_profile(
    ids: &[EventClassIdentity],
    plan: Option<&ControllerPollReplay>,
) -> bool {
    matches_profile(ids, true)
        && plan.is_none_or(|p| p.format == PollReplayFormat::WiiAclRemote1V1 && p.valid())
}

pub(crate) fn selected(r: &super::recording_manifest::RecordingRequest) -> bool {
    r.event_classes
        .iter()
        .any(|c| matches!(c.id.as_str(), PUBLICATION | FENCE))
        || r.poll_replay
            .as_ref()
            .is_some_and(|p| p.format == PollReplayFormat::WiiAclRemote1V1)
}

pub(crate) fn valid_scope(
    r: &super::recording_manifest::RecordingRequest,
    origin: super::recording_manifest::RecordingOrigin,
) -> bool {
    use super::{recording_manifest::RecordingOrigin, save_start::InstructionBoundary};
    let saved = match (origin, r.save_start.as_ref().map(|s| &s.alignment)) {
        (RecordingOrigin::NextFrameBoundary, None) => false,
        (RecordingOrigin::ExternalSaveAlignment, Some(InstructionBoundary::DolphinPpc(b)))
            if b.system == "wii" && b.wii_acl_queue.is_some() =>
        {
            true
        }
        _ => return false,
    };
    matches_profile(&r.event_classes, saved)
        && r.poll_replay
            .as_ref()
            .is_none_or(|p| p.format == PollReplayFormat::WiiAclRemote1V1 && p.valid())
        && r.initial_state.is_none()
        && r.input_movie.is_none()
        && r.warmup_frames == 0
        && (1..=super::instruction_block::MAX_FRAMES).contains(&r.frames)
        && r.event_filters.is_empty()
        && r.event_arming.is_empty()
        && r.start_on.is_none()
        && r.stop_on.is_none()
}

pub(crate) const CLOCK: &str = "dolphin.wii_ios_acl_delivery";
pub(crate) const DOMAIN: &[u8] = b"emucap-wii-remote1-acl-fields-v1\0";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Delivery {
    pub epoch: u64,
    pub index: u64,
    pub next_cpu_ordinal: u64,
    pub source_epoch: u64,
    pub source_ordinal: u64,
    pub source_tick: u64,
    pub inherited: bool,
    pub queued: bool,
    pub handle: u16,
    pub cid: u16,
    pub report_id: u8,
    pub guest_address: u32,
    pub ios_request_address: u32,
    pub endpoint: u8,
    pub native_report_hex: String,
    pub applied_report_hex: String,
    pub replayed: bool,
    pub supplied_word: u32,
}

impl Delivery {
    pub(super) fn validate(
        &self,
        tick: u64,
        entry: Option<&super::recording_manifest::ControllerPollWord>,
    ) -> anyhow::Result<()> {
        use anyhow::{ensure, Context};
        let len = super::wii_acl_queue::report_data_bytes(self.report_id)
            .context("unexpected HID input report")?
            + 2;
        ensure!(
            self.source_epoch > 0
                && (self.inherited || self.source_epoch == self.epoch)
                && (!self.inherited || self.queued)
                && self.source_tick <= tick
                && self.endpoint == 0x82
                && self.cid >= 0x40
                && self.handle == 0x100
                && self.guest_address.checked_add((len + 7) as u32).is_some()
                && super::dolphin_save_boundary::lower_hex(&self.native_report_hex, len)
                && super::dolphin_save_boundary::lower_hex(&self.applied_report_hex, len),
            "invalid IOS delivery coordinates or Wii Remote report length"
        );
        let mut expected = hex::decode(&self.native_report_hex)?;
        ensure!(
            expected[..2] == [0xa1, self.report_id],
            "unexpected HID report header"
        );
        if let Some(word) = entry {
            ensure!(
                self.replayed
                    && word.selector == u16::from(self.report_id)
                    && self.supplied_word & !DIGITAL == 0
                    && word.controller_word == self.supplied_word,
                "Wii Remote report differs from replay entry"
            );
            let buttons = u16::from_le_bytes([expected[2], expected[3]]);
            expected[2..4].copy_from_slice(
                &((buttons & !(DIGITAL as u16)) | self.supplied_word as u16).to_le_bytes(),
            );
        } else {
            ensure!(
                !self.replayed && self.supplied_word == 0,
                "unsolicited Wii Remote replay"
            );
        }
        ensure!(
            hex::encode(expected) == self.applied_report_hex,
            "Wii Remote report bytes or protected bits differ"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Counts {
    pub immediate: u64,
    pub queued: u64,
    pub next_source_ordinal: u64,
    pub pending: u64,
    pub dropped: u64,
}
impl Counts {
    pub(super) fn validate_end(self, end: Self, delivered: u64) -> anyhow::Result<()> {
        use anyhow::{ensure, Context};
        let generated = end
            .next_source_ordinal
            .checked_sub(self.next_source_ordinal)
            .context("Wii Remote source ordinal regressed")?;
        ensure!(
            self.pending <= 100
                && end.pending <= 100
                && self.dropped == end.dropped
                && u128::from(self.pending) + u128::from(generated)
                    == u128::from(delivered) + u128::from(end.pending),
            "IOS delivery, generated, dropped or pending counts differ"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Interval {
    pub first: Counts,
    pub end: Counts,
}

#[cfg(test)]
#[path = "wii_acl_tests.rs"]
mod tests;
