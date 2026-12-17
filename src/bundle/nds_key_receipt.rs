//! Validate actual ARM data reads against the immediately preceding decoder dispatch and VBlank counters.
use super::*;
use crate::bundle::nds_key_input::{selector_mask, CLOCK, FENCE, READ};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Word {
    selector: u16,
    controller_word: u32,
}

pub(super) fn read(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan: Option<&Path>,
    mut campaign: Option<&mut Sha256>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    let declared = m.request.poll_replay.as_ref();
    let required = [
        "frame_boundary",
        "frame_completed",
        "nds_scheduler_instruction",
        "nds_scheduler_instruction_fence",
        READ,
        FENCE,
    ];
    ensure!(
        digest == checked.manifest_sha256
            && m.runtime.system == "nds"
            && m.runtime.adapter_id == "desmume-nds-rust-gdb"
            && matches!(
                m.scope.origin,
                RecordingOrigin::NextFrameBoundary | RecordingOrigin::ExternalSaveAlignment
            )
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.request.event_filters.is_empty()
            && m.request.warmup_frames == 0
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && crate::bundle::nds_key_input::valid_plan(declared, true)
            && m.request.event_classes.len() == required.len()
            && required
                .iter()
                .all(|id| m.request.event_classes.iter().any(|c| c.id == *id)),
        "expected a complete dual ARM keypad interval"
    );
    let expected = plan
        .map(|path| -> Result<_> {
            let raw = path_safety::read_bounded_regular_file_no_follow(path, 256 * 1024)?;
            let words: Vec<Word> = serde_json::from_slice(&raw)?;
            ensure!(
                words.len() <= 1024
                    && words.iter().all(|w| {
                        crate::bundle::nds_key_input::selector_parts(w.selector, w.controller_word)
                            .is_some()
                    }),
                "invalid keypad replay plan"
            );
            ensure!(
                declared.is_none_or(|p| p.entries.len() == words.len()
                    && p.entries
                        .iter()
                        .zip(&words)
                        .all(|(a, b)| a.selector == b.selector
                            && a.controller_word == b.controller_word)),
                "external DS keypad plan differs from declaration"
            );
            Ok((words, hex::encode(Sha256::digest(raw))))
        })
        .transpose()?;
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
    stream.update(b"emucap-nds-key-register-reads-v1\0");
    let (mut events, mut epoch, mut cpu, mut cpu_first) = (0, None, None, None);
    let (mut opening, mut count, mut active, mut phase) = (None, 0, None, 0);
    let mut replayed = 0;
    let mut owner = None;
    let mut frame_replay = None;
    let (mut first_tick, mut closing_tick) = (None, None);
    let mut cpu_closed = false;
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
            "incomplete DS keypad event sequence"
        );
        events += 1;
        let field = |k: &str| {
            e.payload[k]
                .as_u64()
                .context("missing DS keypad coordinate")
        };
        if e.class == "frame_boundary" {
            ensure!(
                active.replace(e.frame).is_none() && (e.frame == m.scope.f_end || !cpu_closed),
                "unclosed DS keypad frame"
            );
            owner = None;
            frame_replay = None;
            phase = 0;
            continue;
        }
        ensure!(active == Some(e.frame), "key event outside its frame");
        match e.class.as_str() {
            "frame_completed" => {
                ensure!(phase == 2, "missing key fences");
                active = None;
            }
            "nds_scheduler_instruction_fence" => {
                let n = field("ordinal")?;
                let ep = field("epoch")?;
                if e.payload["closing"] == false {
                    ensure!(epoch.replace(ep).is_none(), "duplicate CPU opening");
                    cpu = Some(n);
                    cpu_first = Some(n);
                } else {
                    ensure!(
                        !cpu_closed && phase == 2 && cpu == Some(n) && epoch == Some(ep),
                        "incorrect DS closing CPU counter"
                    );
                    cpu_closed = true;
                }
            }
            "nds_scheduler_instruction" => {
                let n = field("ordinal")?;
                ensure!(
                    phase == 1
                        && !cpu_closed
                        && cpu == Some(n)
                        && epoch == Some(field("epoch")?)
                        && e.clock.tick == n,
                    "CPU dispatch outside key frame"
                );
                owner = Some([
                    n,
                    field("local_ordinal")?,
                    field("cpu_tick")?,
                    field("cpu_id")?,
                    field("pc")?,
                    field("opcode")?,
                ]);
                cpu = Some(n.checked_add(1).context("dispatch counter overflow")?);
            }
            FENCE => {
                let n = field("native_count")?;
                let ordinal = field("dispatch_ordinal")?;
                ensure!(
                    e.clock.domain == CLOCK
                        && cpu == Some(ordinal)
                        && e.clock.tick == ordinal
                        && epoch == Some(field("epoch")?),
                    "key fence CPU coordinate mismatch"
                );
                if e.payload["closing"] == false {
                    ensure!(
                        phase == 0
                            && opening.is_none_or(|_| n == count)
                            && closing_tick.is_none_or(|last| last == ordinal),
                        "key opening seam mismatch"
                    );
                    opening.get_or_insert(n);
                    first_tick.get_or_insert(ordinal);
                    count = n;
                    phase = 1;
                } else {
                    ensure!(phase == 1 && count == n, "key closing counter mismatch");
                    closing_tick = Some(ordinal);
                    phase = 2;
                }
            }
            READ => {
                let n = field("sequence")?;
                let ord = field("dispatch_ordinal")?;
                let id = field("cpu_id")?;
                let src = [
                    ord,
                    field("local_ordinal")?,
                    field("cpu_tick")?,
                    id,
                    field("pc")?,
                    field("opcode")?,
                ];
                ensure!(
                    phase == 1
                        && owner == Some(src)
                        && epoch == Some(field("epoch")?)
                        && e.clock.domain == CLOCK
                        && e.clock.tick == ord
                        && count.checked_add(1) == Some(n),
                    "key read does not belong to the preceding CPU dispatch"
                );
                let addr = field("address")?;
                let width = field("width")?;
                let (selector, mask) = selector_mask(id, addr, width)
                    .context("invalid DS keypad address or bus width")?;
                let original = field("native_word")?;
                let applied = field("controller_word")?;
                let replay = e.payload["replayed"]
                    .as_bool()
                    .context("missing replay flag")?;
                ensure!(
                    field("selector")? == selector
                        && field("replay_mask")? == u64::from(mask)
                        && (original | applied) < (1u64 << (width * 8))
                        && ((original ^ applied) & !u64::from(mask)) == 0
                        && (replay || original == applied)
                        && frame_replay.is_none_or(|r| r == replay),
                    "invalid keypad response or protected bits"
                );
                if let Some(plan) = declared {
                    ensure!(
                        replay
                            && plan
                                .entries
                                .get(replayed as usize)
                                .is_some_and(|entry| u64::from(entry.selector) == selector
                                    && u64::from(entry.controller_word) == applied),
                        "DS key response differs from declared plan"
                    );
                } else if m.scope.origin == RecordingOrigin::ExternalSaveAlignment {
                    ensure!(!replay, "undeclared restored DS keypad replay");
                }
                frame_replay = Some(replay);
                if replay {
                    if let Some((expected, _)) = &expected {
                        ensure!(
                            expected
                                .get(replayed as usize)
                                .is_some_and(|w| u64::from(w.selector) == selector
                                    && u64::from(w.controller_word) == applied),
                            "declared keypad replay word differs"
                        );
                    }
                    replayed += 1;
                }
                for v in [
                    e.frame,
                    n,
                    src[0],
                    src[1],
                    src[2],
                    src[3],
                    src[4],
                    src[5],
                    addr,
                    width,
                    selector,
                    original,
                    u64::from(mask),
                    applied,
                    u64::from(replay),
                ] {
                    stream.update(v.to_le_bytes());
                    if let Some(c) = campaign.as_deref_mut() {
                        c.update(v.to_le_bytes());
                    }
                }
                count = n;
            }
            _ => anyhow::bail!("unexpected event in DS keypad interval"),
        }
    }
    ensure!(
        cpu_closed
            && (active.is_none() || active == Some(m.scope.f_end))
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256
            && expected
                .as_ref()
                .is_none_or(|(w, _)| w.len() as u64 == replayed),
        "incomplete DS keypad stream"
    );
    let start = opening.context("missing DS keypad frame")?;
    ensure!(
        declared.is_none_or(|p| p.entries.len() as u64 == replayed),
        "incomplete declared DS keypad plan"
    );
    Ok(Receipt {
        maple_pending: None,
        wii_acl: None,
        gc_si: None,
        psp_controller: None,
        md_transactions: None,
        pce_controller: None,
        format: "emucap-nds-key-reads-1",
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: CLOCK,
        clock_epoch: epoch.context("missing CPU epoch")?,
        opening_tick: first_tick.context("missing CPU opening")?,
        closing_tick: closing_tick.context("missing CPU closing")?,
        opening_native_count: start,
        closing_native_count: count,
        polls: count - start,
        replayed,
        expected_replay_sha256: expected.map(|(_, h)| h),
        joybus_replay_span: None,
        poll_context: None,
        joybus_stream_sha256: None,
        p1_stream_sha256: None,
        input_stream_sha256: Some(hex::encode(stream.finalize())),
        nes_port_topology: None,
        latch_stream_sha256: None,
        declared_poll_replay_sha256: declared
            .map(|p| serde_json::to_vec(p).map(|v| hex::encode(Sha256::digest(v))))
            .transpose()?,
        instruction_trace: None,
        first_cpu_ordinal: cpu_first,
        end_cpu_ordinal_exclusive: cpu,
    })
}
