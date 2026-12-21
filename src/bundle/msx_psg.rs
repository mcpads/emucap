//! MSX PSG register 14 supplies six joystick pins from the connector selected by register 15.
use super::recording_manifest::{ControllerPollReplay, EventClassIdentity, PollReplayFormat};

pub(crate) const READ: &str = "msx_psg_read";
pub(crate) const FENCE: &str = "msx_psg_read_fence";
pub(crate) const CLOCK: &str = "openmsx.active_cpu_emutime";
pub(crate) const CLASSES: [&str; 6] = [
    "frame_boundary",
    "frame_completed",
    super::msx_save_boundary::INSTRUCTION,
    super::msx_save_boundary::FENCE,
    READ,
    FENCE,
];

pub(crate) fn selected(classes: &[EventClassIdentity]) -> bool {
    classes.len() == CLASSES.len() && CLASSES.iter().all(|id| classes.iter().any(|c| c.id == *id))
}
pub(crate) fn valid_plan(plan: Option<&ControllerPollReplay>) -> bool {
    plan.is_none_or(|p| p.format == PollReplayFormat::MsxPsgV1 && p.valid())
}

// Bits 7:6 include cassette, keyboard layout and any high connector lines.
// Ren-Sha Turbo may also drive bit 4 high after the six replayable pins.
pub(crate) fn valid_sample(
    address: u64,
    selector: u64,
    pins: u64,
    word: u64,
    fixed: u64,
    response: u64,
) -> bool {
    address <= 0xffff
        && address & 255 == 0xa2
        && selector < 2
        && pins <= 255
        && word < 64
        && fixed & !0xd0 == 0
        && fixed & (pins & 0xc0) == pins & 0xc0
        && response == word | fixed
}
