use super::*;
use crate::bundle::pcfx_pad;
pub(super) fn read(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan_path: Option<&Path>,
    mut campaign: Option<&mut Sha256>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    ensure!(
        checked.manifest_sha256 == digest
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached,
        "expected complete PC-FX input recording"
    );
    let profile = pcfx_pad::selected(checked)?.context("no PC-FX pad profile")?;
    let plan = m.request.poll_replay.as_ref();
    let mut external = None;
    if let Some(path) = plan_path {
        let raw = path_safety::read_bounded_regular_file_no_follow(path, 256 * 1024)?;
        external = Some(hex::encode(Sha256::digest(&raw)));
        let entries: Vec<crate::bundle::recording_manifest::ControllerPollWord> =
            serde_json::from_slice(&raw)?;
        ensure!(
            m.request
                .poll_replay
                .as_ref()
                .is_some_and(|p| p.entries == entries),
            "external PC-FX replay differs from archive"
        );
    }
    let member = m
        .members
        .iter()
        .find(|f| f.role == MemberRole::Events)
        .context("missing PC-FX events")?;
    let mut reader = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);

    let (mut file_hash, mut stream) = (Sha256::new(), Sha256::new());
    stream.update(pcfx_pad::INPUT_HASH_DOMAIN);
    let (mut lines, mut bytes) = (0, 0);
    let mut observed = pcfx_pad::Observed::default();
    while let Some((line, whole)) = read_bounded_line(
        &mut reader,
        lines + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut file_hash,
    )? {
        let row: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            whole && row.sequence == lines,
            "invalid PC-FX input stream record"
        );
        lines += 1;
        observed.observe(&row, &profile, Some(&mut stream))?;
        if row.class == pcfx_pad::EVENT {
            if let Some(hash) = campaign.as_deref_mut() {
                pcfx_pad::hash_event(&row, hash)?;
            }
        }
    }
    ensure!(
        bytes == member.bytes && hex::encode(file_hash.finalize()) == member.sha256,
        "PC-FX input member hash mismatch"
    );
    let interval = observed.result(&profile)?;
    Ok(Receipt {
        format: "emucap-pcfx-pad-transfer-1",
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: "pcfx.pad_transfer_clock",
        clock_epoch: interval.opening.epoch,
        opening_tick: interval.opening.tick,
        closing_tick: interval.closing.tick,
        opening_native_count: interval.opening.publications,
        closing_native_count: interval.closing.publications,
        polls: interval.closing.publications - interval.opening.publications,
        replayed: interval.replayed,
        input_stream_sha256: Some(hex::encode(stream.finalize())),
        expected_replay_sha256: external,
        declared_poll_replay_sha256: plan
            .map(|p| serde_json::to_vec(p).map(|v| hex::encode(Sha256::digest(v))))
            .transpose()?,
        first_cpu_ordinal: Some(interval.opening.next_cpu_ordinal),
        end_cpu_ordinal_exclusive: Some(interval.closing.next_cpu_ordinal),
        nes_port_topology: None,
        latch_stream_sha256: None,
        p1_stream_sha256: None,
        joybus_stream_sha256: None,
        joybus_replay_span: None,
        maple_pending: None,
        wii_acl: None,
        gc_si: None,
        psp_controller: None,
        md_transactions: None,
        pce_controller: None,
        poll_context: None,
        instruction_trace: None,
    })
}
