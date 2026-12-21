use super::event::EventEnvelope;
use super::instruction_trace::{number, InstructionProfile};
use super::recording_manifest::RecordingManifest;
use anyhow::{ensure, Result};

pub(super) fn profile(m: &RecordingManifest) -> Result<InstructionProfile> {
    if let Some(profile) = super::neogeo_scheduler::profile(m)? {
        return Ok(profile);
    }
    let (main, main_fence) = ("neogeo_m68k_instruction", "neogeo_m68k_instruction_fence");
    let (sound, sound_fence) = ("neogeo_z80_instruction", "neogeo_z80_instruction_fence");
    let selected = |name: &str| m.request.event_classes.iter().any(|c| c.id == name);
    let words = super::neogeo_m68k_dispatch::WORDS;
    if let Some(words) = [words, super::neogeo_m68k_dispatch::BRANCH]
        .into_iter()
        .find(|id| selected(id))
    {
        ensure!(
            m.runtime.adapter_id == "mame-neogeo-rust-gdb"
                && m.request.event_classes.len() == 4
                && [main_fence, "frame_boundary", "frame_completed"]
                    .iter()
                    .all(|id| selected(id)),
            "invalid Neo Geo consumed-word field classes"
        );
        return Ok(InstructionProfile {
            cpu: "m68000",
            class: words,
            fence: Some(main_fence),
        });
    }
    let use_sound = selected(sound) || selected(sound_fence);
    if use_sound {
        ensure!(
            m.runtime.adapter_id == "mame-neogeo-rust-gdb"
                && selected(sound)
                && selected(sound_fence)
                && !selected(main)
                && !selected(main_fence),
            "Neo Geo audio recording needs its own opcode and paired native fence"
        );
    }
    Ok(if use_sound {
        InstructionProfile {
            cpu: "z80",
            class: sound,
            fence: Some(sound_fence),
        }
    } else {
        InstructionProfile {
            cpu: "m68000",
            class: main,
            fence: Some(main_fence),
        }
    })
}

pub(super) fn validate(event: &EventEnvelope, cd: bool) -> Result<()> {
    let pc = number(event, "pc")?;
    let offset = number(event, "map_offset")?;
    let kind = number(event, "map_kind")?;
    let main = number(event, "bank_main")?;
    ensure!(
        number(event, "im")? <= 2,
        "invalid Neo Geo Z80 interrupt mode"
    );
    if cd {
        ensure!(
            kind == 4
                && offset == pc
                && main == u64::from(u16::MAX)
                && ["bank_f000", "bank_e000", "bank_c000", "bank_8000"]
                    .iter()
                    .all(|k| event.payload[k].as_u64() == Some(0)),
            "Neo Geo CD Z80 must fetch from flat audio RAM"
        );
    } else {
        ensure!(main <= 1, "invalid Neo Geo low audio bank");
        if pc >= 0xf800 {
            ensure!(
                kind == 3 && offset == pc - 0xf800,
                "invalid audio RAM offset"
            );
        } else if pc < 0x8000 {
            ensure!(
                matches!(kind, 1 | 2) && offset == pc && (kind != 2 || main == 0),
                "invalid low BIOS/cartridge offset"
            );
        } else {
            let mask = if pc < 0xc000 {
                0x3fff
            } else if pc < 0xe000 {
                0x1fff
            } else if pc < 0xf000 {
                0x0fff
            } else {
                0x07ff
            };
            ensure!(
                kind == 1 && offset >= 0x10000 && (offset & mask) == (pc & mask),
                "invalid banked cartridge offset"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "neogeo_sound_state_tests.rs"]
mod tests;
