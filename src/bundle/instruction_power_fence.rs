//! Independently checked coprocessor activity at the ends of a recording window.
use anyhow::{ensure, Context, Result};

use super::{number, DispatchInterval, EventEnvelope, RecordingOrigin, TraceScope};

impl DispatchInterval {
    pub(super) fn observe_power_fence(
        &mut self,
        event: &EventEnvelope,
        scope: &TraceScope,
        closing: bool,
        ordinal: u64,
    ) -> Result<()> {
        if scope.profile.fence == Some("saturn_slave_instruction_fence") {
            let enables = number(event, "enables")?;
            let disables = number(event, "disables")?;
            let enabled = event.payload["enabled"]
                .as_bool()
                .context("missing slave enable latch")?;
            if closing {
                let (was_enabled, start_enables, start_disables) =
                    self.slave_open_power.context("missing slave power fence")?;
                let ons = enables
                    .checked_sub(start_enables)
                    .context("slave enable count regressed")?;
                let offs = disables
                    .checked_sub(start_disables)
                    .context("slave disable count regressed")?;
                ensure!(
                    i128::from(ons) - i128::from(offs)
                        == i128::from(enabled) - i128::from(was_enabled),
                    "slave power transitions disagree with enable latch"
                );
                if !was_enabled && ons == 0 {
                    let open = self
                        .start_position
                        .as_ref()
                        .context("missing slave clock origin")?;
                    ensure!(
                        open.tick == event.clock.tick && ordinal == open.ordinal,
                        "disabled slave executed or advanced"
                    );
                }
            } else {
                self.slave_open_power = Some((enabled, enables, disables));
            }
        }
        if matches!(
            scope.profile.fence,
            Some(
                "md_z80_instruction_fence"
                    | "ngp_z80_instruction_fence"
                    | "neogeo_z80_instruction_fence"
            )
        ) {
            let ngp = scope.profile.fence == Some("ngp_z80_instruction_fence");
            let neo = scope.profile.fence == Some("neogeo_z80_instruction_fence");
            let counts = [
                number(event, "halt_refreshes")?,
                number(event, "irq_entries")?,
                if ngp || neo {
                    number(event, "nmi_entries")?
                } else {
                    0
                },
                if neo {
                    number(event, "resets")?
                } else if ngp {
                    number(event, "chip_resets")?
                } else {
                    0
                },
            ];
            if closing {
                let open = self
                    .sound_z80_open_counts
                    .context("missing sound Z80 opening counters")?;
                ensure!(
                    counts.iter().zip(open).all(|(new, old)| *new >= old),
                    "sound Z80 activity counters decreased"
                );
            } else {
                if scope.origin == RecordingOrigin::ResetRelease {
                    // NGP HLE reset writes all system I/O bytes, including
                    // 0xb9 (disable/reset) then 0xba (synchronous NMI).
                    let reset_position = if ngp {
                        counts == [0, 0, 1, 1]
                            && event.clock.tick == 17
                            && event.payload["enabled"] == false
                            && event.payload["halted"] == false
                    } else {
                        counts == [0; 4]
                            && event.clock.tick == 0
                            && event.payload["reset_asserted"] == true
                    };
                    ensure!(reset_position, "unexpected sound Z80 console reset opening");
                }
                self.sound_z80_open_counts = Some(counts);
            }
        }
        Ok(())
    }
}
