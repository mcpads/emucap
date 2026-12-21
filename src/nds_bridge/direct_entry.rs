//! Direct cartridge boot, after both native prefetches and before any dispatch.
use super::dispatch::Position;
use super::*;
use crate::live::dispatch_recording::{self as archive, Profile};

pub(super) const FENCE: &str = "nds_scheduler_launch_fence";
pub(super) const PROFILE: Profile = Profile {
    opcode: "nds_scheduler_instruction",
    fence: FENCE,
    clock: "desmume.dispatch_order",
    page: 256,
    rows: 1_200_000,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Entry {
    pub position: Position,
    // The native tuple contains the prefetch PC, opcode and byte width.
    pub fetch: [[u32; 3]; 2],
}

impl Entry {
    pub(super) fn parse(raw: &str) -> archive::Result<Self> {
        let values: Vec<_> = raw.split_ascii_whitespace().collect();
        if values.len() != 13 {
            return Err(archive::protocol(
                "missing direct boot entry on one or both DS CPUs",
            ));
        }
        let (position, _) = Position::parse(&values[..7].join(" "), false)?;
        if position.frame != 0 || position.global != 0 || position.epoch == 0 {
            return Err(archive::protocol(
                "direct DS boot coordinates already advanced",
            ));
        }
        let mut fetch = [[0; 3]; 2];
        for (cpu, words) in values[7..].as_chunks::<3>().0.iter().enumerate() {
            for (dst, word) in fetch[cpu].iter_mut().zip(words) {
                *dst = word.parse::<u32>().map_err(archive::protocol)?;
            }
            let [pc, opcode, width] = fetch[cpu];
            if !matches!(width, 2 | 4)
                || !pc.is_multiple_of(width)
                || (width == 2 && opcode > 65535)
            {
                return Err(archive::protocol("invalid DS boot opcode, PC or mode"));
            }
        }
        Ok(Self { position, fetch })
    }

    pub(super) fn add_fence_fields(&self, payload: &mut Value) {
        for (cpu, [pc, opcode, width]) in ["arm9", "arm7"].iter().zip(self.fetch) {
            payload[format!("{cpu}_entry_pc")] = json!(pc);
            payload[format!("{cpu}_entry_opcode")] = json!(opcode);
            payload[format!("{cpu}_entry_width")] = json!(width);
        }
    }
    pub(super) fn advertise(&self, result: &mut Value, fixed_rtc: bool) {
        let mut start = json!({"controlled":true,"boundary":"pre_first_instruction",
            "boot":"direct_cartridge","clock_epoch":self.position.epoch,"global_ordinal":0});
        self.add_fence_fields(&mut start);
        if fixed_rtc {
            let clock = crate::launch::desmume_nds::fixed_rtc_profile();
            start["execution_profile"] = json!(clock.id);
            start["conditions_sha256"] = json!(clock.conditions_sha256);
        }
        result["launch_start"] = start;
        result["host_features"] = json!(["controlled_start"]);
    }
}
