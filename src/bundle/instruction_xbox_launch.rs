use super::*;
impl DispatchInterval {
    pub(super) fn observe_xbox_fence(
        &mut self,
        event: &EventEnvelope,
        scope: &TraceScope,
        closing: bool,
        ordinal: u64,
        epoch: u64,
    ) -> Result<()> {
        if scope.profile.fence == Some(crate::bundle::xbox_launch::FENCE) {
            let proof = event.payload["boot_proof"]
                .as_str()
                .context("missing Xbox firmware proof")?;
            let reset = crate::bundle::xbox_launch::reset_bytes(
                proof,
                scope
                    .xbox_firmware
                    .as_deref()
                    .context("missing Xbox firmware identity")?,
            )?;
            if closing {
                ensure!(
                    self.launch_first_seen && self.xbox_reset == Some(reset),
                    "Xbox launch has no verified first decode or changed firmware"
                );
            } else {
                ensure!(
                    event.frame == 0 && ordinal == 0 && event.clock.tick == 0 && epoch > 0,
                    "invalid virgin Xbox launch coordinates"
                );
                self.xbox_reset = Some(reset);
            }
        }
        Ok(())
    }
    pub(super) fn observe_xbox_first(&mut self, event: &EventEnvelope, ordinal: u64) -> Result<()> {
        if let Some(reset) = self.xbox_reset.filter(|_| !self.launch_first_seen) {
            ensure!(
                event.frame == 0 && ordinal == 0,
                "Xbox reset decode outside initial field"
            );
            crate::bundle::xbox_launch::check_first(
                &hex::decode(
                    event.payload["block_hex"]
                        .as_str()
                        .context("missing Xbox first block")?,
                )?,
                &reset,
            )?;
            self.launch_first_seen = true;
        }
        Ok(())
    }
}
