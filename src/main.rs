mod cli;
mod commands;

use clap::Parser;
use cli::{Cli, Command, RegressionAction, TrackAction};
use emucap::bundle::RamWriterQuery;

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Finalize { dir, rom } => commands::finalize::run(&dir, rom.as_deref()),
        Command::Inspect { dir, json } => commands::inspect::run(&dir, json),
        Command::PackRecording {
            dir,
            manifest_sha256,
            output,
        } => {
            let result = emucap::bundle::recording_archive::pack(&dir, &manifest_sha256, &output)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        Command::RestoreRecording {
            archive,
            manifest_sha256,
            output_root,
        } => {
            let result = emucap::bundle::recording_archive::restore(
                &archive,
                &manifest_sha256,
                &output_root,
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        Command::PackSnesPpuCampaign { index, options } => {
            let receipt = emucap::bundle::snes_ppu_lineage::pack_campaign(
                &index,
                &options.chain_sha256,
                &options.rom,
                options.copier_header,
                &options.output,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::RestoreSnesPpuCampaign {
            archive,
            archive_sha256,
            options,
        } => {
            let receipt = emucap::bundle::snes_ppu_lineage::restore_campaign(
                &archive,
                &options.chain_sha256,
                &options.rom,
                options.copier_header,
                &options.output,
                archive_sha256.as_deref(),
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::VerifyNesIrq {
            dir,
            manifest_sha256,
        } => {
            let receipt = emucap::bundle::nes_irq::verify(&dir, &manifest_sha256)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::VerifyGbIrq {
            dir,
            manifest_sha256,
        } => {
            let receipt = emucap::bundle::gb_irq::verify(&dir, &manifest_sha256)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::VerifySnesJointBus {
            dir,
            manifest_sha256,
        } => {
            let receipt = emucap::bundle::snes_joint_bus::verify(&dir, &manifest_sha256)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupSnesPpuLineage {
            dir,
            manifest_sha256,
            options,
        } => {
            let receipt = emucap::bundle::snes_ppu_lineage::lookup(
                &dir,
                &manifest_sha256,
                &options.rom,
                options.copier_header,
                options.query()?,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupSnesPpuLineageCampaign {
            index,
            chain_sha256,
            archive_sha256,
            movie_sha256,
            options,
        } => {
            let receipt = emucap::bundle::snes_ppu_lineage::Campaign {
                index: &index,
                rom: &options.rom,
                copier_header: options.copier_header,
                chain_sha256: chain_sha256.as_deref(),
            }
            .lookup_checked(
                options.query()?,
                movie_sha256.as_deref(),
                archive_sha256.as_deref(),
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::CompareSnesPpuCampaigns {
            first,
            second,
            rom,
            copier_header,
            second_rom,
            second_copier_header,
            first_chain_sha256,
            second_chain_sha256,
            first_archive_sha256,
            second_archive_sha256,
            movie_sha256,
        } => {
            use emucap::bundle::snes_ppu_lineage::{compare_campaigns_checked, Campaign};
            let receipt = compare_campaigns_checked(
                Campaign {
                    index: &first,
                    rom: &rom,
                    copier_header,
                    chain_sha256: first_chain_sha256.as_deref(),
                },
                Campaign {
                    index: &second,
                    rom: second_rom.as_ref().unwrap_or(&rom),
                    copier_header: if second_rom.is_some() {
                        second_copier_header
                    } else {
                        copier_header
                    },
                    chain_sha256: second_chain_sha256.as_deref(),
                },
                movie_sha256.as_deref(),
                [
                    first_archive_sha256.as_deref(),
                    second_archive_sha256.as_deref(),
                ],
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::VerifyInstructionTrace {
            dir,
            manifest_sha256,
            compare_receipt,
            transport_only,
            require_nds_irq,
            require_nds_dma,
            n64_launch_rom,
        } => {
            let mut receipt = emucap::bundle::instruction_trace::verify(&dir, &manifest_sha256)?;
            if let Some(path) = n64_launch_rom {
                receipt
                    .n64_hle_entry
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("missing native R4300 cold start"))?
                    .verify_cartridge(&path)?;
            }
            anyhow::ensure!(
                !require_nds_irq || receipt.nds_irq.is_some(),
                "missing native NDS IRQ archive"
            );
            anyhow::ensure!(
                !require_nds_dma || receipt.nds_dma.is_some(),
                "missing native NDS DMA archive"
            );
            if let Some(path) = compare_receipt {
                emucap::bundle::instruction_trace::compare_receipt(&receipt, &path)?;
            }
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            anyhow::ensure!(transport_only || receipt.producer_coverage.verified(),
                "the native producer does not establish full instruction coverage for this interval");
            Ok(())
        }
        Command::MeasureInstructionInterval {
            dir,
            manifest_sha256,
            start,
            end,
            cpu,
        } => {
            let measurement = emucap::bundle::instruction_measurement::measure(
                &dir,
                &manifest_sha256,
                start,
                end,
                cpu.as_deref(),
            )?;
            println!("{}", serde_json::to_string_pretty(&measurement)?);
            Ok(())
        }
        Command::MeasureInstructionCampaign {
            index,
            chain_sha256,
            start,
            end,
            cpu,
        } => {
            let measurement = emucap::bundle::instruction_measurement::measure_campaign(
                &index,
                &chain_sha256,
                start,
                end,
                cpu.as_deref(),
            )?;
            println!("{}", serde_json::to_string_pretty(&measurement)?);
            Ok(())
        }
        Command::VerifyControllerPolls(args) => verify_polls(args, None),
        Command::VerifySnesControllerPolls(args) => verify_polls(args, Some("snes")),
        Command::VerifyPceHucardDecode {
            dir,
            manifest_sha256,
            rom,
            ordinal,
        } => {
            let receipt =
                emucap::bundle::pce_decode::verify(&dir, &manifest_sha256, &rom, ordinal)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupPceHucardFetch {
            dir,
            manifest_sha256,
            rom,
            address,
        } => {
            let receipt = emucap::bundle::pce_fetch::lookup(&dir, &manifest_sha256, &rom, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupMdCartridgeFetch {
            dir,
            manifest_sha256,
            rom,
            address,
            typed_ordinal,
        } => {
            if let Some(ordinal) = typed_ordinal {
                let receipt = emucap::bundle::md_cartridge_fetch::typed(
                    &dir,
                    &manifest_sha256,
                    &rom,
                    address,
                    ordinal,
                )?;
                println!("{}", serde_json::to_string_pretty(&receipt)?);
                return Ok(());
            }
            let receipt =
                emucap::bundle::md_cartridge_fetch::lookup(&dir, &manifest_sha256, &rom, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupPcfxIplFetch {
            dir,
            manifest_sha256,
            cue,
            address,
            typed_ordinal,
            ipl_ordinals,
        } => {
            let receipt = emucap::bundle::pcfx_ipl_fetch::lookup_selected(
                &dir,
                &manifest_sha256,
                &cue,
                address,
                typed_ordinal,
                &ipl_ordinals,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::VerifyPs2SifCampaign {
            start,
            frames,
            require_cpu_lanes,
        } => {
            println!(
                "{}",
                serde_json::to_string(&emucap::bundle::ps2_sif_archive::verify(
                    std::io::stdin().lock(),
                    start,
                    frames,
                    require_cpu_lanes
                )?)?
            );
            Ok(())
        }
        Command::VerifyNp2kaiResetCampaign { start, frames } => {
            emucap::bundle::np2kai_reset_archive::verify(
                std::io::stdin().lock(),
                std::io::stdout().lock(),
                start,
                frames,
            )
        }
        Command::VerifyNp2kaiResetStream { frames } => {
            let result =
                emucap::bundle::np2kai_reset_stream::verify(std::io::stdin().lock(), frames)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        Command::LookupNeogeoM68kDispatch {
            dir,
            manifest_sha256,
            ordinal,
        } => {
            let receipt =
                emucap::bundle::neogeo_m68k_dispatch::lookup(&dir, &manifest_sha256, &ordinal)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupXboxDispatch {
            dir,
            manifest_sha256,
            ordinal,
        } => {
            let receipt = emucap::bundle::xbox_dispatch::lookup(&dir, &manifest_sha256, &ordinal)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupPc98Dispatch {
            dir,
            manifest_sha256,
            ordinal,
        } => {
            let receipt =
                emucap::bundle::pc98_dispatch::lookup_many(&dir, &manifest_sha256, &ordinal)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupNp2kaiHdiFetch {
            dir,
            manifest_sha256,
            hdi,
            address,
        } => {
            let receipt =
                emucap::bundle::np2kai_hdi_fetch::lookup(&dir, &manifest_sha256, &hdi, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupSaturnWramRead {
            dir,
            manifest_sha256,
            ordinal,
            address,
        } => {
            let receipt =
                emucap::bundle::saturn_wram::lookup(&dir, &manifest_sha256, ordinal, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupSaturnIpFetch {
            dir,
            manifest_sha256,
            cue,
            address,
            typed_ordinal,
        } => {
            let receipt = emucap::bundle::saturn_ip_fetch::lookup_selected(
                &dir,
                &manifest_sha256,
                &cue,
                address,
                typed_ordinal,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupNgpCartridgeFetch {
            dir,
            manifest_sha256,
            rom,
            address,
        } => {
            let receipt =
                emucap::bundle::ngp_cartridge_fetch::lookup(&dir, &manifest_sha256, &rom, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupNgpDispatch {
            dir,
            manifest_sha256,
            rom,
            ordinal,
        } => {
            let receipt =
                emucap::bundle::ngp_program::lookup(&dir, &manifest_sha256, &rom, ordinal)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupWswanCartridgeFetch {
            dir,
            manifest_sha256,
            rom,
            address,
            typed_ordinal,
        } => {
            if let Some(ordinal) = typed_ordinal {
                let receipt = emucap::bundle::wswan_stream::lookup(
                    &dir,
                    &manifest_sha256,
                    &rom,
                    address,
                    ordinal,
                )?;
                println!("{}", serde_json::to_string_pretty(&receipt)?);
                return Ok(());
            }
            let receipt = emucap::bundle::mednafen_fetch::lookup_wswan(
                &dir,
                &manifest_sha256,
                &rom,
                address,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::VerifySmsCartridgeDecode {
            dir,
            manifest_sha256,
            rom,
            ordinal,
        } => {
            let result = emucap::bundle::sms_decode::verify(&dir, &manifest_sha256, &rom, ordinal)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        Command::VerifyMsxCartridgeDecode {
            dir,
            manifest_sha256,
            rom,
            ordinal,
        } => {
            let receipt =
                emucap::bundle::msx_decode::verify(&dir, &manifest_sha256, &rom, ordinal)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupMsxCartFetch {
            dir,
            manifest_sha256,
            rom,
            address,
        } => {
            let receipt = emucap::bundle::msx_fetch::lookup(&dir, &manifest_sha256, &rom, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupMsxMainBiosFetch {
            dir,
            manifest_sha256,
            bios,
            address,
        } => {
            let receipt = emucap::bundle::msx_bios::lookup(&dir, &manifest_sha256, &bios, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::InspectXboxSave { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::xbox_save_boundary::inspect(&save)?)?
            );
            Ok(())
        }
        Command::SealXboxImageState {
            save,
            hdd_image,
            source_window,
            manifest_sha256,
        } => {
            let window = source_window.as_deref().zip(manifest_sha256.as_deref());
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::xemu_bridge::seal_image_state(
                    &save, &hdd_image, window
                )?)?
            );
            Ok(())
        }
        Command::InspectNp2kaiSave { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::np2kai_save_boundary::inspect(
                    &save
                )?)?
            );
            Ok(())
        }
        Command::InspectFlycastSave { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::flycast_save_boundary::inspect(
                    &save
                )?)?
            );
            Ok(())
        }
        Command::InspectPs2Save { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::ps2_save_boundary::inspect(&save)?)?
            );
            Ok(())
        }
        Command::InspectDolphinSave { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::dolphin_save_boundary::inspect(
                    &save
                )?)?
            );
            Ok(())
        }
        Command::InspectSaturnSave { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::saturn_save_boundary::inspect(
                    &save
                )?)?
            );
            Ok(())
        }
        Command::InspectPcfxSave { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::pcfx_save_boundary::inspect(&save)?)?
            );
            Ok(())
        }
        Command::InspectNeogeoSave { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::neogeo_save_boundary::inspect(
                    &save
                )?)?
            );
            Ok(())
        }
        Command::InspectPspSave { save } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&emucap::bundle::psp_save_boundary::inspect(&save)?)?
            );
            Ok(())
        }
        Command::InspectPsxSave { save, bios, exe } => {
            let state = emucap::bundle::psx_saved_state::inspect_with_executable(
                &save,
                bios.as_deref(),
                exe.as_deref(),
            )?;
            println!("{}", serde_json::to_string_pretty(&state)?);
            Ok(())
        }
        Command::InspectNgpSave { save, rom } => {
            let state = emucap::bundle::ngp_saved_state::inspect(&save, &rom)?;
            println!("{}", serde_json::to_string_pretty(&state)?);
            Ok(())
        }
        Command::InspectWswanSave { save, rom } => {
            let state = emucap::bundle::wswan_saved_state::inspect(&save, &rom)?;
            println!("{}", serde_json::to_string_pretty(&state)?);
            Ok(())
        }
        Command::InspectSmsSave { save, rom } => {
            let boundary = emucap::bundle::sms_saved_state::inspect(&save, &rom)?;
            println!("{}", serde_json::to_string_pretty(&boundary)?);
            Ok(())
        }
        Command::LookupPspElfFetch {
            dir,
            manifest_sha256,
            image,
            address,
            typed_ordinal,
        } => {
            let receipt = emucap::bundle::psp_elf_fetch::lookup_dispatch(
                &dir,
                &manifest_sha256,
                &image,
                address,
                typed_ordinal,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupPsxExeFetch {
            dir,
            manifest_sha256,
            exe,
            address,
            typed_ordinal,
        } => {
            let receipt = emucap::bundle::psx_exe_fetch::lookup_dispatch(
                &dir,
                &manifest_sha256,
                &exe,
                address,
                typed_ordinal,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupNeogeoCdFetch {
            dir,
            manifest_sha256,
            cue,
            address,
        } => {
            let receipt =
                emucap::bundle::neogeo_cd_fetch::lookup(&dir, &manifest_sha256, &cue, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupNeogeoCartFetch {
            dir,
            manifest_sha256,
            cart,
            rom_info,
            address,
        } => {
            let receipt = emucap::bundle::neogeo_cart_fetch::lookup(
                &dir,
                &manifest_sha256,
                &cart,
                &rom_info,
                address,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupXboxXbeFetch {
            dir,
            manifest_sha256,
            disc,
            address,
        } => {
            let receipt =
                emucap::bundle::xbox_xbe_fetch::lookup(&dir, &manifest_sha256, &disc, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupDcElfFetch {
            dir,
            manifest_sha256,
            elf,
            address,
        } => {
            let receipt =
                emucap::bundle::dc_elf_fetch::lookup(&dir, &manifest_sha256, &elf, address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::DecodeDcElfFetch {
            dir,
            manifest_sha256,
            elf,
            ordinal,
        } => {
            let receipt =
                emucap::bundle::dc_sh4_decode::decode(&dir, &manifest_sha256, &elf, ordinal)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupNdsExecutableFetch {
            dir,
            manifest_sha256,
            rom,
            address,
            typed_ordinal,
        } => {
            let receipt = emucap::bundle::nds_executable_fetch::lookup_with_typed(
                &dir,
                &manifest_sha256,
                &rom,
                address,
                typed_ordinal,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupNdsDmaDispatch {
            dir,
            manifest_sha256,
            address,
            ordinal,
        } => {
            let result =
                emucap::bundle::nds_dma_dispatch::lookup(&dir, &manifest_sha256, address, ordinal)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        Command::LookupNdsDmaDispatchCampaign {
            index,
            address,
            ordinal,
        } => {
            let result =
                emucap::bundle::nds_dma_dispatch::lookup_campaign(&index, address, ordinal)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        Command::CompareNdsCartridgeEntry {
            dir,
            manifest_sha256,
            rom,
        } => {
            let receipt = emucap::bundle::nds_entry_image::compare(&dir, &manifest_sha256, &rom)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupN64CartFetch {
            dir,
            manifest_sha256,
            rom,
            address,
            typed_ordinal,
        } => {
            let receipt = emucap::bundle::n64_fetch::lookup_dispatch(
                &dir,
                &manifest_sha256,
                &rom,
                address,
                typed_ordinal,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupN64PiDmaFetch {
            dir,
            manifest_sha256,
            rom,
            rdram_address,
        } => {
            let receipt =
                emucap::bundle::n64_pi_dma::lookup(&dir, &manifest_sha256, &rom, rdram_address)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupPs2ElfFetch {
            dir,
            manifest_sha256,
            elf,
            address,
            typed_ordinal,
        } => {
            let receipt = emucap::bundle::ps2_elf_fetch::lookup_dispatch(
                &dir,
                &manifest_sha256,
                &elf,
                address,
                typed_ordinal,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupDolphinDolFetch {
            dir,
            manifest_sha256,
            dol,
            address,
            typed_ordinal,
        } => {
            let receipt = emucap::bundle::dolphin_dol::lookup_selected(
                &dir,
                &manifest_sha256,
                &dol,
                address,
                typed_ordinal,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupGbaGamepakFetch {
            dir,
            manifest_sha256,
            rom,
            address,
            typed,
        } => {
            let receipt = emucap::bundle::gba_gamepak::lookup_with_decode(
                &dir,
                &manifest_sha256,
                &rom,
                address,
                typed,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::VerifyGbCartridgeDecode {
            dir,
            manifest_sha256,
            rom,
            ordinal,
        } => {
            let receipt = emucap::bundle::gb_decode::verify(&dir, &manifest_sha256, &rom, ordinal)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupGbPrgFetch {
            dir,
            require_native_fences,
            manifest_sha256,
            rom,
            address,
        } => {
            let receipt = emucap::bundle::gb_fetch::lookup(&dir, &manifest_sha256, &rom, address)?;
            anyhow::ensure!(
                !require_native_fences || receipt.native_fetch_sha256.is_some(),
                "native GB fetch fences are required"
            );
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::VerifyNesCartridgeDecode {
            dir,
            manifest_sha256,
            rom,
            ordinal,
            finish_with,
            finish_manifest_sha256,
        } => {
            let r = emucap::bundle::nes_decode::verify(
                &dir,
                &manifest_sha256,
                &rom,
                ordinal,
                finish_with
                    .as_deref()
                    .zip(finish_manifest_sha256.as_deref()),
            )?;
            println!("{}", serde_json::to_string_pretty(&r)?);
            Ok(())
        }
        Command::LookupNesCartridgeFetch {
            dir,
            manifest_sha256,
            rom,
            address,
        } => {
            let receipt = emucap::bundle::nes_cartridge_fetch::lookup(
                &dir,
                &manifest_sha256,
                &rom,
                u16::try_from(address)?,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupSmsCartridgeFetch {
            dir,
            manifest_sha256,
            rom,
            address,
        } => {
            let receipt = emucap::bundle::sms_cartridge_fetch::lookup(
                &dir,
                &manifest_sha256,
                &rom,
                u16::try_from(address)?,
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupGbaEwramWriter(args) => {
            lookup_ram_writer(args, emucap::bundle::gba_ewram::lookup)
        }
        Command::LookupGbaEwramWriterCampaign(args) => {
            lookup_ram_campaign(args, emucap::bundle::gba_ewram::lookup_campaign)
        }
        Command::LookupNesWramWriter(args) => {
            lookup_ram_writer(args, emucap::bundle::nes_wram::lookup)
        }
        Command::LookupNesWramWriterCampaign(args) => {
            lookup_ram_campaign(args, emucap::bundle::nes_wram::lookup_campaign)
        }
        Command::LookupGbWramWriter(args) => {
            lookup_ram_writer(args, emucap::bundle::gb_wram::lookup)
        }
        Command::LookupGbWramWriterCampaign(args) => {
            lookup_ram_campaign(args, emucap::bundle::gb_wram::lookup_campaign)
        }
        Command::LookupSnesWramWriter(args) => {
            lookup_ram_writer(args, emucap::bundle::snes_wram::lookup)
        }
        Command::LookupSnesWramWriterCampaign(args) => {
            lookup_ram_campaign(args, emucap::bundle::snes_wram::lookup_campaign)
        }
        Command::VerifySnesPrgDecode {
            dir,
            manifest_sha256,
            rom,
            copier_header,
            ordinal,
            finish_with,
            finish_manifest_sha256,
        } => {
            let receipt = emucap::bundle::snes_decode::verify(
                &dir,
                &manifest_sha256,
                &rom,
                copier_header,
                ordinal,
                finish_with
                    .as_deref()
                    .zip(finish_manifest_sha256.as_deref()),
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::LookupSnesPrgFetch {
            dir,
            manifest_sha256,
            rom,
            copier_header,
            address,
        } => {
            let lookup = emucap::bundle::snes_fetch::lookup(
                &dir,
                &manifest_sha256,
                &rom,
                copier_header,
                address,
            )?;
            println!("{}", serde_json::to_string_pretty(&lookup)?);
            Ok(())
        }
        Command::VerifyInstructionCampaign {
            index,
            compare_receipt,
        } => {
            let receipt = emucap::bundle::instruction_campaign::verify(&index)?;
            if let Some(path) = compare_receipt {
                emucap::bundle::instruction_trace::compare_receipt(&receipt, &path)?;
            }
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            Ok(())
        }
        Command::CompareInstructionCampaigns { first, second } => {
            let result = emucap::bundle::instruction_campaign::compare_launches(&first, &second)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        Command::CompareInstructionStreams => {
            let mut out = std::io::stdout().lock();
            let comparison = emucap::bundle::instruction_campaign::compare_streamed(
                std::io::stdin().lock(),
                &mut out,
            )?;
            serde_json::to_writer(&mut out, &comparison)?;
            std::io::Write::write_all(&mut out, b"\n")?;
            Ok(())
        }
        Command::Diff {
            dir_a,
            dir_b,
            ignore,
            baseline,
            ignore_key,
            json,
        } => commands::diff::run(
            &dir_a,
            &dir_b,
            &ignore,
            baseline.as_deref(),
            &ignore_key,
            json,
        ),
        Command::Regression { action } => match action {
            RegressionAction::Add {
                suite_dir,
                id,
                desc,
                from_savestate,
                advance,
                from_input,
                start,
                anchor,
                predicate,
                rom,
                content_id,
                expect,
            } => commands::regression::add(
                &suite_dir,
                &id,
                &desc,
                from_savestate.as_deref(),
                advance,
                from_input.as_deref(),
                start.as_deref(),
                anchor.as_deref(),
                &predicate,
                &rom,
                content_id.as_deref(),
                &expect,
            ),
        },
        Command::Track { action } => match action {
            TrackAction::Reindex => commands::track::reindex(),
            TrackAction::Import { bundle } => commands::track::import(&bundle),
            TrackAction::Ls { rom, goal } => commands::track::ls(rom.as_deref(), goal.as_deref()),
            TrackAction::Show { rom, run_id } => commands::track::show(&rom, &run_id),
            TrackAction::Compare { run_id_a, run_id_b } => {
                commands::track::compare(&run_id_a, &run_id_b)
            }
            TrackAction::Summarize { goal, tag, rom } => {
                commands::track::summarize(goal.as_deref(), tag.as_deref(), rom.as_deref())
            }
        },
    }
}

fn verify_polls(args: cli::PollVerificationArgs, system: Option<&str>) -> anyhow::Result<()> {
    let receipt = emucap::bundle::snes_controller_polls::verify_for_system(
        &args.dir,
        &args.manifest_sha256,
        args.expected_replay.as_deref(),
        system,
    )?;
    println!("{}", serde_json::to_string_pretty(&receipt)?);
    Ok(())
}

fn lookup_ram_writer(
    args: cli::RamWriterArgs,
    lookup: fn(&std::path::Path, &str, RamWriterQuery) -> anyhow::Result<serde_json::Value>,
) -> anyhow::Result<()> {
    let result = lookup(
        &args.recording,
        &args.manifest_sha256,
        RamWriterQuery {
            address: u32::try_from(args.address)?,
            from_ordinal: args.from_ordinal,
        },
    )?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

fn lookup_ram_campaign(
    args: cli::RamWriterCampaignArgs,
    lookup: fn(&std::path::Path, RamWriterQuery) -> anyhow::Result<serde_json::Value>,
) -> anyhow::Result<()> {
    let result = lookup(
        &args.index,
        RamWriterQuery {
            address: u32::try_from(args.address)?,
            from_ordinal: args.from_ordinal,
        },
    )?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
