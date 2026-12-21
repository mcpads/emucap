//! Validate successful PIF responses against independent rendered-fence counts and dispatch order.
use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Word {
    selector: u32,
    controller_word: u32,
}

pub(super) fn read(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan: Option<&Path>,
    mut campaign: Option<&mut Sha256>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    let required = [
        "frame_boundary",
        "frame_completed",
        "n64_r4300_instruction",
        "n64_r4300_instruction_fence",
        "n64_joybus_response",
        "n64_joybus_fence",
    ];
    ensure!(
        digest == checked.manifest_sha256
            && m.runtime.system == "n64"
            && m.runtime.adapter_id == "mupen64plus-native"
            && match m.scope.origin {
                RecordingOrigin::NextFrameBoundary => m.request.poll_replay.is_none(),
                RecordingOrigin::ExternalSaveAlignment =>
                    m.request
                        .save_start
                        .as_ref()
                        .is_some_and(|s| s.r4300().is_some())
                        && m.request.poll_replay.as_ref().is_none_or(|p| p.format
                            == crate::bundle::recording_manifest::PollReplayFormat::N64Port0V1
                            && p.valid()),
                _ => false,
            }
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.request.event_filters.is_empty()
            && m.request.warmup_frames == 0
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && m.request.event_classes.len() == required.len()
            && required
                .iter()
                .all(|id| m.request.event_classes.iter().any(|c| c.id == *id)),
        "expected complete rendered R4300 and Joybus interval"
    );
    let expected = plan
        .map(|path| -> Result<_> {
            let raw = path_safety::read_bounded_regular_file_no_follow(path, 256 * 1024)?;
            let words: Vec<Word> = serde_json::from_slice(&raw)?;
            ensure!(
                words.len() <= 1024
                    && words
                        .iter()
                        .all(|w| w.selector == 1 && w.controller_word & 0xc000 == 0),
                "invalid Joybus replay plan"
            );
            Ok((words, hex::encode(Sha256::digest(raw))))
        })
        .transpose()?;
    let declared = m.request.poll_replay.as_ref();
    if let (Some(d), Some((rows, _))) = (declared, &expected) {
        ensure!(
            d.entries.len() == rows.len()
                && d.entries
                    .iter()
                    .zip(rows)
                    .all(|(a, b)| a.controller_word == b.controller_word),
            "supplied Joybus plan differs from declared plan"
        );
    }
    let member = m
        .members
        .iter()
        .find(|x| x.role == MemberRole::Events)
        .context("missing event member")?;
    let mut r = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let mut bytes = 0;
    let mut hash = Sha256::new();
    let mut stream = Sha256::new();
    stream.update(b"emucap-n64-port-zero-joybus-v1\0");
    let (mut events, mut epoch, mut cpu, mut cpu_first) = (0, None, None, None);
    let (mut opening, mut count, mut active, mut phase) = (None, 0, None, 0);
    let (mut replayed, mut last_replay, mut last_tick) = (0, None, None);
    let mut first_replay = None;
    let (mut first_tick, mut closing_tick) = (None, None);
    while let Some((line, complete)) = read_bounded_line(
        &mut r,
        events + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            complete && e.sequence == events,
            "incomplete Joybus event sequence"
        );
        events += 1;
        let field = |s: &str| e.payload[s].as_u64().context("missing Joybus coordinate");
        if e.class == "frame_boundary" {
            ensure!(active.replace(e.frame).is_none(), "unclosed Joybus frame");
            phase = 0;
            continue;
        }
        ensure!(active == Some(e.frame), "event outside Joybus frame");
        match e.class.as_str() {
            "frame_completed" => {
                ensure!(phase == 2, "absent Joybus frame fences");
                active = None;
            }
            "n64_r4300_instruction_fence" => {
                let n = field("ordinal")?;
                let ep = field("epoch")?;
                if e.payload["closing"] == false {
                    ensure!(epoch.replace(ep).is_none(), "duplicate CPU fence");
                    cpu = Some(n);
                    cpu_first = Some(n);
                } else {
                    ensure!(
                        cpu == Some(n) && epoch == Some(ep) && phase == 2,
                        "wrong R4300 closing coordinate"
                    );
                }
            }
            "n64_r4300_instruction" => {
                ensure!(
                    phase == 1 && cpu == Some(field("ordinal")?) && epoch == Some(field("epoch")?),
                    "R4300 row outside Joybus frame"
                );
                cpu = Some(
                    field("ordinal")?
                        .checked_add(1)
                        .context("ordinal overflow")?,
                );
            }
            "n64_joybus_fence" => {
                let n = field("sequence")?;
                ensure!(
                    last_tick.is_none_or(|t| t <= e.clock.tick)
                        && cpu == Some(field("next_dispatch_ordinal")?)
                        && epoch == Some(field("epoch")?),
                    "wrong Joybus fence coordinate"
                );
                if e.payload["closing"] == false {
                    ensure!(
                        phase == 0 && opening.is_none_or(|_| count == n),
                        "Joybus opening seam mismatch"
                    );
                    ensure!(
                        closing_tick.is_none_or(|t| t == e.clock.tick),
                        "Joybus clock seam mismatch"
                    );
                    first_tick.get_or_insert(e.clock.tick);
                    opening.get_or_insert(n);
                    count = n;
                    phase = 1;
                } else {
                    ensure!(phase == 1 && count == n, "Joybus closing count mismatch");
                    closing_tick = Some(e.clock.tick);
                    phase = 2;
                }
                last_tick = Some(e.clock.tick);
            }
            "n64_joybus_response" => {
                let n = field("sequence")?;
                let next = field("next_dispatch_ordinal")?;
                let word = field("controller_word")?;
                let replay = e.payload["replayed"]
                    .as_bool()
                    .context("missing replay flag")?;
                let id = field("replay_id")?;
                let index = field("replay_index")?;
                ensure!(
                    phase == 1
                        && count.checked_add(1) == Some(n)
                        && cpu == Some(next)
                        && epoch == Some(field("epoch")?)
                        && word <= u32::MAX.into()
                        && word & 0xc000 == 0
                        && last_tick.is_none_or(|t| t <= e.clock.tick),
                    "Joybus response order, clock or word differs"
                );
                count = n;
                last_tick = Some(e.clock.tick);
                ensure!(
                    m.scope.origin != RecordingOrigin::ExternalSaveAlignment
                        || !replay
                        || declared.is_some(),
                    "save-backed Joybus response has no declared replay"
                );
                if let Some(plan) = declared {
                    let position = (n - opening.context("missing Joybus open")? - 1) as usize;
                    let planned = plan.entries.get(position);
                    ensure!(
                        match planned {
                            Some(w) =>
                                replay
                                    && index == position as u64
                                    && last_replay.is_none_or(|(old, _)| old == id)
                                    && word == u64::from(w.controller_word),
                            None => !replay,
                        },
                        "committed Joybus response differs from declared replay"
                    );
                }
                if replay {
                    ensure!(
                        id > 0
                            && index < 1024
                            && last_replay.is_none_or(|(prior, last): (u64, u64)| (id == prior
                                && index == last + 1)
                                || (id > prior && index == 0)),
                        "invalid Joybus replay provenance"
                    );
                    if let Some((words, _)) = &expected {
                        ensure!(
                            words
                                .get(replayed as usize)
                                .is_some_and(|w| u64::from(w.controller_word) == word),
                            "expected Joybus replay differs"
                        );
                    }
                    replayed += 1;
                    first_replay.get_or_insert((id, index));
                    last_replay = Some((id, index));
                } else {
                    ensure!(id == 0 && index == 0, "unexpected Joybus replay provenance");
                }
                for v in [
                    e.frame,
                    next,
                    n,
                    e.clock.tick,
                    word,
                    u64::from(replay),
                    index,
                ] {
                    stream.update(v.to_le_bytes());
                    if let Some(h) = campaign.as_deref_mut() {
                        h.update(v.to_le_bytes());
                    }
                }
            }
            _ => anyhow::bail!("unexpected Joybus event"),
        }
    }
    ensure!(
        active.is_none()
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256
            && declared.is_none_or(|p| p.entries.len() as u64 == replayed)
            && expected
                .as_ref()
                .is_none_or(|(w, _)| w.len() as u64 == replayed),
        "incomplete Joybus interval"
    );
    let start = opening.context("missing Joybus opening")?;
    Ok(Receipt {
        maple_pending: None,
        wii_acl: None,
        gc_si: None,
        psp_controller: None,
        md_transactions: None,
        pce_controller: None,
        format: "emucap-n64-joybus-1",
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: "mupen64plus.committed_count",
        clock_epoch: epoch.context("missing CPU epoch")?,
        opening_tick: first_tick.context("missing CPU opening")?,
        closing_tick: closing_tick.context("missing CPU closing")?,
        opening_native_count: start,
        closing_native_count: count,
        polls: count - start,
        replayed,
        expected_replay_sha256: expected.map(|(_, h)| h),
        joybus_replay_span: first_replay.zip(last_replay),
        poll_context: None,
        joybus_stream_sha256: Some(hex::encode(stream.finalize())),
        p1_stream_sha256: None,
        input_stream_sha256: None,
        nes_port_topology: None,
        latch_stream_sha256: None,
        declared_poll_replay_sha256: declared
            .map(|p| serde_json::to_vec(p).map(|bytes| hex::encode(Sha256::digest(bytes))))
            .transpose()?,
        instruction_trace: None,
        first_cpu_ordinal: cpu_first,
        end_cpu_ordinal_exclusive: cpu,
    })
}
