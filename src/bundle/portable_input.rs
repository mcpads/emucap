//! Profiles for verified guest input reads sharing the Mesen CPU's native clock.
pub(super) struct Profile {
    pub joint: &'static str,
    pub fence: &'static str,
    pub cpu: &'static str,
    pub format: &'static str,
    pub interval_hash_domain: &'static [u8],
    pub campaign_hash_domain: &'static [u8],
    pub valid_selector: fn(u64, u64) -> bool,
    pub accepts_system: fn(&str) -> bool,
}

pub(super) const GB: Profile = Profile {
    joint: "gb_p1_read_with_cpu",
    fence: "gb_p1_read_fence",
    cpu: "gb_sm83_dispatch",
    format: "emucap-gb-p1-reads-1",
    interval_hash_domain: b"emucap-gb-p1-with-sm83-v1\0",
    campaign_hash_domain: b"emucap-gb-campaign-p1-v1\0",
    valid_selector: |s, word| s == (0xff00 | (word & 0x30)),
    accepts_system: |s| matches!(s, "gb" | "gbc"),
};

pub(super) const GBA: Profile = Profile {
    joint: "gba_keyinput_read_with_cpu",
    fence: "gba_keyinput_read_fence",
    cpu: "gba_arm7tdmi_dispatch",
    format: "emucap-gba-keyinput-reads-1",
    interval_hash_domain: b"emucap-gba-keyinput-with-arm7-v1\0",
    campaign_hash_domain: b"emucap-gba-campaign-keyinput-v1\0",
    valid_selector: |s, _| matches!(s, 0x130 | 0x131),
    accepts_system: |s| s == "gba",
};

pub(super) const NES: Profile = Profile {
    joint: "nes_controller_latch_with_cpu",
    fence: "nes_controller_latch_fence",
    cpu: "nes_rp2a03_dispatch",
    format: "emucap-nes-controller-latches-1",
    interval_hash_domain: b"emucap-nes-port0-latch-with-rp2a03-v1\0",
    campaign_hash_domain: b"emucap-nes-campaign-port0-latch-v1\0",
    valid_selector: |s, _| s == 0x4016,
    accepts_system: |s| s == "nes",
};

const PROFILES: &[Profile] = &[
    NES,
    GB,
    GBA,
    Profile {
        joint: "gg_controller_read_with_cpu",
        fence: "gg_controller_read_fence",
        cpu: "sms_z80_dispatch",
        format: "emucap-gg-controller-reads-1",
        interval_hash_domain: b"emucap-gg-input-with-z80-v1\0",
        campaign_hash_domain: b"emucap-gg-campaign-input-v1\0",
        valid_selector: |s, _| matches!(s, 0 | 0xc0 | 0xdc),
        accepts_system: |s| s == "gamegear",
    },
    Profile {
        joint: "sms_controller_read_with_cpu",
        fence: "sms_controller_read_fence",
        cpu: "sms_z80_dispatch",
        format: "emucap-sms-controller-reads-1",
        interval_hash_domain: b"emucap-sms-input-with-z80-v1\0",
        campaign_hash_domain: b"emucap-sms-campaign-input-v1\0",
        valid_selector: |s, _| s <= 0xff && s & 0xc1 == 0xc0,
        accepts_system: |s| s == "gamegear",
    },
];

pub(super) fn for_class(id: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|profile| profile.joint == id)
}

pub(crate) fn saved_input_profile(
    classes: &[super::recording_manifest::EventClassIdentity],
    movie: bool,
    plan: Option<&super::recording_manifest::ControllerPollReplay>,
    save_fence: &str,
    profile: &Profile,
    format: super::recording_manifest::PollReplayFormat,
) -> bool {
    let has = |id: &str| classes.iter().any(|c| c.id == id);
    let input = match plan {
        None => movie && classes.len() == 4,
        Some(p) => {
            let separate_context =
                format != super::recording_manifest::PollReplayFormat::NesPort0V1;
            !movie
                && p.format == format
                && p.valid()
                && classes.len() == 6 + usize::from(separate_context)
                && has(profile.joint)
                && has(profile.fence)
                && has("mesen_controller_poll_context") == separate_context
        }
    };
    input
        && [profile.cpu, save_fence, "frame_boundary", "frame_completed"]
            .into_iter()
            .all(has)
}
