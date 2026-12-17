use super::*;
pub(in crate::bundle) fn verify_checked_window(
    verified: crate::bundle::publish::VerifiedPublishedRecording,
    manifest_sha256: &str,
    registry: &EventContractRegistry,
    guest_stream: Option<&mut Sha256>,
) -> Result<VerifiedWindow> {
    verify_checked_window_observing(
        verified,
        manifest_sha256,
        registry,
        guest_stream,
        |_| Ok(()),
    )
}

/// Observers see original instruction envelopes. Use derived data only after verification succeeds.
pub(in crate::bundle) fn verify_checked_window_observing(
    verified: crate::bundle::publish::VerifiedPublishedRecording,
    manifest_sha256: &str,
    registry: &EventContractRegistry,
    guest_stream: Option<&mut Sha256>,
    observe: impl FnMut(&EventEnvelope) -> Result<()>,
) -> Result<VerifiedWindow> {
    let class = selected_profile(&verified.manifest)?.class;
    verify_window_with_history(
        verified,
        manifest_sha256,
        registry,
        guest_stream,
        &mut TraceHistory::default(),
        only_class(class, observe),
    )
}

pub(in crate::bundle) fn only_class(
    class: &'static str,
    mut observe: impl FnMut(&EventEnvelope) -> Result<()>,
) -> impl FnMut(&EventEnvelope) -> Result<()> {
    move |event| {
        if event.class == class {
            observe(event)
        } else {
            Ok(())
        }
    }
}

