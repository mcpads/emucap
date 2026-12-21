//! Check the first archived instruction against its selected native entry fence.
use super::*;

impl DispatchInterval {
    pub(super) fn check_first_dispatch(
        &mut self,
        event: &EventEnvelope,
        scope: &TraceScope,
        ordinal: u64,
    ) -> Result<()> {
        if self.launch_first_seen {
            return Ok(());
        }
        if scope.profile.cpu == "rsp" && scope.origin == RecordingOrigin::LaunchFirstInstruction {
            r4300_entry::check_rsp_power_on(event, ordinal)?;
            self.launch_first_seen = true;
            return Ok(());
        }
        if let Some(entry) = &self.ps2_entry {
            entry.check_first(event)?;
            self.launch_first_seen = true;
            return Ok(());
        }
        if scope.profile.fence == Some("msx_z80_reset_fence") {
            crate::bundle::msx_fetch::check_reset_dispatch(event, ordinal)?;
            self.launch_first_seen = true;
        }
        if let Some(pc) = self.launch_pc {
            if scope.profile.fence == Some("dolphin_ppc_launch_fence") {
                let block = event.payload["block_hex"]
                    .as_str()
                    .context("missing first Dolphin block")?;
                let raw = hex::decode(block.get(48..56).context("missing first EIB1 PC")?)?;
                ensure!(
                    ordinal == 0 && u32::from_le_bytes(raw.try_into().unwrap()) as u64 == pc,
                    "Dolphin guest first PC differs from boot entry"
                );
            } else if scope.profile.fence == Some(crate::bundle::neogeo_cold::FENCE) {
                crate::bundle::neogeo_cold::check_first(event, ordinal, pc, self.neo_cold_sp)?;
            } else if scope.profile.fence == Some(crate::bundle::np2kai_launch::FENCE) {
                crate::bundle::np2kai_launch::check_first(event)?;
            } else if scope.profile.fence == Some(crate::bundle::dc_maple::ELF_FENCE) {
                ensure!(
                    ordinal == 0
                        && number(event, "pc")? == pc
                        && number(event, "slot_kind")? == 0
                        && self
                            .start_position
                            .is_some_and(|p| p.tick == event.clock.tick)
                        && self.launch_opcode == Some(number(event, "opcode")?),
                    "first SH-4 dispatch differs from native ELF entry"
                );
            } else if let Some(opcode) = self.launch_opcode {
                r4300_entry::check_launch(event, ordinal, pc, opcode)?;
            } else {
                ensure!(
                    ordinal == 0 && event.clock.tick == 0 && number(event, "pc")? == pc,
                    "first dispatch differs from the observed boot PC or clock"
                );
            }
            self.launch_first_seen = true;
        }
        Ok(())
    }
}
