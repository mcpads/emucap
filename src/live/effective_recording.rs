//! Resolve the recording surface for the current managed hardware configuration.
use super::link::{EmulatorLink, LinkError};
use super::recording_capability::{RecordingCapability, RecordingCapabilityOrigin};

pub(super) fn observe(
    link: &mut dyn EmulatorLink,
) -> Result<Option<RecordingCapability>, LinkError> {
    if !link.capabilities().live_recording() {
        return Ok(link.capabilities().recording.clone());
    }
    let status = link.call("status", serde_json::json!({}))?;
    link.capabilities().recording_at_status(&status)
}

impl super::link::Capabilities {
    fn live_recording(&self) -> bool {
        matches!(
            self.identity.adapter.as_deref(),
            Some("dolphin-native" | "pcsx2-rust-pine")
        ) && self
            .identity
            .host_features
            .iter()
            .any(|f| f == "effective_recording_capability")
    }

    /// Reconcile the observed pad topology with the profiles available to this launch.
    pub fn recording_at_status(
        &self,
        status: &serde_json::Value,
    ) -> Result<Option<RecordingCapability>, super::link::LinkError> {
        use super::dispatch_recording::{
            dolphin_capability, dolphin_gc_si_capability, dolphin_wii_acl_capability,
        };
        use super::link::LinkError;
        if !self.live_recording() {
            return Ok(self.recording.clone());
        }
        let value = status
            .get("effective_recording_capability")
            .ok_or_else(|| {
                LinkError::Protocol("Dolphin omitted its effective recording capability".into())
            })?;
        if value.is_null() {
            return Ok(None);
        }
        let current: RecordingCapability = serde_json::from_value(value.clone()).map_err(|e| {
            LinkError::Protocol(format!("invalid effective Dolphin capability: {e}"))
        })?;
        let initial = self
            .recording
            .as_ref()
            .ok_or_else(|| LinkError::Protocol("Dolphin recording is missing at attach".into()))?;
        if initial == &current {
            return Ok(Some(current));
        }
        if self.identity.adapter.as_deref() == Some("pcsx2-rust-pine") {
            use crate::bundle::{pcsx2_sio2 as pad, recording_manifest::PollReplayFormat};
            let bios = initial
                .event_classes
                .iter()
                .any(|c| c.id == crate::bundle::ps2_elf_entry::BIOS_FENCE);
            let entry = bios
                || initial
                    .event_classes
                    .iter()
                    .any(|c| c.id == crate::bundle::ps2_elf_entry::FENCE);
            let secondary = initial
                .event_classes
                .iter()
                .find_map(|c| match c.id.as_str() {
                    "ps2_iop_instruction_block" => Some(crate::launch::pcsx2::Secondary::Iop),
                    "ps2_vu0_micro_block" => Some(crate::launch::pcsx2::Secondary::Vu0),
                    "ps2_vu1_micro_block" => Some(crate::launch::pcsx2::Secondary::Vu1),
                    _ => None,
                });
            let cpu = crate::pcsx2_bridge::recording::capability_for_engines(
                true,
                entry,
                bios,
                secondary,
                initial
                    .event_classes
                    .iter()
                    .any(|c| c.id == "ps2_sif_fifo_word"),
            )
            .map_err(|e| LinkError::Protocol(e.to_string()))?;
            let enhanced = super::dispatch_recording::input_capability(
                &cpu,
                [pad::READ, pad::FENCE],
                PollReplayFormat::Pcsx2Sio2V1,
            )
            .map_err(|e| LinkError::Protocol(e.to_string()))?;
            if (initial == &cpu && current == enhanced) || (initial == &enhanced && current == cpu)
            {
                return Ok(Some(current));
            }
            return Err(LinkError::Protocol(
                "effective SIO2 recording differs from qualified profiles".into(),
            ));
        }
        let entry = initial
            .origins
            .contains(&RecordingCapabilityOrigin::LaunchFirstInstruction);
        let cpu =
            dolphin_capability(entry, true).map_err(|e| LinkError::Protocol(e.to_string()))?;
        let pad = match self.identity.system.as_deref() {
            Some("gamecube") => Some(dolphin_gc_si_capability(&cpu)),
            Some("wii")
                if self
                    .identity
                    .host_features
                    .iter()
                    .any(|f| f == "wii_acl_recording") =>
            {
                Some(dolphin_wii_acl_capability(&cpu))
            }
            _ => None,
        };
        if let Some(pad) = pad {
            let pad = pad.map_err(|e| LinkError::Protocol(e.to_string()))?;
            if (initial == &cpu && current == pad) || (initial == &pad && current == cpu) {
                return Ok(Some(current));
            }
        }
        Err(LinkError::Protocol(
            "effective Dolphin capability differs from its qualified profiles".into(),
        ))
    }
}
