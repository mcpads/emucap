//! Direct two-button pad reads observed in the executing HuC6280 data-read path.
use super::*;

pub(super) fn read(checked: &VerifiedPublishedRecording, digest: &str) -> Result<Receipt> {
    let m = &checked.manifest;
    let required = [
        "frame_boundary",
        "frame_completed",
        "pce_pad_read",
        "pce_pad_read_fence",
    ];
    ensure!(
        checked.manifest_sha256 == digest
            && m.runtime.adapter_id == "mednafen"
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.request.event_filters.is_empty()
            && m.request.warmup_frames == 0
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && m.request.poll_replay.is_none()
            && m.request.event_classes.len() == required.len()
            && required
                .iter()
                .all(|id| m.request.event_classes.iter().any(|c| c.id == *id)),
        "expected a complete direct PCE pad read window"
    );
    let member = m
        .members
        .iter()
        .find(|x| x.role == MemberRole::Events)
        .context("missing events")?;
    let mut reader = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let (mut bytes, mut events) = (0, 0);
    let mut hash = Sha256::new();
    let mut input = Sha256::new();
    input.update(b"emucap-pce-direct-pad-reads-v1\0");
    let mut opening = None;
    let mut closing = None;
    let mut previous_owner = None;
    let mut next = 0;
    let mut active = None;
    while let Some((line, complete)) = read_bounded_line(
        &mut reader,
        events + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(complete && e.sequence == events, "incomplete pad stream");
        events += 1;
        let u = |k: &str| e.payload[k].as_u64().context("missing PCE pad coordinate");
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(active.replace(e.frame).is_none(), "unclosed PCE frame");
            }
            "frame_completed" => {
                ensure!(
                    active.take() == Some(e.frame)
                        && opening.is_some()
                        && (closing.is_some() == (e.frame.checked_add(1) == Some(m.scope.f_end))),
                    "misplaced PCE frame completion"
                );
            }
            "pce_pad_read_fence" => {
                ensure!(
                    active == Some(e.frame) && closing.is_none(),
                    "misplaced PCE pad fence"
                );
                let n = u("ordinal")?;
                let epoch = u("epoch")?;
                if e.payload["closing"] == false {
                    ensure!(
                        opening.is_none()
                            && e.frame == m.scope.f_start
                            && (m.scope.origin != RecordingOrigin::ResetRelease || n == 0),
                        "incorrect PCE pad opening"
                    );
                    opening = Some((n, epoch, e.clock.tick));
                    next = n;
                } else {
                    let (_, ep, _) = opening.context("missing opening fence")?;
                    ensure!(
                        epoch == ep && n == next && e.frame.checked_add(1) == Some(m.scope.f_end),
                        "incorrect PCE pad closing counter"
                    );
                    closing = Some(e.clock.tick);
                }
            }
            "pce_pad_read" => {
                let (_, ep, start) = opening.context("read before PCE pad opening")?;
                let owner = (u("owner_ordinal")?, u("owner_tick")?);
                let value = u("value")?;
                let addr = u("logical")?;
                let physical = u("physical")?;
                let pc = u("pc")?;
                let op = u("opcode")?;
                ensure!(
                    closing.is_none()
                        && active == Some(e.frame)
                        && e.frame < m.scope.f_end
                        && ep == u("epoch")?
                        && next == u("ordinal")?
                        && owner.1 >= start
                        && owner.1 <= e.clock.tick
                        && previous_owner.is_none_or(|(prev_ord, prev_tick)| {
                            if owner.0 == prev_ord {
                                owner.1 == prev_tick
                            } else {
                                owner.0 > prev_ord && owner.1 >= prev_tick
                            }
                        })
                        && addr <= 0xffff
                        && physical == (0x1fe000 | (addr & 0x1fff))
                        && (0x1ff000..=0x1ff3ff).contains(&physical)
                        && pc <= 0xffff
                        && op <= 0xff
                        && (value & !15 == 0x30 || value & !15 == 0xb0)
                        && (value & 15) == u("nibble")?,
                    "invalid PCE pad read coordinate or returned nibble"
                );
                let line = |k: &str| e.payload[k].as_bool().context("invalid pad selector");
                for v in [
                    e.frame,
                    e.clock.tick,
                    next,
                    owner.0,
                    owner.1,
                    pc,
                    op,
                    addr,
                    physical,
                    value,
                    u64::from(line("sel")?),
                    u64::from(line("clr")?),
                ] {
                    input.update(v.to_le_bytes());
                }
                previous_owner = Some(owner);
                next = next.checked_add(1).context("pad count overflow")?;
            }
            _ => anyhow::bail!("unexpected PCE pad event"),
        }
    }
    let (first, epoch, start) = opening.context("missing PCE pad fence")?;
    ensure!(
        (active.is_none() || active == Some(m.scope.f_end))
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "incomplete PCE pad member"
    );
    Ok(Receipt {
        maple_pending: None,
        wii_acl: None,
        gc_si: None,
        psp_controller: None,
        md_transactions: None,
        pce_controller: None,
        format: "emucap-pce-direct-pad-reads-1",
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: "pce.master_clock",
        clock_epoch: epoch,
        opening_tick: start,
        closing_tick: closing.context("missing final pad fence")?,
        opening_native_count: first,
        closing_native_count: next,
        polls: next - first,
        replayed: 0,
        input_stream_sha256: Some(hex::encode(input.finalize())),
        expected_replay_sha256: None,
        joybus_replay_span: None,
        poll_context: None,
        joybus_stream_sha256: None,
        p1_stream_sha256: None,
        nes_port_topology: None,
        latch_stream_sha256: None,
        declared_poll_replay_sha256: None,
        instruction_trace: None,
        first_cpu_ordinal: None,
        end_cpu_ordinal_exclusive: None,
    })
}
