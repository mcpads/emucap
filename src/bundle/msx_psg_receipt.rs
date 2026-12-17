//! Reconcile physical PSG connector samples with each frame's native count and its Z80 dispatch.
use super::*;
use crate::bundle::msx_psg::{self, CLOCK, FENCE, READ};
use crate::bundle::msx_save_boundary;
use crate::bundle::recording_manifest::{ControllerPollReplay, PollReplayFormat};

pub(super) fn read(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan_path: Option<&Path>,
    mut campaign: Option<&mut Sha256>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    let declared = m.request.poll_replay.as_ref();
    ensure!(
        checked.manifest_sha256 == digest
            && m.runtime.adapter_id == "openmsx-rust-xml"
            && matches!(m.runtime.system.as_str(), "msx" | "msx1" | "msx2" | "msx2p")
            && matches!(
                m.scope.origin,
                RecordingOrigin::NextFrameBoundary | RecordingOrigin::ExternalSaveAlignment
            )
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.request.input_movie.is_none()
            && m.request.event_arming.is_empty()
            && m.request.event_filters.is_empty()
            && m.request.warmup_frames == 0
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && msx_psg::selected(&m.request.event_classes)
            && msx_psg::valid_plan(declared),
        "expected a complete Z80 and PSG capture"
    );
    let external = plan_path
        .map(|path| -> Result<_> {
            let raw = path_safety::read_bounded_regular_file_no_follow(path, 256 * 1024)?;
            let plan = ControllerPollReplay {
                format: PollReplayFormat::MsxPsgV1,
                entries: serde_json::from_slice(&raw)?,
            };
            ensure!(
                plan.valid() && declared == Some(&plan),
                "external PSG plan differs from declared plan"
            );
            Ok(hex::encode(Sha256::digest(raw)))
        })
        .transpose()?;
    let member = m
        .members
        .iter()
        .find(|m| m.role == MemberRole::Events)
        .context("missing PSG events")?;
    let mut r = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let mut hash = Sha256::new();
    let mut stream = Sha256::new();
    stream.update(b"emucap-msx-psg-reads-v1\0");
    let (mut bytes, mut events, mut replayed) = (0, 0, 0usize);
    let (mut cpu, mut cpu_first, mut epoch) = (None, None, None);
    let (mut count, mut first_count, mut first_tick) = (None, None, None);
    let mut tick = 0;
    let mut last_fence_tick = None;
    let mut frame = m.scope.f_start;
    let mut inside = false;
    let mut psg_open = false;
    let mut psg_closed = false;
    let mut cpu_closed = false;
    let mut owner = None;
    let mut pending_a = None;
    while let Some((line, whole)) = read_bounded_line(
        &mut r,
        events + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            whole && e.sequence == events && e.frame == frame && frame < m.scope.f_end,
            "invalid PSG frame or sequence"
        );
        events += 1;
        if e.class == "frame_boundary" {
            ensure!(!inside && !cpu_closed, "unexpected PSG frame opening");
            inside = true;
            psg_closed = false;
            owner = None;
            continue;
        }
        ensure!(inside, "event outside PSG frame");
        if e.class == "frame_completed" {
            ensure!(
                psg_closed && !psg_open && cpu_closed == (frame + 1 == m.scope.f_end),
                "incomplete PSG frame"
            );
            inside = false;
            frame += 1;
            continue;
        }
        let field = |key: &str| {
            e.payload[key]
                .as_u64()
                .with_context(|| format!("missing PSG field {key}"))
        };
        let ep = field("epoch")?;
        ensure!(
            e.clock.domain == CLOCK
                && e.clock.tick >= tick
                && ep > 0
                && epoch.is_none_or(|v| v == ep),
            "PSG epoch or clock differs"
        );
        tick = e.clock.tick;
        match e.class.as_str() {
            msx_save_boundary::FENCE => {
                let n = field("ordinal")?;
                if cpu.is_none() {
                    ensure!(
                        e.payload["closing"] == false && !psg_open && !psg_closed,
                        "missing Z80 opening"
                    );
                    cpu = Some(n);
                    cpu_first = cpu;
                    epoch = Some(ep);
                    first_tick = Some(tick);
                } else {
                    ensure!(
                        e.payload["closing"] == true
                            && cpu == Some(n)
                            && psg_closed
                            && !cpu_closed
                            && last_fence_tick == Some(tick),
                        "invalid closing Z80 fence"
                    );
                    cpu_closed = true;
                }
            }
            FENCE => {
                let n = field("sequence")?;
                ensure!(
                    cpu == Some(field("ordinal")?)
                        && count.is_none_or(|prev| prev == n)
                        && !cpu_closed
                        && !psg_closed,
                    "PSG fence differs from native read or dispatch count"
                );
                if !psg_open {
                    ensure!(e.payload["closing"] == false, "missing PSG opening");
                    ensure!(
                        last_fence_tick.or(first_tick) == Some(tick),
                        "PSG opening tick differs from the preceding fence"
                    );
                    if first_count.is_none() {
                        first_count = Some(n);
                    }
                    count = Some(n);
                    psg_open = true;
                } else {
                    ensure!(e.payload["closing"] == true, "missing PSG close");
                    psg_open = false;
                    psg_closed = true;
                    last_fence_tick = Some(tick);
                }
            }
            msx_save_boundary::INSTRUCTION => {
                let n = field("ordinal")?;
                let pc = field("pc")?;
                let af = field("af")?;
                ensure!(
                    psg_open && !cpu_closed && cpu == Some(n),
                    "Z80 dispatch outside PSG fences"
                );
                if let Some((following, value)) = pending_a.take() {
                    ensure!(
                        pc != following || af >> 8 == value,
                        "following Z80 accumulator differs from PSG bus return"
                    );
                }
                owner = Some((n, field("opcode")?, pc, af, field("bc")?));
                cpu = Some(n.checked_add(1).context("Z80 count overflow")?);
            }
            READ => {
                let (n, opcode, pc, af, bc) =
                    owner.take().context("PSG read without a Z80 instruction")?;
                let seq = field("sequence")?;
                let address = field("io_address")?;
                let mode = field("address_mode")?;
                // DD/FD can precede an otherwise unmodified input instruction.
                let prefixed = matches!(opcode, 0xdd | 0xfd);
                let expected_address = match mode {
                    0 if prefixed || opcode == 0xdb => (af & 0xff00) | 0xa2,
                    1 if prefixed || opcode == 0xed => bc,
                    2 if prefixed || opcode == 0xed => bc.wrapping_sub(0x100) & 0xffff,
                    _ => anyhow::bail!("PSG address mode disagrees with the Z80 opcode"),
                };
                ensure!(
                    address == expected_address,
                    "PSG address disagrees with the Z80 registers"
                );
                let selector = field("selector")?;
                let pins = field("pins")?;
                let word = field("controller_word")?;
                let fixed = field("fixed_bits")?;
                let response = field("response")?;
                ensure!(
                    psg_open
                        && count == Some(seq)
                        && n == field("owner")?
                        && msx_psg::valid_sample(address, selector, pins, word, fixed, response)
                        && e.payload["replayed"] == declared.is_some(),
                    "invalid PSG owner, pin mix or response"
                );
                if opcode == 0xdb {
                    pending_a = Some(((pc + 2) & 65535, response));
                }
                if let Some(plan) = declared {
                    ensure!(
                        plan.entries
                            .get(replayed)
                            .is_some_and(|p| u64::from(p.selector) == selector
                                && u64::from(p.controller_word) == word),
                        "supplied replay differs from PSG declaration"
                    );
                    replayed += 1;
                } else {
                    ensure!(pins & 63 == word, "unplanned PSG input replacement");
                }
                count = Some(seq.checked_add(1).context("PSG count overflow")?);
                for v in [
                    frame,
                    seq,
                    n,
                    tick,
                    address,
                    mode,
                    selector,
                    pins,
                    word,
                    fixed,
                    response,
                    u64::from(declared.is_some()),
                ] {
                    stream.update(v.to_le_bytes());
                    if let Some(dest) = campaign.as_deref_mut() {
                        dest.update(v.to_le_bytes());
                    }
                }
            }
            _ => anyhow::bail!("unexpected class in PSG capture"),
        }
    }
    ensure!(
        frame == m.scope.f_end
            && !inside
            && cpu_closed
            && declared.is_none_or(|p| p.entries.len() == replayed)
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "incomplete PSG input stream"
    );
    let start = first_count.context("missing native PSG opening")?;
    let end = count.context("missing native PSG closing")?;
    Ok(Receipt {
        format: "emucap-msx-psg-reads-1",
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: CLOCK,
        clock_epoch: epoch.context("missing epoch")?,
        opening_tick: first_tick.context("missing opening tick")?,
        closing_tick: tick,
        opening_native_count: start,
        closing_native_count: end,
        polls: end - start,
        replayed: replayed as u64,
        expected_replay_sha256: external,
        declared_poll_replay_sha256: declared
            .map(|p| serde_json::to_vec(p).map(|v| hex::encode(Sha256::digest(v))))
            .transpose()?,
        input_stream_sha256: Some(hex::encode(stream.finalize())),
        first_cpu_ordinal: cpu_first,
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