pub(in crate::bundle) fn verify_window_with_history(
    verified: crate::bundle::publish::VerifiedPublishedRecording,
    manifest_sha256: &str,
    registry: &EventContractRegistry,
    guest_stream: Option<&mut Sha256>,
    history: &mut TraceHistory,
    observe: impl FnMut(&EventEnvelope) -> Result<()>,
) -> Result<VerifiedWindow> {
    ensure!(
        verified
            .manifest_sha256
            .eq_ignore_ascii_case(manifest_sha256),
        "manifest digest mismatch"
    );
    let m = &verified.manifest;
    let profile = selected_profile(m)?;
    crate::bundle::wswan_sound_dma::validate_request(&m.runtime, &m.request, m.scope.origin)?;
    ensure!(
        m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached,
        "trace did not complete its requested interval"
    );
    ensure!(
        m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && m.request.warmup_frames == 0
            && m.request
                .event_filters
                .iter()
                .all(|filter| filter.event_class != profile.class
                    && Some(filter.event_class.as_str()) != profile.fence),
        "full-interval instruction trace requires unfiltered recording from the declared origin"
    );
    let events = m
        .members
        .iter()
        .find(|member| member.role == MemberRole::Events)
        .context("recording lacks event member")?;
    let scope = TraceScope {
        neo_transfer: m
            .request
            .event_classes
            .iter()
            .any(|c| c.id == crate::bundle::neogeo_transfer::CLASS),
        xbox_firmware: m.runtime.firmware_manifest_sha256.clone(),
        ps2_boot_identity: if m
            .request
            .event_classes
            .iter()
            .any(|c| c.id == crate::bundle::ps2_elf_entry::BIOS_FENCE)
        {
            m.runtime.firmware_manifest_sha256.clone()
        } else {
            m.runtime.content.sha256.clone()
        },
        dma: crate::bundle::nds_dma::selected(m)?,
        dma_irq: m
            .request
            .event_classes
            .iter()
            .any(|c| c.id == crate::bundle::nds_dma_irq::EVENT),
        irq: crate::bundle::nds_irq::selected(m)?,
        rsp_joint: profile.cpu == "rsp"
            && m.request
                .event_classes
                .iter()
                .any(|c| c.id == super::super::n64_joint::BLOCK),
        rsp_tasks: m
            .request
            .event_classes
            .iter()
            .any(|c| c.id == crate::bundle::n64_rsp_tasks::ROW),
        ngp_port: crate::bundle::ngp_port::selected(&m.runtime, &m.request, m.scope.origin)?,
        ngp_port_plan: m.request.poll_replay.clone(),
        ngp_input: crate::bundle::ngp_input::selected(&verified)?,
        psx_serial: crate::bundle::psx_serial::selected(&verified)?,
        pcfx_pad: crate::bundle::pcfx_pad::selected(&verified)?,
        saturn_pad: crate::bundle::saturn_pad::selected(&verified)?,
        gba_irq: crate::bundle::gba_irq::selected(m)?,
        psx_exceptions: crate::bundle::psx_exception::selected(m)?,
        md_irq: crate::bundle::md_irq::selected(m)?,
        pce_irq: crate::bundle::pce_irq::selected(m)?,
        saturn_scu: m
            .request
            .event_classes
            .iter()
            .any(|c| c.id == crate::bundle::saturn_scu_words::SERVICE),
        ws_dma: m
            .request
            .event_classes
            .iter()
            .any(|c| c.id == crate::bundle::wswan_sound_dma::ROW),
        md_fm: m
            .request
            .event_classes
            .iter()
            .any(|c| c.id == crate::bundle::md_fm::EVENT),
        md_bus: m
            .request
            .event_classes
            .iter()
            .any(|c| c.id == crate::bundle::md_bus_control::EVENT),
        neo_cd: m.runtime.system == "neogeo_cd",
        start: m.scope.f_start,
        end: m.scope.f_end,
        origin: m.scope.origin,
        profile,
        fenced: m
            .request
            .event_classes
            .iter()
            .any(|identity| Some(identity.id.as_str()) == profile.fence),
    };
    let (chunks, dispatch) = if profile.class == snes_joint::PROFILE.class {
        snes_joint::read(&verified, guest_stream, observe)?
    } else {
        let file =
            crate::path_safety::open_regular_member_no_follow(&verified.bundle_path, &events.path)?;
        read_trace(
            BufReader::new(file),
            &m.request.limits,
            &scope,
            &events.sha256,
            history,
            guest_stream,
            observe,
        )?
    };
    ensure!(
        dispatch
            .psp_module
            .as_ref()
            .is_none_or(|module| module.matches_runtime(&m.runtime)),
        "PSP loader image differs from launch identity"
    );
    if matches!(
        profile.class,
        crate::bundle::pce_decode::CLASS
            | crate::bundle::mednafen_fetch::PCE_CLASS
            | crate::bundle::mednafen_fetch::WS_CLASS
            | crate::bundle::md_cartridge_fetch::CLASS
            | crate::bundle::md_cartridge_fetch::STREAM
            | crate::bundle::wswan_stream::CLASS
    ) {
        ensure!(
            dispatch
                .cartridge
                .image
                .as_ref()
                .is_some_and(|(n, h)| *n == m.runtime.content.bytes
                    && Some(h.as_str()) == m.runtime.content.sha256.as_deref()),
            "native cartridge stream identity differs from managed primary input"
        );
    }
    let producer_coverage = if scope.fenced {
        dispatch.finish(profile.cpu)?
    } else {
        ProducerCoverage::Unverified {
            reason: "no native dispatch fences in selected interval",
        }
    };
    let receipt = InstructionTraceReceipt {
        format: "emucap-instruction-trace-1",
        manifest_sha256: verified.manifest_sha256,
        launch_id: m.runtime.launch_id.clone(),
        capture_id: m.capture_id.clone(),
        event_class: profile.class,
        save_start: m.request.save_start.clone(),
        clock_domain: registry.get(profile.class)?.clock_domain.clone(),
        origin: m.scope.origin,
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        events_sha256: events.sha256.clone(),
        instruction_records: chunks.iter().map(|chunk| chunk.records).sum(),
        chunk_instructions: CHUNK_INSTRUCTIONS,
        chunks,
        producer_coverage,
        aica_uploads: dispatch.aica.proof(),
        aica_wave_dma: dispatch.aica.dma.proof.clone(),
        n64_hle_entry: r4300_entry::cold_receipt(&dispatch, profile.cpu, m),
        wswan_sound_dma: scope.ws_dma.then(|| dispatch.ws_dma.result()).transpose()?,
        pce_irq: dispatch.pce_irq.receipt(scope.pce_irq, m.scope.origin)?,
        pcfx_pad_transfers: scope
            .pcfx_pad
            .as_ref()
            .map(|p| dispatch.pcfx_pad.result(p))
            .transpose()?,
        saturn_intback: scope
            .saturn_pad
            .as_ref()
            .map(|p| dispatch.saturn_pad.result(p))
            .transpose()?,
        psx_serial: scope
            .psx_serial
            .as_ref()
            .map(|_| dispatch.psx_serial.result(m.scope.origin))
            .transpose()?,
        ngp_controller_port: scope
            .ngp_port
            .then(|| {
                dispatch.ngp_port.result(
                    scope.ngp_port_plan.as_ref(),
                    m.scope.origin == RecordingOrigin::ExternalSaveAlignment,
                )
            })
            .transpose()?,
        ngp_input: scope
            .ngp_input
            .as_ref()
            .map(|_| dispatch.ngp_input.result(m.scope.origin))
            .transpose()?,
        gba_irq: scope
            .gba_irq
            .then(|| dispatch.gba_irq.result(m.scope.origin))
            .transpose()?,
        psx_exceptions: scope
            .psx_exceptions
            .then(|| dispatch.psx_exceptions.result(m.scope.origin))
            .transpose()?,
        md_interrupt_service: scope
            .md_irq
            .then(|| dispatch.md_irq.result(m.scope.origin))
            .transpose()?,
        nds_dma_irq: scope
            .dma_irq
            .then(|| dispatch.dma.lifecycle.result(dispatch.dma.result()?))
            .transpose()?,
        psp_primary_module: dispatch.psp_module,
        nds_dma: scope.dma.then(|| dispatch.dma.result()).transpose()?,
        nds_irq: scope.irq.then(|| dispatch.irq.result(m)).transpose()?,
        scheduler: dispatch.scheduler.interval(),
        saturn_sound: dispatch.saturn_sound,
        md_scheduler: dispatch.md_scheduler.interval(),
        saturn_shared: if scope.profile.class == crate::bundle::saturn_shared_interval::OP {
            Some(
                dispatch
                    .saturn_shared
                    .interval()
                    .context("missing Saturn shared RAM endpoints")?,
            )
        } else {
            None
        },
        rsp_r4300: dispatch.rsp_r4300,
        joint_r4300_instructions: scope.rsp_joint.then_some(dispatch.rsp_joint.instructions),
        rsp_task_records: scope.rsp_tasks.then_some(dispatch.rsp_tasks.records),
        neo_scheduler: dispatch.neo_scheduler.interval(),
        neo_sound_transfers: scope.neo_transfer.then(|| history.neo.summary()),
        snes_joint: dispatch.snes_joint,
    };
    Ok(VerifiedWindow {
        receipt,
        runtime: verified.manifest.runtime,
        irq_edges: dispatch.irq.edges(),
        aica_upload_span: dispatch.aica.upload_span,
        positions: dispatch.start_position.zip(dispatch.end_position),
    })
}
