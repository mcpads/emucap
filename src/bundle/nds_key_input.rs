//! DS keypad register bus transactions. Word reads retain accompanying KEYCNT/RCNT bits.
pub(crate) const READ: &str = "nds_key_read_with_cpu";
pub(crate) const FENCE: &str = "nds_key_read_fence";
pub(crate) const CLOCK: &str = "desmume.dispatch_order";

pub(crate) fn selector_mask(cpu: u64, address: u64, width: u64) -> Option<(u64, u32)> {
    if cpu > 1
        || !matches!(width, 1 | 2 | 4)
        || !address.is_multiple_of(width)
        || !(0x04000130..=0x04000137).contains(&address)
    {
        return None;
    }
    let mut selected = false;
    let mut mask = 0u32;
    for i in 0..width {
        let bits = match address + i {
            0x04000130 => 255,
            0x04000131 => 3,
            0x04000136 if cpu == 1 => 3,
            0x04000137 if cpu == 1 => 0,
            _ => continue,
        };
        selected = true;
        mask |= bits << (8 * i);
    }
    selected.then_some(((cpu << 8) | (width << 4) | (address & 7), mask))
}

pub(crate) const CLASSES: [&str; 6] = [
    "frame_boundary",
    "frame_completed",
    super::nds_save_boundary::OP,
    super::nds_save_boundary::FENCE,
    READ,
    FENCE,
];

pub(crate) fn selector_parts(selector: u16, word: u32) -> Option<(u64, u64, u64)> {
    let s = u64::from(selector);
    let (cpu, address, width) = (s >> 8, 0x04000130 + (s & 7), (s >> 4) & 15);
    (selector_mask(cpu, address, width)?.0 == s
        && (width == 4 || u64::from(word) < (1u64 << (width * 8))))
        .then_some((cpu, address, width))
}

pub(crate) fn valid_plan(
    plan: Option<&super::recording_manifest::ControllerPollReplay>,
    keys: bool,
) -> bool {
    plan.is_none_or(|p| {
        keys && p.format == super::recording_manifest::PollReplayFormat::NdsKeyV1 && p.valid()
    })
}
