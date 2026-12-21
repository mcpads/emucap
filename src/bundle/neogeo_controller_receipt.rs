//! Reconcile each screen frame's independently counted 68000 program-space controller reads.
use super::*;
use crate::bundle::neogeo_controller::{self as pad, CLOCK, FENCE, READ};
use crate::bundle::neogeo_save_boundary as saved;
use crate::bundle::recording_manifest::{ControllerPollReplay, PollReplayFormat};

pub(super) fn read(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan_path: Option<&Path>,
    mut campaign: Option<&mut Sha256>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    let plan = m.request.poll_replay.as_ref();
    ensure!(
        checked.manifest_sha256 == digest
            && pad::selected(&m.request.event_classes)
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached,
        "expected complete joint Neo Geo controller profile"
    );
    pad::validate_request(&m.runtime, &m.request, m.scope.origin)?;
    let external = plan_path
        .map(|path| -> Result<_> {
            let bytes = path_safety::read_bounded_regular_file_no_follow(path, 256 * 1024)?;
            let supplied = ControllerPollReplay {
                format: PollReplayFormat::NeoGeoControllerV1,
                entries: serde_json::from_slice(&bytes)?,
            };
            ensure!(
                pad::valid_machine_plan(&m.runtime.system, Some(&supplied))
                    && Some(&supplied) == plan,
                "external Neo Geo replay plan differs"
            );
            Ok(hex::encode(Sha256::digest(bytes)))
        })
        .transpose()?;
    let member = m
        .members
        .iter()
        .find(|f| f.role == MemberRole::Events)
        .context("missing Neo Geo events")?;
    let mut reader = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let mut file_hash = Sha256::new();
    let mut stream = Sha256::new();
    stream.update(pad::HASH_DOMAIN);
    let (mut bytes, mut lines, mut consumed) = (0, 0, 0);
    let (mut first, mut cpu, mut epoch) = (None, None, None);
    let (mut first_count, mut next_count, mut frame_count) = (None, None, 0);
    let (mut tick, mut fence_tick) = (None, None);
    let mut frame = m.scope.f_start;
    let mut frame_open = false;
    let mut pad_open = false;
    let mut pad_closed = false;
    let mut cpu_closed = false;
    let restored = m.scope.origin == RecordingOrigin::ExternalSaveAlignment;
    let cpu_fence = if restored {
        saved::FENCE
    } else {
        pad::FRAME_FENCE
    };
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
            whole && row.sequence == lines && row.frame == frame && frame < m.scope.f_end,
            "Neo Geo event order or frame differs"
        );
        lines += 1;
        if row.class == "frame_boundary" {
            ensure!(
                !frame_open && !cpu_closed,
                "unexpected Neo Geo frame opening"
            );
            frame_open = true;
            pad_closed = false;
            continue;
        }
        ensure!(frame_open, "Neo Geo event outside frame");
        if row.class == "frame_completed" {
            ensure!(
                !pad_open && pad_closed && cpu_closed == (frame + 1 == m.scope.f_end),
                "incomplete Neo Geo frame"
            );
            frame_open = false;
            frame += 1;
            continue;
        }
        let number = |name: &str| {
            row.payload[name]
                .as_u64()
                .with_context(|| format!("missing Neo Geo {name}"))
        };
        let ep = number("epoch")?;
        let t = row.clock.tick;
        ensure!(
            row.clock.domain == CLOCK
                && tick.is_none_or(|last| last <= t)
                && ep > 0
                && epoch.is_none_or(|v| v == ep),
            "Neo Geo device clock or epoch differs"
        );
        tick = Some(t);
        match row.class.as_str() {
            id if id == cpu_fence => {
                let n = number("ordinal")?;
                if first.is_none() {
                    ensure!(
                        lines == 2 && row.payload["closing"] == false && (!restored || n == 0),
                        "missing Neo Geo CPU opening"
                    );
                    first = Some((n, t));
                    cpu = Some(n);
                    epoch = Some(ep);
                    fence_tick = Some(t);
                } else {
                    ensure!(
                        !cpu_closed
                            && !pad_open
                            && pad_closed
                            && cpu == Some(n)
                            && row.payload["closing"] == true
                            && fence_tick == Some(t),
                        "invalid Neo Geo CPU seal"
                    );
                    cpu_closed = true;
                }
            }
            FENCE => {
                let n = number("ordinal")?;
                ensure!(
                    cpu == Some(number("next_cpu_ordinal")?)
                        && next_count.is_none_or(|v| v == n)
                        && !pad_closed
                        && !cpu_closed,
                    "Neo Geo fence differs from native read or CPU count"
                );
                if pad_open {
                    ensure!(
                        row.payload["closing"] == true && n - frame_count <= 8192,
                        "invalid Neo Geo read closing fence or native capacity"
                    );
                    pad_closed = true;
                    pad_open = false;
                    fence_tick = Some(t);
                } else {
                    ensure!(
                        row.payload["closing"] == false
                            && fence_tick == Some(t)
                            && (first_count.is_some() || !restored || n == 0),
                        "invalid Neo Geo read opening fence"
                    );
                    first_count.get_or_insert(n);
                    next_count = Some(n);
                    frame_count = n;
                    pad_open = true;
                }
            }
            saved::CPU => {
                let n = number("ordinal")?;
                ensure!(
                    pad_open && cpu == Some(n),
                    "68000 dispatch outside controller interval"
                );
                cpu = Some(n.checked_add(1).context("Neo Geo CPU ordinal overflow")?);
            }
            READ => {
                let p: pad::Read = serde_json::from_value(row.payload)?;
                ensure!(
                    pad_open
                        && next_count == Some(p.index)
                        && cpu == Some(p.next_cpu_ordinal)
                        && Some(p.epoch) == epoch,
                    "Neo Geo read count or next CPU coordinate differs"
                );
                let entry = plan
                    .map(|r| {
                        r.entries
                            .get(consumed)
                            .context("undeclared Neo Geo read after replay plan")
                    })
                    .transpose()?;
                p.validate(&m.runtime.system, entry)?;
                next_count = Some(
                    p.index
                        .checked_add(1)
                        .context("Neo Geo read index overflow")?,
                );
                consumed += usize::from(p.replayed);
                // Equal device ticks are kept in actual CPU/read merge order. Exclude only the launch epoch.
                for v in [
                    frame,
                    t,
                    p.index,
                    p.next_cpu_ordinal,
                    u64::from(p.address),
                    u64::from(p.selector),
                    u64::from(p.mem_mask),
                    u64::from(p.replay_mask),
                    u64::from(p.native_word),
                    u64::from(p.supplied_word),
                    u64::from(p.applied_word),
                    u64::from(p.replayed),
                ] {
                    stream.update(v.to_le_bytes());
                    if let Some(out) = campaign.as_deref_mut() {
                        out.update(v.to_le_bytes());
                    }
                }
            }
            _ => anyhow::bail!("unexpected Neo Geo controller class"),
        }
    }
    ensure!(
        cpu_closed
            && !frame_open
            && frame == m.scope.f_end
            && plan.is_none_or(|p| p.entries.len() == consumed)
            && bytes == member.bytes
            && hex::encode(file_hash.finalize()) == member.sha256,
        "incomplete Neo Geo read interval or unconsumed plan"
    );
    let (first_cpu, opening_tick) = first.context("missing 68000 opening")?;
    let start = first_count.context("missing Neo Geo read opening")?;
    let end = next_count.context("missing Neo Geo read closing")?;
    Ok(Receipt {
        format: "emucap-neogeo-controller-reads-1",
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: CLOCK,
        clock_epoch: epoch.context("missing epoch")?,
        opening_tick,
        closing_tick: fence_tick.context("missing closing tick")?,
        opening_native_count: start,
        closing_native_count: end,
        polls: end - start,
        replayed: consumed as u64,
        input_stream_sha256: Some(hex::encode(stream.finalize())),
        expected_replay_sha256: external,
        declared_poll_replay_sha256: plan
            .map(|p| serde_json::to_vec(p).map(|v| hex::encode(Sha256::digest(v))))
            .transpose()?,
        first_cpu_ordinal: Some(first_cpu),
        end_cpu_ordinal_exclusive: cpu,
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
