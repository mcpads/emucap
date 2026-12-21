use super::*;

pub(in crate::bundle) fn selected_profile(
    manifest: &RecordingManifest,
) -> Result<InstructionProfile> {
    let selected = |id: &str| {
        manifest
            .request
            .event_classes
            .iter()
            .any(|class| class.id == id)
    };
    if selected(super::super::ngp_program::ROW) || selected(super::super::ngp_program::FENCE) {
        let required = [
            super::super::ngp_program::ROW,
            super::super::ngp_program::FENCE,
            "frame_boundary",
            "frame_completed",
        ];
        ensure!(
            manifest.runtime.system == "ngp" && manifest.runtime.adapter_id == "mednafen"
                && manifest.runtime.emulator_upstream_revision == "1.32.1@sha256:de7eb94ab66212ae7758376524368a8ab208234b33796625ca630547dbc83832"
                && (manifest.scope.origin == RecordingOrigin::NextFrameBoundary
                    || (manifest.scope.origin == RecordingOrigin::ResetRelease && manifest.scope.f_start == 0))
                && manifest.request.event_classes.len() == required.len()
                && required.iter().all(|id| selected(id)),
            "expected bounded Mednafen TLCS-900/H program recording"
        );
        return Ok(InstructionProfile {
            cpu: "tlcs900h",
            class: super::super::ngp_program::ROW,
            fence: Some(super::super::ngp_program::FENCE),
        });
    }
    if selected(super::super::pcfx_program::ROW) || selected(super::super::pcfx_program::FENCE) {
        let required = [
            super::super::pcfx_program::ROW,
            super::super::pcfx_program::FENCE,
            "frame_boundary",
            "frame_completed",
        ];
        ensure!(
            manifest.runtime.system == "pcfx"
                && manifest.runtime.adapter_id == "mednafen"
                && (manifest.scope.origin == RecordingOrigin::NextFrameBoundary
                    || (manifest.scope.origin == RecordingOrigin::ResetRelease
                        && manifest.scope.f_start == 0))
                && manifest.request.event_classes.len() == required.len()
                && required.iter().all(|id| selected(id)),
            "expected bounded Mednafen V810 program recording"
        );
        return Ok(InstructionProfile {
            cpu: "v810",
            class: super::super::pcfx_program::ROW,
            fence: Some(super::super::pcfx_program::FENCE),
        });
    }
    if manifest.scope.origin == RecordingOrigin::NextVerticalInterrupt
        || selected(r4300_entry::VI_FENCE)
        || selected(super::super::n64_rsp_clock::VI_FENCE)
        || selected(super::super::n64_rsp_tasks::VI_BOUNDARY)
    {
        ensure!(
            manifest.runtime.system == "n64",
            "vertical-interrupt archive requires the N64 runtime"
        );
        return r4300_entry::profile(manifest);
    }
    if selected(super::super::ps2_elf_entry::FENCE)
        || selected(super::super::ps2_elf_entry::BIOS_FENCE)
    {
        return super::super::ps2_elf_entry::profile(manifest);
    }
    if selected(super::super::neogeo_cold::FENCE) || selected(super::super::neogeo_cold::BLOCK) {
        return super::super::neogeo_cold::profile(manifest);
    }
    if selected(super::super::np2kai_launch::FENCE) {
        return super::super::np2kai_launch::profile(manifest);
    }
    for (local, absolute) in [
        ("snes_instruction_fence", "snes_instruction_counter_fence"),
        ("mesen_instruction_fence", "mesen_instruction_counter_fence"),
    ] {
        ensure!(
            !(selected(local) && selected(absolute)),
            "multiple instruction fence contracts selected"
        );
    }
    for (class, fence, adapter) in [
        (
            "pcfx_v810_instruction_block",
            "pcfx_instruction_fence",
            "mednafen",
        ),
        (
            "xbox_x86_instruction_block",
            "xbox_x86_instruction_fence",
            "xemu-rust-qmp-gdb",
        ),
        (
            "dolphin_ppc_instruction_block",
            "dolphin_ppc_instruction_fence",
            "dolphin-native",
        ),
        (
            "ps2_vu0_micro_block",
            "ps2_vu0_micro_fence",
            "pcsx2-rust-pine",
        ),
        (
            "ps2_vu1_micro_block",
            "ps2_vu1_micro_fence",
            "pcsx2-rust-pine",
        ),
        (
            "ps2_iop_instruction_block",
            "ps2_iop_instruction_fence",
            "pcsx2-rust-pine",
        ),
        (
            "ps2_ee_instruction_block",
            "ps2_ee_instruction_fence",
            "pcsx2-rust-pine",
        ),
        (
            "dreamcast_sh4_instruction_block",
            "dreamcast_sh4_instruction_fence",
            "flycast-native",
        ),
    ] {
        if !selected(class) {
            continue;
        }
        let cpu = instruction_block::cpu_for_system(class, &manifest.runtime.system)?;
        let launch = matches!(
            class,
            "dolphin_ppc_instruction_block" | "xbox_x86_instruction_block"
        ) && manifest.scope.origin == RecordingOrigin::LaunchFirstInstruction
            && manifest.scope.f_start == 0;
        let reset = class == "pcfx_v810_instruction_block"
            && manifest.scope.origin == RecordingOrigin::ResetRelease
            && manifest.scope.f_start == 0;
        let saved_fence = super::super::instruction_block::saved_fence(manifest, class);
        let fence = saved_fence.unwrap_or(if launch && class == "xbox_x86_instruction_block" {
            super::super::xbox_launch::FENCE
        } else if launch {
            "dolphin_ppc_launch_fence"
        } else {
            fence
        });
        ensure!(
            manifest.runtime.adapter_id == adapter
                && (saved_fence.is_some()
                    || launch
                    || reset
                    || manifest.scope.origin == RecordingOrigin::NextFrameBoundary),
            "unexpected instruction block producer or origin"
        );
        super::super::pcsx2_secondary::verify_profile(class, manifest)?;
        let base_classes = [class, fence, "frame_boundary", "frame_completed"];
        let cpu_only = manifest.request.event_classes.len() == base_classes.len()
            && base_classes.iter().all(|id| selected(id));
        super::super::xbox_launch::validate_scope(fence, manifest, cpu_only)?;
        let gamecube_pad = class == super::super::dolphin_save_boundary::CPU
            && manifest.runtime.system == "gamecube"
            && super::super::gc_si::valid_scope(&manifest.request, manifest.scope.origin);
        ensure!(
            cpu_only
                || (class == super::super::ps2_save_boundary::CPU
                    && super::super::pcsx2_sio2::valid_scope(
                        &manifest.request,
                        manifest.scope.origin
                    ))
                || gamecube_pad
                || (class == super::super::xbox_save_boundary::CPU
                    && super::super::xbox_xid::valid_scope(
                        &manifest.request,
                        manifest.scope.origin
                    ))
                || (class == super::super::dolphin_save_boundary::CPU
                    && manifest.runtime.system == "wii"
                    && super::super::wii_acl::valid_scope(
                        &manifest.request,
                        manifest.scope.origin
                    )),
            "instruction block stream requires its declared CPU and field fences"
        );
        return Ok(InstructionProfile {
            cpu,
            class,
            fence: Some(fence),
        });
    }
    let profile = match manifest.runtime.system.as_str() {
        "snes"
            if selected(super::super::snes_joint_bus::BLOCK)
                || selected(super::super::snes_joint_bus::FENCE) =>
        {
            snes_joint::PROFILE
        }
        "nds" => super::super::nds_instruction_interval::profile(manifest, selected)?,
        "msx" | "msx1" | "msx2" | "msx2p" => super::super::msx_fetch::profile(manifest, selected)?,
        "saturn" => devices::saturn_profile(manifest, selected)?,
        "ps2" if manifest.runtime.adapter_id == "pcsx2-rust-pine" => {
            ensure!(
                manifest.scope.origin == RecordingOrigin::NextFrameBoundary,
                "ee trace requires a native frame boundary"
            );
            InstructionProfile {
                cpu: "ee",
                class: "ps2_ee_instruction",
                fence: Some("ps2_ee_instruction_fence"),
            }
        }
        "dc" | "dreamcast"
            if selected(super::super::dc_aica::ROW) || selected(super::super::dc_aica::FENCE) =>
        {
            let fence = super::super::dc_aica::validate_profile(manifest)?;
            InstructionProfile {
                cpu: "aica_arm7",
                class: super::super::dc_aica::ROW,
                fence: Some(fence),
            }
        }
        "dc" | "dreamcast" if manifest.runtime.adapter_id == "flycast-native" => {
            let fence = match manifest.scope.origin {
                RecordingOrigin::NextFrameBoundary => "dreamcast_sh4_instruction_fence",
                RecordingOrigin::LaunchFirstInstruction => {
                    super::super::dc_elf_fetch::launch_fence(manifest)?
                }
                RecordingOrigin::ExternalSaveAlignment => {
                    use super::super::{flycast_save_boundary, save_start::InstructionBoundary};
                    ensure!(
                        super::super::dc_maple::saved_profile(&manifest.request.event_classes,manifest.request.poll_replay.as_ref())
                            && manifest.request.save_start.as_ref().is_some_and(|s| matches!(
                                &s.alignment, InstructionBoundary::FlycastSh4(b) if b.matches_runtime(&manifest.runtime))),
                        "restored SH-4 trace requires its qualified VBlank save"
                    );
                    flycast_save_boundary::FENCE
                }
                _ => anyhow::bail!("unsupported Flycast instruction trace origin"),
            };
            InstructionProfile {
                cpu: "sh4",
                class: super::super::flycast_save_boundary::CPU,
                fence: Some(fence),
            }
        }
        "neogeo_mvs" | "neogeo_aes" | "neogeo_cd"
            if manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment =>
        {
            ensure!(super::super::neogeo_controller::saved_profile(&manifest.request.event_classes,manifest.request.poll_replay.as_ref())
                && manifest.request.save_start.as_ref().is_some_and(|s|matches!(&s.alignment,super::super::save_start::InstructionBoundary::NeoM68k(a) if a.matches_runtime(&manifest.runtime))),
                "Neo Geo external origin requires the marked main CPU save profile");
            InstructionProfile {
                cpu: "m68000",
                class: super::super::neogeo_save_boundary::CPU,
                fence: Some(super::super::neogeo_save_boundary::FENCE),
            }
        }
        "neogeo_mvs" | "neogeo_aes" | "neogeo_cd" => {
            ensure!(
                manifest.scope.origin == RecordingOrigin::NextFrameBoundary,
                "Neo Geo M68000 trace requires a native screen frame boundary"
            );
            super::super::neogeo_sound_state::profile(manifest)?
        }
        "pc98" if manifest.runtime.adapter_id == "np2kai-libretro" => {
            super::super::np2kai_save_boundary::trace_profile(manifest)?
        }
        "pc98" if manifest.runtime.adapter_id == "mame-pc98-rust-gdb" => {
            ensure!(
                manifest.scope.origin == RecordingOrigin::NextFrameBoundary,
                "MAME i386SX trace requires a screen frame boundary"
            );
            InstructionProfile {
                cpu: "i386sx",
                class: "pc98_mame_i386sx_instruction",
                fence: Some("pc98_mame_i386sx_instruction_fence"),
            }
        }
        "psp" if manifest.runtime.adapter_id == "ppsspp-rust-ws" => {
            let fence = super::super::psp_save_boundary::fence_for_manifest(manifest)?;
            InstructionProfile {
                cpu: "allegrex",
                class: super::super::psp_save_boundary::CPU,
                fence: Some(fence),
            }
        }
        "n64" => r4300_entry::profile(manifest)?,
        "pcfx" => InstructionProfile {
            cpu: "v810",
            class: super::super::pcfx_save_boundary::CPU,
            fence: Some(super::super::pcfx_save_boundary::cpu_fence(
                manifest.scope.origin,
                selected(super::super::pcfx_save_boundary::FENCE),
            )?),
        },
        "ngp" if selected("ngp_z80_instruction") || selected("ngp_z80_instruction_fence") => {
            ensure!(
                manifest.runtime.adapter_id == "mednafen"
                    && selected("ngp_z80_instruction")
                    && selected("ngp_z80_instruction_fence")
                    && !selected("ngp_cpu_instruction")
                    && !selected("ngp_instruction_fence"),
                "NGP sound Z80 requires its own paired native dispatch and fence"
            );
            InstructionProfile {
                cpu: "z80",
                class: "ngp_z80_instruction",
                fence: Some("ngp_z80_instruction_fence"),
            }
        }
        "ngp" => InstructionProfile {
            cpu: "tlcs900h",
            class: "ngp_cpu_instruction",
            fence: Some(if selected(super::super::ngp_saved_state::FENCE) {
                super::super::ngp_saved_state::FENCE
            } else {
                "ngp_instruction_fence"
            }),
        },
        "wswan" if selected(super::super::wswan_save_boundary::FENCE) => {
            ensure!(
                manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                    && super::super::wswan_save_boundary::input_profile(
                        &manifest.request.event_classes,
                        manifest.request.input_movie.is_some(),
                        manifest.request.poll_replay.as_ref()
                    ),
                "invalid WonderSwan saved cartridge profile"
            );
            InstructionProfile {
                cpu: "v30mz",
                class: super::super::mednafen_fetch::WS_CLASS,
                fence: Some(super::super::wswan_save_boundary::FENCE),
            }
        }
        "pce" if selected(super::super::pce_save_boundary::FENCE) => {
            ensure!(
                manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                    && super::super::pce_save_boundary::input_profile(
                        &manifest.request.event_classes,
                        manifest.request.input_movie.is_some(),
                        manifest.request.poll_replay.as_ref()
                    ),
                "invalid HuCard save profile"
            );
            InstructionProfile {
                cpu: "huc6280",
                class: super::super::pce_save_boundary::INSTRUCTION,
                fence: Some(super::super::pce_save_boundary::FENCE),
            }
        }
        "wswan"
            if selected(super::super::wswan_stream::CLASS)
                || selected(super::super::wswan_stream::FENCE) =>
        {
            use super::super::wswan_stream::{CLASS, FENCE};
            ensure!(
                manifest.runtime.adapter_id == "mednafen"
                    && manifest.request.event_classes.len() == 4
                    && ["frame_boundary", CLASS, FENCE, "frame_completed"]
                        .iter()
                        .all(|id| selected(id)),
                "WonderSwan stream needs its exact four classes"
            );
            InstructionProfile {
                cpu: "v30mz",
                class: CLASS,
                fence: Some(FENCE),
            }
        }
        system @ ("wswan" | "pce") => super::super::mednafen_fetch::instruction_profile(
            system,
            &manifest.runtime.adapter_id,
            selected,
        )?,
        "psx" => InstructionProfile {
            cpu: "r3000a",
            class: "psx_cpu_instruction",
            fence: Some(if selected(super::super::psx_save_boundary::FENCE) {
                super::super::psx_save_boundary::FENCE
            } else {
                "psx_instruction_fence"
            }),
        },
        "md" if [
            super::super::md_cartridge_fetch::CLASS,
            super::super::md_cartridge_fetch::FENCE,
            super::super::md_cartridge_fetch::STREAM,
            super::super::md_cartridge_fetch::STREAM_FENCE,
        ]
        .iter()
        .any(|id| selected(id)) =>
        {
            use super::super::md_cartridge_fetch::{CLASS, FENCE, STREAM, STREAM_FENCE};
            let (class, fence) = if selected(STREAM) {
                (STREAM, STREAM_FENCE)
            } else {
                (CLASS, FENCE)
            };
            let classes = ["frame_boundary", class, fence, "frame_completed"];
            ensure!(
                manifest.runtime.adapter_id == "mednafen"
                    && manifest.request.event_classes.len() == classes.len()
                    && classes.iter().all(|id| selected(id)),
                "MD cartridge dispatch requires its own complete fence profile"
            );
            InstructionProfile {
                cpu: "m68000",
                class,
                fence: Some(fence),
            }
        }
        "md" if selected(super::super::md_save_boundary::FENCE) => {
            ensure!(
                manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                    && super::super::md_save_boundary::full_profile(
                        &manifest.request.event_classes
                    ),
                "M68000 save fence requires a complete external save instruction interval"
            );
            InstructionProfile {
                cpu: "m68000",
                class: MD_INSTRUCTION,
                fence: Some(super::super::md_save_boundary::FENCE),
            }
        }
        "md" if selected("md_scheduler_instruction")
            || selected("md_scheduler_instruction_fence") =>
        {
            super::super::md_scheduler_interval::validate_scope(manifest)?;
            InstructionProfile {
                cpu: "m68000+z80",
                class: "md_scheduler_instruction",
                fence: Some("md_scheduler_instruction_fence"),
            }
        }
        "md" if selected("md_z80_instruction") || selected("md_z80_instruction_fence") => {
            ensure!(
                manifest.runtime.adapter_id == "mednafen"
                    && selected("md_z80_instruction")
                    && selected("md_z80_instruction_fence")
                    && !selected(MD_INSTRUCTION)
                    && !selected(MD_FENCE),
                "MD sound Z80 requires its own paired native dispatch and fence"
            );
            InstructionProfile {
                cpu: "z80",
                class: "md_z80_instruction",
                fence: Some("md_z80_instruction_fence"),
            }
        }
        "md" => InstructionProfile {
            cpu: "m68000",
            class: MD_INSTRUCTION,
            fence: Some(MD_FENCE),
        },
        "snes"
            if selected("snes_spc_dispatch") || selected("snes_spc_instruction_counter_fence") =>
        {
            ensure!(
                selected("snes_spc_dispatch") && selected("snes_spc_instruction_counter_fence"),
                "SPC700 recording requires dispatch and its native counter fence"
            );
            ensure!(
                ![
                    SNES_INSTRUCTION,
                    "snes_cpu_dispatch",
                    "snes_instruction_fence",
                    "snes_instruction_counter_fence"
                ]
                .iter()
                .any(|id| selected(id)),
                "SPC700 recording cannot include a main CPU trace"
            );
            InstructionProfile {
                cpu: "spc700",
                class: "snes_spc_dispatch",
                fence: Some("snes_spc_instruction_counter_fence"),
            }
        }
        "snes" if selected("snes_cpu_dispatch") => InstructionProfile {
            cpu: "65816",
            class: "snes_cpu_dispatch",
            fence: Some(if selected("snes_instruction_counter_fence") {
                "snes_instruction_counter_fence"
            } else {
                "snes_instruction_fence"
            }),
        },
        "snes" => InstructionProfile {
            cpu: "65816",
            class: SNES_INSTRUCTION,
            fence: None,
        },
        system @ ("nes" | "gb" | "gbc" | "gba" | "gamegear") => {
            let (cpu, registers) = match system {
                "nes" => ("rp2a03", Some("nes_rp2a03_dispatch")),
                "gb" | "gbc" => ("sm83", Some("gb_sm83_dispatch")),
                "gba" => ("arm7tdmi", Some("gba_arm7tdmi_dispatch")),
                _ => ("z80", Some("sms_z80_dispatch")),
            };
            let mut class = "mesen_cpu_dispatch";
            for id in [
                "nes_rp2a03_dispatch",
                "gb_sm83_dispatch",
                "gba_arm7tdmi_dispatch",
                "sms_z80_dispatch",
            ] {
                if selected(id) {
                    ensure!(
                        Some(id) == registers && !selected(class),
                        "incompatible Mesen dispatch classes"
                    );
                    class = id;
                }
            }
            InstructionProfile {
                cpu,
                class,
                fence: Some(if selected(super::super::sms_save_boundary::FENCE) {
                    ensure!(
                        system == "gamegear"
                            && manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment,
                        "invalid SMS restored trace"
                    );
                    super::super::sms_save_boundary::FENCE
                } else if selected(super::super::nes_save_boundary::FENCE) {
                    ensure!(
                        system == "nes"
                            && manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                            && super::super::nes_save_boundary::input_profile(
                                &manifest.request.event_classes,
                                manifest.request.input_movie.is_some(),
                                manifest.request.poll_replay.as_ref()
                            ),
                        "invalid NES save trace profile"
                    );
                    super::super::nes_save_boundary::FENCE
                } else if selected(super::super::gb_save_boundary::FENCE) {
                    ensure!(
                        matches!(system, "gb" | "gbc")
                            && manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                            && super::super::gb_save_boundary::input_profile(
                                &manifest.request.event_classes,
                                manifest.request.input_movie.is_some(),
                                manifest.request.poll_replay.as_ref()
                            ),
                        "invalid GB save trace profile"
                    );
                    super::super::gb_save_boundary::FENCE
                } else if selected(super::super::gba_save_boundary::FENCE) {
                    ensure!(
                        system == "gba"
                            && manifest.scope.origin == RecordingOrigin::ExternalSaveAlignment
                            && super::super::gba_save_boundary::input_profile(
                                &manifest.request.event_classes,
                                manifest.request.input_movie.is_some(),
                                manifest.request.poll_replay.as_ref()
                            ),
                        "invalid GBA save trace profile"
                    );
                    super::super::gba_save_boundary::FENCE
                } else if selected("mesen_instruction_counter_fence") {
                    "mesen_instruction_counter_fence"
                } else {
                    "mesen_instruction_fence"
                }),
            }
        }
        system => bail!("no instruction-event contract registered for system {system}"),
    };
    ensure!(
        manifest
            .request
            .event_classes
            .iter()
            .any(|identity| identity.id == profile.class),
        "recording did not select {}",
        profile.class
    );
    Ok(profile)
}
