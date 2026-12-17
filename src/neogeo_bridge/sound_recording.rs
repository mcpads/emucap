//! First successful architectural M1 fetch on the Neo Geo audio CPU.
use super::*;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use std::time::Instant;

pub(super) const PROFILE: Profile = Profile {
    opcode: "neogeo_z80_instruction",
    fence: "neogeo_z80_instruction_fence",
    clock: "mame.device_execute",
    page: 256,
    rows: 131072,
};
pub(super) struct Sound<'a, G: GdbTransport> {
    pub host: &'a mut NeoGeoBridge<G>,
    pub endpoint: Option<(Fence, [u64; 7])>,
}
impl<G: GdbTransport> Sound<'_, G> {
    fn command(&mut self, command: &str, args: &str) -> archive::Result<String> {
        self.host
            .recording_packet(&format!("neoz80trace{command}"), args)
            .map_err(archive::protocol)
    }
    fn sample(&mut self, fence: Fence) -> archive::Result<()> {
        let raw = self.command("status", "")?;
        let values = raw
            .split_whitespace()
            .map(|v| v.parse::<u64>())
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(archive::protocol)?;
        let values: [u64; 7] = values
            .try_into()
            .map_err(|_| archive::protocol("invalid native Z80 status shape"))?;
        if values[4..].iter().any(|v| *v > 1) {
            return Err(archive::protocol("invalid Z80 halt/reset flags"));
        }
        self.endpoint = Some((fence, values));
        Ok(())
    }
}
impl<G: GdbTransport> Source<61> for Sound<'_, G> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn frame(&mut self) -> archive::Result<u64> {
        self.host.frame()
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let raw = self.command("position", "")?;
        if raw == "OFF_FENCE" {
            Ok(None)
        } else {
            Ok(Some(archive::position(&raw, false)?.0))
        }
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let raw = self.command("start", &format!("{},{}", open.frame, PROFILE.rows))?;
        let fence = archive::position(&raw, false)?.0;
        self.sample(fence)?;
        Ok(fence)
    }
    fn step(&mut self) -> archive::Result<()> {
        Source::<96>::step(self.host)
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let raw = self.command("finish", "")?;
        if raw == "TRACE_LOST" {
            return Err(archive::Error::Loss(
                "native Neo Geo Z80 interval incomplete".into(),
            ));
        }
        let (fence, n) = archive::position(&raw, true)?;
        self.sample(fence)?;
        Ok((fence, n))
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        let (_, s) = self
            .endpoint
            .filter(|e| e.0 == f)
            .ok_or_else(|| archive::protocol("missing parked Z80 status"))?;
        Ok(
            json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing,"halt_refreshes":s[0],
                  "irq_entries":s[1],"nmi_entries":s[2],"resets":s[3],"external_halt":s[4]!=0,
                  "external_reset":s[5]!=0,"instruction_halt":s[6]!=0}),
        )
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        hex::decode(self.command("part", &format!("{offset},{count}"))?).map_err(archive::protocol)
    }
    fn decode(row: &[u8; 61], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        let u16_at = |i| u16::from_le_bytes(row[i..i + 2].try_into().unwrap());
        let u64_at = |i| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
        if u64_at(0) != ordinal || row[45] > 2 || row[46] > 1 || row[47] > 1 {
            return Err(archive::protocol("invalid native Z80 ordinal or state"));
        }
        let mut payload = json!({"ordinal":ordinal,"epoch":epoch,"pc":u16_at(16),"opcode":row[18],
        "i":row[43],"r":row[44],"im":row[45],"iff1":row[46]!=0,"iff2":row[47]!=0,"q":row[48],"qt":row[49],
        "map_kind":row[50],"map_offset":u32::from_le_bytes(row[51..55].try_into().unwrap()),"bank_main":u16_at(55),
        "bank_f000":row[57],"bank_e000":row[58],"bank_c000":row[59],"bank_8000":row[60]});
        for (index, name) in "af bc de hl af2 bc2 de2 hl2 ix iy sp wz"
            .split_whitespace()
            .enumerate()
        {
            payload[name] = json!(u16_at(19 + 2 * index));
        }
        Ok((u64_at(8), payload))
    }
    fn clear(&mut self) -> archive::Result<()> {
        self.host.release_native_trace("neoz80traceclear")
    }
    fn set_deadline(&mut self, deadline: Instant) {
        self.host.recording_deadline = Some(deadline);
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.host.cleanup_native_trace("neoz80traceclear")
    }
}
