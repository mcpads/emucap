//! Two pages from the same sealed scalar field, zipped by native row index.
use super::{recording, GdbTransport, NeoGeoBridge};
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use serde_json::Value;
use std::time::Instant;

pub(super) const PROFILE: Profile = Profile {
    opcode: crate::bundle::neogeo_m68k_dispatch::WORDS,
    ..recording::PROFILE
};
pub(super) const BRANCH: Profile = Profile {
    opcode: crate::bundle::neogeo_m68k_dispatch::BRANCH,
    ..recording::PROFILE
};
pub(super) struct Words<'a, G, const EXTENDED: bool>(pub(super) &'a mut NeoGeoBridge<G>);
impl<G: GdbTransport, const EXTENDED: bool> Source<100> for Words<'_, G, EXTENDED> {
    fn profile() -> &'static Profile {
        if EXTENDED {
            &BRANCH
        } else {
            &PROFILE
        }
    }
    fn frame(&mut self) -> archive::Result<u64> {
        self.0.frame()
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let raw = self
            .0
            .recording_packet("m68ktraceposition", "")
            .map_err(archive::protocol)?;
        if raw == "OFF_FENCE" {
            Ok(None)
        } else {
            Ok(Some(archive::position(&raw, false)?.0))
        }
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let raw = self
            .0
            .recording_packet(
                if EXTENDED {
                    "m68ktracewordbranchstart"
                } else {
                    "m68ktracewordstart"
                },
                &format!("{},{}", open.frame, PROFILE.rows),
            )
            .map_err(archive::protocol)?;
        Ok(archive::position(&raw, false)?.0)
    }
    fn step(&mut self) -> archive::Result<()> {
        <NeoGeoBridge<G> as Source<96>>::step(self.0)
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        self.0.finish()
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let base = self.0.page(offset, count)?;
        let side = self
            .0
            .recording_packet("m68ktracewordpart", &format!("{offset},{count}"))
            .map_err(archive::protocol)?;
        if count > PROFILE.page
            || base.len() != count as usize * 96
            || side.len() != count as usize * 5
            || !side.is_ascii()
        {
            return Err(archive::protocol(
                "incomplete consumed-word pair of native pages",
            ));
        }
        let mut bytes = Vec::with_capacity(count as usize * 100);
        for (row, word) in base
            .as_chunks::<96>()
            .0
            .iter()
            .zip(side.as_bytes().as_chunks::<5>().0)
        {
            let value =
                u32::from_str_radix(std::str::from_utf8(word).map_err(archive::protocol)?, 16)
                    .map_err(archive::protocol)?;
            bytes.extend_from_slice(row);
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        Ok(bytes)
    }
    fn decode(row: &[u8; 100], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        let (tick, mut payload) =
            <NeoGeoBridge<G> as Source<96>>::decode(row[..96].try_into().unwrap(), epoch, ordinal)?;
        let value = u32::from_le_bytes(row[96..].try_into().unwrap());
        let op = payload["opcode"].as_u64().unwrap();
        if EXTENDED {
            let partial = value & 0x20000 != 0;
            let extension = value & !0x20000;
            if !crate::bundle::neogeo_m68k_dispatch::valid_branch_word(
                op,
                extension.into(),
                partial,
            ) {
                return Err(archive::protocol("missing or unexpected native branch use"));
            }
            payload["branch_extension"] = extension.into();
            payload["partial_operand"] = partial.into();
            return Ok((tick, payload));
        }
        let qualified = crate::bundle::neogeo_m68k_dispatch::has_bcc_word(op);
        if value > 65536 || qualified != (value != 65536) {
            return Err(archive::protocol("missing or unexpected native branch use"));
        }
        payload["bcc_extension"] = value.into();
        Ok((tick, payload))
    }
    fn clear(&mut self) -> archive::Result<()> {
        self.0.clear()
    }
    fn set_deadline(&mut self, t: Instant) {
        self.0.set_deadline(t)
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.0.cleanup()
    }
}
