//! Recreate the V810 producer's window digest from the serviced words and prestate.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

pub(super) const ROW: &str = "pcfx_v810_program_instruction";
pub(super) const FENCE: &str = "pcfx_v810_program_fence";

#[derive(Default)]
pub(super) struct Observed {
    rows: u64,
    halfwords: u64,
    digest: Sha256,
}

impl Observed {
    pub(super) fn observe(&mut self, event: &EventEnvelope) -> Result<()> {
        if event.class == FENCE {
            ensure!(
                number(event, "program_rows")? == self.rows
                    && number(event, "program_halfwords")? == self.halfwords
                    && event.payload["native_program_sha256"].as_str()
                        == Some(hex::encode(self.digest.clone().finalize()).as_str()),
                "V810 native program count or digest differs"
            );
            return Ok(());
        }
        let pc = u32::try_from(number(event, "pc")?)?;
        let opcode = u16::try_from(number(event, "opcode")?)?;
        let width = u8::try_from(number(event, "program_bytes")?)?;
        let extension = u16::try_from(number(event, "extension")?)?;
        ensure!(
            pc & 1 == 0 && matches!(width, 2 | 4) && (width == 4 || extension == 0),
            "invalid serviced V810 instruction"
        );
        self.digest.update(number(event, "ordinal")?.to_le_bytes());
        self.digest.update(event.clock.tick.to_le_bytes());
        self.digest.update(pc.to_le_bytes());
        self.digest.update(opcode.to_le_bytes());
        self.digest.update([width]);
        self.digest.update(extension.to_le_bytes());
        self.digest.update([event.payload["accurate"]
            .as_bool()
            .context("missing V810 mode")? as u8]);
        for index in 0..32 {
            self.digest
                .update(u32::try_from(number(event, &format!("r{index}"))?)?.to_le_bytes());
        }
        for name in [
            "eipc", "eipsw", "fepc", "fepsw", "ecr", "psw", "pir", "tkcw", "chcw", "addtre",
        ] {
            self.digest
                .update(u32::try_from(number(event, name)?)?.to_le_bytes());
        }
        self.rows += 1;
        self.halfwords += u64::from(width / 2);
        Ok(())
    }
}
