//! Architectural state at an actual pure-interpreter R4300 opcode fetch.
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const MAX_NATIVE_STATE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct R4300Boundary {
    pub content_sha256: String,
    pub ordinal: u64,
    pub tick: u64,
    pub pc: u32,
    pub physical_address: u32,
    pub opcode: u32,
    pub delay_slot: bool,
    pub gpr: [u64; 32],
    pub hi: u64,
    pub lo: u64,
    pub cp0: [u32; 32],
    pub fpr: [u64; 32],
    pub fcr0: u32,
    pub fcr31: u32,
    pub llbit: bool,
}
impl R4300Boundary {
    pub fn from_dispatch(content_sha256: &str, tick: u64, p: &Value) -> Result<Self> {
        let word = |k: &str| {
            p[k].as_u64()
                .with_context(|| format!("missing R4300 field {k}"))
        };
        let flag = |k: &str| {
            p[k].as_bool()
                .with_context(|| format!("missing R4300 flag {k}"))
        };
        let mut gpr = [0; 32];
        let mut cp0 = [0; 32];
        let mut fpr = [0; 32];
        for i in 0..32 {
            gpr[i] = word(&format!("r{i}"))?;
            cp0[i] = u32::try_from(word(&format!("cp0_{i}"))?)?;
            fpr[i] = word(&format!("f{i}"))?;
        }
        Ok(Self {
            content_sha256: content_sha256.into(),
            ordinal: word("ordinal")?,
            tick,
            pc: word("pc")?.try_into()?,
            physical_address: word("physical_address")?.try_into()?,
            opcode: word("opcode")?.try_into()?,
            delay_slot: flag("delay_slot")?,
            gpr,
            hi: word("hi")?,
            lo: word("lo")?,
            cp0,
            fpr,
            fcr0: word("fcr0")?.try_into()?,
            fcr31: word("fcr31")?.try_into()?,
            llbit: flag("llbit")?,
        })
    }
    pub fn validate(&self, frames: u64) -> Result<()> {
        ensure!(
            frames <= 1 && (frames != 0 || self.ordinal == 0),
            "R4300 restore starts at native ordinal zero or after one declared rendered frame"
        );
        ensure!(
            self.content_sha256.len() == 64
                && self
                    .content_sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid R4300 cartridge SHA-256"
        );
        ensure!(
            self.gpr[0] == 0 && self.pc & 3 == 0 && self.physical_address & 3 == 0,
            "invalid R4300 opcode boundary"
        );
        Ok(())
    }
}
