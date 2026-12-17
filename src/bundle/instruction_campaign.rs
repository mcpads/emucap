//! Verify ordered native instruction windows without retaining their event rows or receipts.
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::instruction_trace::{verify_window_with_history, DispatchPosition, ProducerCoverage};
use super::mesen_poll_context as context;
use super::nds_instruction_interval::SchedulerInterval;
use super::recording_manifest::{RecordingOrigin, RuntimeIdentity};
use super::save_start::SaveStart;
use super::{publish::verify_published_recording, snes_controller_polls};
use crate::event_contracts::EventContractRegistry;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    pub(super) origin: RecordingOrigin,
    pub(super) f_start: u64,
    pub(super) f_end: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowRef {
    pub(super) bundle_path: PathBuf,
    pub(super) manifest_sha256: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ControllerPollCampaign {
    first_native_count: u64,
    end_native_count: u64,
    polls: u64,
    replayed: u64,
    poll_stream_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    nes_port_topology: Option<snes_controller_polls::NesPortTopology>,
    #[serde(skip_serializing_if = "Option::is_none")]
    psp_controller: Option<snes_controller_polls::psp::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gc_si: Option<super::gc_si::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    maple_pending: Option<super::dc_maple_interval::Pending>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wii_acl: Option<super::wii_acl::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    md_transactions: Option<snes_controller_polls::mednafen::TransactionInterval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pce_controller: Option<snes_controller_polls::mednafen::PcePortBasis>,
}

#[derive(Debug, Serialize)]
pub struct CampaignReceipt {
    pub format: &'static str,
    pub runtime: RuntimeIdentity,
    pub origin: RecordingOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_start: Option<SaveStart>,
    pub f_start: u64,
    pub f_end: u64,
    pub cpu: &'static str,
    pub event_class: &'static str,
    pub clock_domain: String,
    pub clock_epoch: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sh4_upload_counts: Option<(u64, u64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aica_uploads: Option<super::dc_aica::UploadProof>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aica_dma: Option<super::dc_aica_dma::Proof>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psp_launch_module: Option<super::psp_launch_module::LaunchWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psx_exceptions: Option<super::psx_exception::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md_interrupt_service: Option<super::md_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psx_serial: Option<super::psx_serial::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pcfx_pad_transfers: Option<super::pcfx_pad::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saturn_intback: Option<super::saturn_pad::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ngp_input: Option<super::ngp_input::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ngp_controller_port: Option<super::ngp_port::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gba_irq: Option<super::gba_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nds_dma_irq: Option<super::nds_dma_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nds_dma: Option<super::nds_dma::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nds_irq: Option<super::nds_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pce_irq: Option<super::pce_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduler: Option<SchedulerInterval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wswan_sound_dma: Option<super::wswan_sound_dma::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md_scheduler: Option<super::instruction_trace::MdSchedulerInterval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saturn_shared: Option<super::saturn_shared_interval::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saturn_sound: Option<super::saturn_sound::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snes_joint: Option<super::snes_joint_bus::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub neo_sound_transfers: Option<super::neogeo_transfer::Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub neo_scheduler: Option<super::neogeo_scheduler::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rsp_r4300: Option<super::n64_rsp_clock::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rsp_task_records: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joint_r4300_instructions: Option<u64>,
    pub start: DispatchPosition,
    pub end: DispatchPosition,
    pub instruction_records: u64,
    pub windows: u64,
    pub first_manifest_sha256: String,
    pub last_manifest_sha256: String,
    pub chain_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller_polls: Option<ControllerPollCampaign>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_context: Option<context::Coverage>,
}

// A capability can change with the parked boundary. The per-window manifest binds that
// revision and path hint, while actual execution, build and content identity must persist.
pub(super) fn same_build_and_content(first: &RuntimeIdentity, current: &RuntimeIdentity) -> bool {
    first.system == current.system
        && first.adapter_id == current.adapter_id
        && first.server_build == current.server_build
        && first.adapter_build == current.adapter_build
        && first.emulator_id == current.emulator_id
        && first.emulator_build == current.emulator_build
        && first.emulator_upstream_revision == current.emulator_upstream_revision
        && first.emulator_patchset_sha256 == current.emulator_patchset_sha256
        && first.firmware_manifest_sha256 == current.firmware_manifest_sha256
        && first.loaded_rom_regions_sha256 == current.loaded_rom_regions_sha256
        && first.runtime_components_sha256 == current.runtime_components_sha256
        && first.execution_profile == current.execution_profile
        && first.content.bytes == current.content.bytes
        && first.content.sha256 == current.content.sha256
        && first.content.sha1 == current.content.sha1
}

// Bound each path record independently. A campaign may contain many small windows.
pub(super) fn read_row(reader: &mut impl BufRead) -> Result<Option<Vec<u8>>> {
    const MAX_LINE: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    let len = reader.take(MAX_LINE + 1).read_until(b'\n', &mut bytes)?;
    ensure!(len as u64 <= MAX_LINE, "campaign index row exceeds 64 KiB");
    Ok((len > 0).then_some(bytes))
}

pub fn verify(index: &Path) -> Result<CampaignReceipt> {
    verify_stream(index, None)
}

fn verify_stream(index: &Path, guest_stream: Option<&mut Sha256>) -> Result<CampaignReceipt> {
    verify_stream_observing(index, guest_stream, |_| Ok(()), |_, _| Ok(()))
}

pub(super) fn verify_stream_observing(
    index: &Path,
    guest_stream: Option<&mut Sha256>,
    observe_event: impl FnMut(&super::event::EventEnvelope) -> Result<()>,
    observe: impl FnMut(&Path, &super::instruction_trace::VerifiedWindow) -> Result<()>,
) -> Result<CampaignReceipt> {
    let mut reader = BufReader::new(crate::path_safety::open_regular_file_no_follow(index)?);
    verify_rows(
        &mut reader,
        index.parent().unwrap_or(Path::new(".")),
        guest_stream,
        observe_event,
        observe,
        |_, _| Ok(false),
    )
}

// File indexes run to EOF. The live reader finishes each index at its declared
// closing frame so the following line can start the second independent run.
fn verify_rows(
    reader: &mut impl BufRead,
    parent: &Path,
    mut guest_stream: Option<&mut Sha256>,
    mut observe_event: impl FnMut(&super::event::EventEnvelope) -> Result<()>,
    mut observe: impl FnMut(&Path, &super::instruction_trace::VerifiedWindow) -> Result<()>,
    mut window_verified: impl FnMut(&CampaignReceipt, u64) -> Result<bool>,
) -> Result<CampaignReceipt> {
    let scope: Scope = serde_json::from_slice(&read_row(reader)?.context("empty campaign index")?)?;
    ensure!(scope.f_start < scope.f_end, "empty declared frame interval");
    let registry = EventContractRegistry::builtin()?;
    let mut campaign: Option<CampaignReceipt> = None;
    let mut previous_arm_upload = None;
    let mut irq_edges = super::nds_irq::Edges::default();
    let mut previous_hash = [0u8; 32];
    let mut psp_ring = snes_controller_polls::psp::Ring::default();
    let mut poll_stream = Sha256::new();
    let mut previous_poll_tick = None;
    let mut wii_sources = None;
    let mut trace_history = Default::default();
    let mut previous_portable_class = None;
    let mut last_joybus_replay = None;
    while let Some(row) = read_row(reader)? {
        let reference: WindowRef = serde_json::from_slice(&row)?;
        let path = parent.join(reference.bundle_path);
        let bundle = verify_published_recording(&path, &registry)?;
        if let Some(wii) = &bundle.wii_acl {
            if wii_sources.is_none() {
                let saved =
                    bundle
                        .manifest
                        .request
                        .save_start
                        .as_ref()
                        .and_then(|s| match &s.alignment {
                            super::save_start::InstructionBoundary::DolphinPpc(b) => {
                                b.wii_acl_queue.as_ref()
                            }
                            _ => None,
                        });
                wii_sources = Some(super::wii_acl_sources::Queue::new(
                    wii.sources.first().context("empty Wii campaign window")?,
                    saved,
                )?);
            }
            if let Some(q) = &mut wii_sources {
                for f in &wii.sources {
                    q.observe(f)?;
                }
            }
        }
        let classes = &bundle.manifest.request.event_classes;
        let profile = classes
            .iter()
            .find_map(|c| super::portable_input::for_class(&c.id));
        let portable_class = profile.map(|p| p.joint);
        ensure!(
            campaign.is_none() || previous_portable_class == portable_class,
            "controller input profile changed"
        );
        previous_portable_class = portable_class;
        let joined = profile.is_some()
            || classes.iter().any(|c| {
                matches!(
                    c.id.as_str(),
                    context::CLASS
                        | super::pcfx_pad::EVENT
                        | super::saturn_pad::EVENT
                        | snes_controller_polls::JOINT
                        | super::pcsx2_sio2::READ
                        | super::pcsx2_sio2::FENCE
                        | super::np2kai_opna::READ
                        | super::np2kai_opna::FENCE
                        | super::dc_maple::PUBLICATION
                        | super::dc_maple::FENCE
                        | super::xbox_xid::REPORT
                        | super::xbox_xid::FENCE
                        | super::gc_si::PUBLICATION
                        | super::gc_si::FENCE
                        | super::wii_acl::FENCE
                        | super::wii_acl::PUBLICATION
                        | super::neogeo_controller::READ
                        | super::neogeo_controller::FENCE
                        | super::nds_key_input::READ
                        | super::nds_key_input::FENCE
                        | super::psp_controller::EVENT
                        | super::psp_controller::FENCE
                        | super::msx_psg::READ
                        | super::msx_psg::FENCE
                        | "n64_joybus_response"
                        | "n64_joybus_fence"
                        | "wswan_keypad_latch_with_cpu"
                        | "wswan_keypad_latch_fence"
                        | "pce_controller_poll_with_cpu"
                        | "pce_controller_poll_fence"
                        | "md_port0_transaction"
                        | "md_port0_transaction_fence"
                )
            });
        let latch = if joined {
            if campaign.is_none() {
                if matches!(
                    bundle.manifest.runtime.system.as_str(),
                    "neogeo_mvs" | "neogeo_aes" | "neogeo_cd"
                ) {
                    poll_stream.update(super::neogeo_controller::HASH_DOMAIN);
                } else if bundle.manifest.runtime.system == "pcfx" {
                    poll_stream.update(super::pcfx_pad::INPUT_HASH_DOMAIN);
                } else if bundle.manifest.runtime.system == "saturn" {
                    poll_stream.update(b"saturn-intback-input-v1\0");
                } else if bundle.manifest.runtime.system == "ps2" {
                    poll_stream.update(super::pcsx2_sio2::DOMAIN);
                } else if bundle.manifest.runtime.system == "pc98"
                    && bundle.manifest.runtime.adapter_id == "np2kai-libretro"
                {
                    poll_stream.update(super::np2kai_opna::DOMAIN);
                } else if matches!(bundle.manifest.runtime.system.as_str(), "dc" | "dreamcast") {
                    poll_stream.update(super::dc_maple::DOMAIN);
                } else if bundle.manifest.runtime.system == "xbox" {
                    poll_stream.update(super::xbox_xid::DOMAIN);
                } else if bundle.manifest.runtime.system == "gamecube" {
                    poll_stream.update(super::gc_si::DOMAIN);
                } else if bundle.manifest.runtime.system == "wii" {
                    poll_stream.update(super::wii_acl::DOMAIN);
                } else if bundle.manifest.runtime.system == "psp" {
                    poll_stream.update(snes_controller_polls::psp::HASH_DOMAIN);
                } else if bundle.manifest.runtime.system == "wswan" {
                    poll_stream.update(b"emucap-wswan-keypad-latches-v1\0");
                } else if bundle.manifest.runtime.system == "pce" {
                    poll_stream.update(b"emucap-pce-controller-service-v1\0");
                } else if bundle.manifest.runtime.system == "md" {
                    poll_stream.update(b"emucap-md-port-a-transaction-v1\0");
                } else if matches!(
                    bundle.manifest.runtime.system.as_str(),
                    "msx" | "msx1" | "msx2" | "msx2p"
                ) {
                    poll_stream.update(b"emucap-msx-psg-reads-v1\0");
                } else if bundle.manifest.runtime.system == "nds" {
                    poll_stream.update(b"emucap-nds-key-register-reads-v1\0");
                } else if bundle.manifest.runtime.system == "n64" {
                    poll_stream.update(b"emucap-n64-joybus-campaign-v1\0");
                } else {
                    poll_stream.update(
                        profile.map_or(&b"emucap-snes-campaign-controller-latches-v1\0"[..], |p| {
                            p.campaign_hash_domain
                        }),
                    );
                }
            }
            if campaign.is_none() && classes.iter().any(|c| c.id == context::CLASS) {
                poll_stream.update(context::HASH_DOMAIN);
            }
            if bundle.manifest.runtime.system == "psp" {
                Some(snes_controller_polls::psp::read(
                    &bundle,
                    &reference.manifest_sha256,
                    None,
                    Some(&mut poll_stream),
                    &mut psp_ring,
                )?)
            } else {
                Some(snes_controller_polls::read_interval(
                    &bundle,
                    &reference.manifest_sha256,
                    None,
                    Some(&mut poll_stream),
                )?)
            }
        } else {
            None
        };
        let window = verify_window_with_history(
            bundle,
            &reference.manifest_sha256,
            &registry,
            guest_stream.as_deref_mut(),
            &mut trace_history,
            &mut observe_event,
        )
        .with_context(|| format!("checking window {}", reference.manifest_sha256))?;
        if let Some(prior) = &campaign {
            match (&prior.aica_dma, &window.receipt.aica_wave_dma) {
                (Some(a), Some(b)) => ensure!(
                    (a.end_transfer, a.end_row) == (b.first_transfer, b.first_row),
                    "G2 DMA campaign seam differs"
                ),
                (None, None) => (),
                _ => anyhow::bail!("G2 DMA coverage changed between windows"),
            }
            ensure!(
                prior.sh4_upload_counts.is_some() == window.aica_upload_span.is_some(),
                "SH4 upload coverage changed between windows"
            );
        }
        if let Some((first, end)) = window.aica_upload_span {
            ensure!(
                previous_arm_upload.is_none_or(|last| last == first),
                "SH4 upload count differs at campaign seam"
            );
            previous_arm_upload = Some(end);
        }
        irq_edges.join(&window.irq_edges)?;
        observe(&path, &window)?;
        let trace = window.receipt;
        let ProducerCoverage::NativeOrdinals {
            cpu, clock_epoch, ..
        } = trace.producer_coverage
        else {
            anyhow::bail!("campaign requires native dispatch coverage");
        };
        let (start, end) = window
            .positions
            .context("campaign requires absolute native counters at both fences")?;
        ensure!(
            trace.f_start < trace.f_end && trace.f_end <= scope.f_end,
            "window outside declared frame interval"
        );
        ensure!(
            end.ordinal.checked_sub(start.ordinal) == Some(trace.instruction_records),
            "native interval differs from dispatch count"
        );
        if let Some(prior) = campaign.as_ref() {
            ensure!(
                prior.nds_dma_irq.is_some() == trace.nds_dma_irq.is_some()
                    && prior.nds_dma.is_some() == trace.nds_dma.is_some()
                    && prior.nds_irq.is_some() == trace.nds_irq.is_some()
                    && prior.psx_exceptions.is_some() == trace.psx_exceptions.is_some()
                    && prior.md_interrupt_service.is_some() == trace.md_interrupt_service.is_some()
                    && prior.psx_serial.is_some() == trace.psx_serial.is_some()
                    && prior.pcfx_pad_transfers.is_some() == trace.pcfx_pad_transfers.is_some()
                    && prior.saturn_intback.is_some() == trace.saturn_intback.is_some()
                    && prior.ngp_controller_port.is_some() == trace.ngp_controller_port.is_some()
                    && prior.ngp_input.is_some() == trace.ngp_input.is_some()
                    && prior.gba_irq.is_some() == trace.gba_irq.is_some()
                    && prior.pce_irq.is_some() == trace.pce_irq.is_some(),
                "IRQ coverage changed at campaign seam"
            );
            match (&prior.controller_polls, &latch) {
                (Some(previous), Some(interval)) => ensure!(
                    previous.maple_pending.map(|x| x.end)
                        == interval.maple_pending.map(|x| x.first)
                        && previous.wii_acl.map(|x| x.end) == interval.wii_acl.map(|x| x.first)
                        && previous.gc_si.map(|x| x.end) == interval.gc_si.map(|x| x.first)
                        && previous.psp_controller.map(|s| s.end_event)
                            == interval.psp_controller.map(|s| s.first_event)
                        && previous.pce_controller == interval.pce_controller
                        && previous.md_transactions.map(|x| (x.end, x.topology))
                            == interval.md_transactions.map(|x| (x.first, x.topology))
                        && previous.nes_port_topology == interval.nes_port_topology
                        && previous.end_native_count == interval.opening_native_count
                        && previous_poll_tick == Some(interval.opening_tick),
                    "controller latch seam mismatch"
                ),
                (None, None) => (),
                _ => anyhow::bail!("controller latch coverage changed between windows"),
            }
            ensure!(
                trace.origin
                    == if prior.origin == RecordingOrigin::NextVerticalInterrupt {
                        RecordingOrigin::NextVerticalInterrupt
                    } else {
                        RecordingOrigin::NextFrameBoundary
                    },
                "continuation requires the same native boundary mode"
            );
            ensure!(
                prior.runtime.launch_id == window.runtime.launch_id
                    && same_build_and_content(&prior.runtime, &window.runtime)
                    && prior.cpu == cpu
                    && prior.event_class == trace.event_class
                    && prior.clock_domain == trace.clock_domain
                    && prior.clock_epoch == clock_epoch,
                "runtime, CPU, clock domain or epoch changed between windows"
            );
            ensure!(
                prior.f_end == trace.f_start
                    && prior.end == start
                    && prior.scheduler.map(|s| s.end) == trace.scheduler.map(|s| s.start)
                    && prior.rsp_r4300.map(|s| s.end) == trace.rsp_r4300.map(|s| s.start)
                    && prior.joint_r4300_instructions.is_some()
                        == trace.joint_r4300_instructions.is_some()
                    && prior.rsp_task_records.is_some() == trace.rsp_task_records.is_some()
                    && prior.neo_scheduler.map(|s| s.end) == trace.neo_scheduler.map(|s| s.start)
                    && prior.snes_joint.map(|s| s.end) == trace.snes_joint.map(|s| s.start)
                    && prior.saturn_shared.map(|s| s.end) == trace.saturn_shared.map(|s| s.start)
                    && prior.wswan_sound_dma.map(|s| s.end)
                        == trace.wswan_sound_dma.map(|s| s.start)
                    && prior.md_scheduler.map(|s| s.end) == trace.md_scheduler.map(|s| s.start),
                "campaign seam mismatch at frame {}",
                trace.f_start
            );
        } else {
            ensure!(
                trace.origin == scope.origin && trace.f_start == scope.f_start,
                "wrong campaign origin or opening frame"
            );
        }
        let mut hash = Sha256::new();
        hash.update(b"emucap-instruction-campaign-v1\0");
        hash.update(previous_hash);
        hash.update(hex::decode(&trace.manifest_sha256)?);
        previous_hash = hash.finalize().into();
        let current = campaign.get_or_insert_with(|| CampaignReceipt {
            format: "emucap-instruction-campaign-1",
            runtime: window.runtime,
            origin: trace.origin,
            save_start: trace.save_start,
            f_start: trace.f_start,
            f_end: trace.f_start,
            cpu,
            event_class: trace.event_class,
            clock_domain: trace.clock_domain,
            clock_epoch,
            sh4_upload_counts: window.aica_upload_span,
            aica_dma: trace.aica_wave_dma.clone(),
            aica_uploads: trace.aica_uploads.clone(),
            psp_launch_module: trace.psp_primary_module.map(|module| {
                super::psp_launch_module::LaunchWindow {
                    f_end: trace.f_end,
                    module,
                }
            }),
            pce_irq: trace.pce_irq.map(super::pce_irq::Interval::start),
            md_interrupt_service: trace
                .md_interrupt_service
                .map(super::md_irq::Interval::start),
            psx_exceptions: trace
                .psx_exceptions
                .map(super::psx_exception::Interval::start),
            psx_serial: trace.psx_serial.map(super::psx_serial::Interval::start),
            pcfx_pad_transfers: trace
                .pcfx_pad_transfers
                .map(super::pcfx_pad::Interval::start),
            saturn_intback: trace.saturn_intback.map(super::saturn_pad::Interval::start),
            ngp_controller_port: trace
                .ngp_controller_port
                .map(super::ngp_port::Interval::start),
            ngp_input: trace.ngp_input.map(super::ngp_input::Interval::start),
            gba_irq: trace.gba_irq.map(super::gba_irq::Interval::start),
            nds_dma_irq: trace
                .nds_dma_irq
                .map(|s| super::nds_dma_irq::Interval::empty(s.first_sequence)),
            nds_dma: trace
                .nds_dma
                .map(|s| super::nds_dma::Interval::empty(s.first_sequence)),
            nds_irq: trace.nds_irq.map(|s| super::nds_irq::Interval {
                end_sequence: s.first_sequence,
                accepted: [0; 2],
                returned: [0; 2],
                ..s
            }),
            scheduler: trace.scheduler,
            wswan_sound_dma: trace.wswan_sound_dma,
            md_scheduler: trace.md_scheduler,
            saturn_sound: trace.saturn_sound,
            saturn_shared: trace.saturn_shared,
            rsp_r4300: trace.rsp_r4300,
            joint_r4300_instructions: trace.joint_r4300_instructions.map(|_| 0),
            rsp_task_records: trace.rsp_task_records.map(|_| 0),
            neo_sound_transfers: trace.neo_sound_transfers,
            neo_scheduler: trace.neo_scheduler,
            snes_joint: trace.snes_joint,
            start,
            end: start,
            instruction_records: 0,
            windows: 0,
            first_manifest_sha256: trace.manifest_sha256.clone(),
            last_manifest_sha256: String::new(),
            chain_sha256: String::new(),
            poll_context: latch.as_ref().and_then(|p| p.poll_context),
            controller_polls: latch.as_ref().map(|p| ControllerPollCampaign {
                first_native_count: p.opening_native_count,
                maple_pending: p.maple_pending,
                gc_si: p.gc_si,
                wii_acl: p.wii_acl,
                psp_controller: p
                    .psp_controller
                    .map(|x| snes_controller_polls::psp::Interval {
                        copies: 0,
                        end_event: x.first_event,
                        ..x
                    }),
                md_transactions: p.md_transactions,
                pce_controller: p.pce_controller,
                end_native_count: p.opening_native_count,
                polls: 0,
                replayed: 0,
                poll_stream_sha256: String::new(),
                nes_port_topology: p.nes_port_topology,
            }),
        });
        context::Coverage::join(
            &mut current.poll_context,
            latch.as_ref().and_then(|p| p.poll_context),
        )?;
        if let (Some(span), Some(p)) = (&mut current.controller_polls, latch) {
            if let (Some(interval), Some(window)) = (&mut span.maple_pending, p.maple_pending) {
                interval.end = window.end;
            }
            if let (Some(interval), Some(window)) = (&mut span.wii_acl, p.wii_acl) {
                interval.end = window.end;
            }
            if let (Some(interval), Some(window)) = (&mut span.gc_si, p.gc_si) {
                interval.end = window.end;
            }
            if let (Some(interval), Some(window)) = (&mut span.psp_controller, p.psp_controller) {
                interval.end_event = window.end_event;
                interval.copies += window.copies;
            }
            if let (Some(span), Some(window)) = (&mut span.md_transactions, p.md_transactions) {
                span.end = window.end;
            }
            if let Some(((id, index), end)) = p.joybus_replay_span {
                ensure!(
                    last_joybus_replay.is_none_or(|(old_id, old_index): (u64, u64)| (old_id == id
                        && old_index + 1 == index)
                        || (id > old_id && index == 0)),
                    "Joybus replay index changed across campaign seam"
                );
                last_joybus_replay = Some(end);
            }
            previous_poll_tick = Some(p.closing_tick);
            span.end_native_count = p.closing_native_count;
            span.polls = span.end_native_count - span.first_native_count;
            span.replayed += p.replayed;
        }
        if let (Some(span), Some(window)) = (&mut current.snes_joint, trace.snes_joint) {
            span.end = window.end;
        }
        if let (Some(total), Some(window)) = (&mut current.nds_dma_irq, trace.nds_dma_irq) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (&mut current.nds_dma, trace.nds_dma) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (&mut current.nds_irq, trace.nds_irq) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (&mut current.pce_irq, trace.pce_irq) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) =
            (&mut current.pcfx_pad_transfers, trace.pcfx_pad_transfers)
        {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (&mut current.saturn_intback, trace.saturn_intback) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (&mut current.psx_serial, trace.psx_serial) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) =
            (&mut current.ngp_controller_port, trace.ngp_controller_port)
        {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (&mut current.ngp_input, trace.ngp_input) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (&mut current.gba_irq, trace.gba_irq) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (&mut current.psx_exceptions, trace.psx_exceptions) {
            total.extend(window)?;
        }
        if let (Some(total), Some(window)) = (
            &mut current.md_interrupt_service,
            trace.md_interrupt_service,
        ) {
            total.extend(window)?;
        }
        if let (Some(total), Some(rows)) = (
            &mut current.joint_r4300_instructions,
            trace.joint_r4300_instructions,
        ) {
            *total = total
                .checked_add(rows)
                .context("joint R4300 count overflow")?;
        }
        if let (Some(total), Some(records)) =
            (&mut current.rsp_task_records, trace.rsp_task_records)
        {
            *total = total
                .checked_add(records)
                .context("RSP task count overflow")?;
        }
        ensure!(
            current.neo_sound_transfers.is_some() == trace.neo_sound_transfers.is_some(),
            "Neo Geo sound transfer profile changed"
        );
        current.neo_sound_transfers = trace.neo_sound_transfers;
        if let (Some((_, end)), Some((_, next))) =
            (&mut current.sh4_upload_counts, window.aica_upload_span)
        {
            *end = next;
        }
        if current.windows > 0 {
            if let (Some(total), Some(part)) = (&mut current.aica_uploads, &trace.aica_uploads) {
                total.closing_count = part.closing_count;
                total.first_fetch_equal += part.first_fetch_equal;
                total.first_fetch_different += part.first_fetch_different;
            }
        }
        if let (Some(a), Some(b)) = (&mut current.aica_dma, &trace.aica_wave_dma) {
            if current.windows != 0 {
                a.bytes_copied += b.bytes_copied;
                a.words_overwritten_by_sh4 += b.words_overwritten_by_sh4;
                a.first_fetch_equal += b.first_fetch_equal;
                a.first_fetch_different += b.first_fetch_different;
            }
            a.end_transfer = b.end_transfer;
            a.end_row = b.end_row;
        }
        current.windows += 1;
        current.end = end;
        if let (Some(span), Some(window)) = (current.rsp_r4300.as_mut(), trace.rsp_r4300) {
            span.end = window.end;
        }
        if let (Some(span), Some(window)) = (current.neo_scheduler.as_mut(), trace.neo_scheduler) {
            span.end = window.end;
        }
        if let (Some(span), Some(window)) = (current.saturn_shared.as_mut(), trace.saturn_shared) {
            span.end = window.end;
        }
        if let (Some(span), Some(window)) =
            (current.wswan_sound_dma.as_mut(), trace.wswan_sound_dma)
        {
            span.end = window.end;
        }
        if let (Some(span), Some(window)) = (current.md_scheduler.as_mut(), trace.md_scheduler) {
            span.end = window.end;
        }
        if let (Some(span), Some(window)) = (current.scheduler.as_mut(), trace.scheduler) {
            span.end = window.end;
        }
        if let (Some(total), Some(window)) = (current.saturn_sound.as_mut(), trace.saturn_sound) {
            total.end = window.end;
        }
        current.f_end = trace.f_end;
        current.instruction_records = end.ordinal - current.start.ordinal;
        current.last_manifest_sha256 = trace.manifest_sha256;
        if window_verified(current, scope.f_end)? {
            break;
        }
    }
    let mut campaign = campaign.context("campaign has no windows")?;
    ensure!(
        campaign.f_end == scope.f_end,
        "campaign ended before declared closing frame"
    );
    if let Some(polls) = &mut campaign.controller_polls {
        polls.poll_stream_sha256 = hex::encode(poll_stream.finalize());
    }
    campaign.chain_sha256 = hex::encode(previous_hash);
    Ok(campaign)
}

#[derive(Debug, Serialize)]
pub struct CampaignComparison {
    pub format: &'static str,
    pub dispatch_sha256: String,
    pub first: CampaignReceipt,
    pub second: CampaignReceipt,
}

/// Compare two independently verified, finite guest instruction streams.
pub fn compare_launches(first: &Path, second: &Path) -> Result<CampaignComparison> {
    let load = |index: &Path| hash_campaign(|hash| verify_stream(index, Some(hash)));
    compare_verified(load(first)?, load(second)?)
}

fn hash_campaign(
    verify: impl FnOnce(&mut Sha256) -> Result<CampaignReceipt>,
) -> Result<(CampaignReceipt, String)> {
    let mut hash = Sha256::new();
    hash.update(b"emucap-guest-dispatch-v1\0");
    let receipt = verify(&mut hash)?;
    Ok((receipt, hex::encode(hash.finalize())))
}

/// Read two consecutive JSONL campaign indexes from one stream. A flushed
/// acknowledgement releases the caller's copy of that individual bundle.
/// Only the final comparison establishes agreement between the two launches.
pub fn compare_streamed(
    mut reader: impl BufRead,
    mut acknowledgements: impl Write,
) -> Result<CampaignComparison> {
    let mut load = |campaign_number: u8| {
        hash_campaign(|hash| {
            verify_rows(
                &mut reader,
                Path::new("."),
                Some(hash),
                |_| Ok(()),
                |_, _| Ok(()),
                |campaign, declared_end| {
                    let ack = serde_json::json!({
                        "format": "emucap-verified-window-1",
                        "campaign": campaign_number,
                        "window": campaign.windows,
                        "f_end": campaign.f_end,
                        "manifest_sha256": campaign.last_manifest_sha256,
                    });
                    serde_json::to_writer(&mut acknowledgements, &ack)?;
                    writeln!(acknowledgements)?;
                    acknowledgements.flush()?;
                    Ok(campaign.f_end == declared_end)
                },
            )
        })
    };
    let first = load(1)?;
    let second = load(2)?;
    ensure!(
        read_row(&mut reader)?.is_none(),
        "unexpected rows after the second campaign"
    );
    compare_verified(first, second)
}

fn compare_verified(
    (first, first_hash): (CampaignReceipt, String),
    (second, second_hash): (CampaignReceipt, String),
) -> Result<CampaignComparison> {
    ensure!(
        first.runtime.launch_id != second.runtime.launch_id,
        "comparison requires two distinct launches"
    );
    ensure!(
        same_build_and_content(&first.runtime, &second.runtime),
        "execution build or content differs"
    );
    ensure!(
        first.start == second.start && first.end == second.end,
        "native instruction endpoints differ across launches: {:?}..{:?} vs {:?}..{:?}",
        first.start,
        first.end,
        second.start,
        second.end
    );
    ensure!(
        first.cpu == second.cpu
            && first.aica_dma == second.aica_dma
            && first.aica_uploads == second.aica_uploads
            && first.sh4_upload_counts == second.sh4_upload_counts
            && first.event_class == second.event_class
            && first.clock_domain == second.clock_domain
            && first.origin == second.origin
            && first.save_start == second.save_start
            && first.f_start == second.f_start
            && first.f_end == second.f_end
            && first.snes_joint == second.snes_joint
            && first.nds_dma_irq == second.nds_dma_irq
            && first.nds_dma == second.nds_dma
            && first.nds_irq == second.nds_irq
            && first.psp_launch_module == second.psp_launch_module
            && first.psx_exceptions == second.psx_exceptions
            && first.md_interrupt_service == second.md_interrupt_service
            && first.psx_serial == second.psx_serial
            && first.pcfx_pad_transfers == second.pcfx_pad_transfers
            && first.saturn_intback == second.saturn_intback
            && first.ngp_controller_port == second.ngp_controller_port
            && first.ngp_input == second.ngp_input
            && first.gba_irq == second.gba_irq
            && first.pce_irq == second.pce_irq
            && first.scheduler == second.scheduler
            && first.rsp_r4300 == second.rsp_r4300
            && first.joint_r4300_instructions == second.joint_r4300_instructions
            && first.rsp_task_records == second.rsp_task_records
            && first.neo_sound_transfers == second.neo_sound_transfers
            && first.neo_scheduler == second.neo_scheduler
            && first.saturn_shared == second.saturn_shared
            && first.wswan_sound_dma == second.wswan_sound_dma
            && first.md_scheduler == second.md_scheduler,
        "instruction interval or origin differs across launches"
    );
    ensure!(
        first.controller_polls == second.controller_polls
            && first.poll_context.is_some() == second.poll_context.is_some(),
        "controller latch streams differ across launches"
    );
    ensure!(
        first_hash == second_hash,
        "guest dispatch stream differs: {first_hash} vs {second_hash}"
    );
    Ok(CampaignComparison {
        format: "emucap-instruction-comparison-1",
        dispatch_sha256: first_hash,
        first,
        second,
    })
}
