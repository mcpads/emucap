//! Verify native controller service, its active guest instruction and adjoining frame fences.
#[path = "md_pad_receipt.rs"]
mod md;
use super::*;
use crate::bundle::recording_manifest::PollReplayFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PcePortBasis {
    pub topology: u64,
    pub cd_attached: bool,
}

fn decoded_ws(e: &EventEnvelope) -> Result<ControllerPollWord> {
    let selector = u16::try_from(get(e, "selector")?)?;
    let controller_word = u32::try_from(get(e, "applied_word")?)?;
    let buttons = u16::try_from(get(e, "native_buttons")?)?;
    let mut latch = 0;
    if selector & 1 != 0 {
        latch |= (buttons >> 4) & 15;
    }
    if selector & 2 != 0 {
        latch |= buttons & 15;
    }
    if selector & 4 != 0 {
        latch |= (buttons >> 7) & 14;
    }
    ensure!(
        crate::bundle::recording_manifest::ws_keypad_word_valid(selector, controller_word)
            && get(e, "native_word")? == u64::from(selector << 4 | latch),
        "WonderSwan keypad response differs from selector or native button matrix"
    );
    Ok(ControllerPollWord {
        xid_controls: None,
        selector,
        controller_word,
    })
}

fn decoded_pce(e: &EventEnvelope, banks: &[u8; 8], cd: bool) -> Result<ControllerPollWord> {
    let logical = get(e, "logical")?;
    let actual = get(e, "physical")?;
    ensure!(
        logical <= 0xffff
            && actual & !0x3ff == 0x1ff000
            && actual == (u64::from(banks[(logical >> 13) as usize]) << 13 | (logical & 0x1fff)),
        "PCE logical read does not map through its owning HuC6280 MPR to port zero"
    );
    let selector = get(e, "selector")?;
    let w = get(e, "applied_word")?;
    ensure!(
        selector <= 3 && w <= 255 && get(e, "native_word")? <= 255,
        "invalid PCE pad word or SEL/CLR"
    );
    let upper = if cd { 0x30 } else { 0xb0 };
    let nibble = 0xf ^ ((w >> (4 * (selector & 1))) & 0xf);
    ensure!(
        get(e, "value")? == (upper | nibble),
        "PCE returned byte differs from pad nibble and CD attachment"
    );
    Ok(ControllerPollWord {
        xid_controls: None,
        selector: selector as u16,
        controller_word: w as u32,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TransactionInterval {
    pub first: u64,
    pub end: u64,
    pub topology: u64,
}

fn get(e: &EventEnvelope, key: &str) -> Result<u64> {
    e.payload[key]
        .as_u64()
        .with_context(|| format!("missing controller port {key}"))
}

fn bit(e: &EventEnvelope, key: &str) -> Result<bool> {
    e.payload[key]
        .as_bool()
        .with_context(|| format!("missing controller port {key}"))
}

pub(super) fn read(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan: Option<&Path>,
    mut campaign: Option<&mut Sha256>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    let saved = m.scope.origin == RecordingOrigin::ExternalSaveAlignment;
    let pce = m.runtime.system == "pce";
    let ws = m.runtime.system == "wswan";
    let (cpu_class, cpu_fence, sample, fence, clock, cpu_clock, scale, format, tx_field) = if ws {
        (
            "wswan_cartridge_instruction",
            if saved {
                crate::bundle::wswan_save_boundary::FENCE
            } else {
                "wswan_cartridge_instruction_fence"
            },
            "wswan_keypad_latch_with_cpu",
            "wswan_keypad_latch_fence",
            "wswan.cpu_cycle",
            "wswan.cpu_cycle",
            1,
            PollReplayFormat::WsKeypadV1,
            "latches",
        )
    } else if pce {
        (
            "pce_cpu_instruction",
            if saved {
                "pce_save_instruction_fence"
            } else {
                "pce_instruction_fence"
            },
            "pce_controller_poll_with_cpu",
            "pce_controller_poll_fence",
            "pce.master_clock",
            "pce.master_clock",
            1,
            PollReplayFormat::PcePort0V1,
            "reads",
        )
    } else {
        (
            "md_cpu_instruction",
            if saved {
                "md_save_instruction_fence"
            } else {
                "md_instruction_fence"
            },
            "md_port0_transaction",
            "md_port0_transaction_fence",
            "md.io_master_clock",
            "md.m68k_clock",
            7,
            PollReplayFormat::MdPort0V1,
            "transactions",
        )
    };
    let required = [
        "frame_boundary",
        "frame_completed",
        cpu_class,
        cpu_fence,
        sample,
        fence,
    ];
    let declared = m.request.poll_replay.as_ref();
    let poll_field = if ws { "latches" } else { "reads" };
    let valid_origin = if ws || pce {
        matches!(
            m.scope.origin,
            RecordingOrigin::ResetRelease
                | RecordingOrigin::NextFrameBoundary
                | RecordingOrigin::ExternalSaveAlignment
        ) && m.runtime.execution_profile.is_none()
    } else {
        m.runtime.system == "md"
            && m.runtime.execution_profile.as_ref().is_some_and(|p| {
                p.id == crate::launch::mednafen::MD_REPEATABLE_PROFILE_ID
                    && p.conditions_sha256 == crate::launch::mednafen::MD_SAVE_CONDITIONS_SHA256
            })
            && (saved || m.scope.origin == RecordingOrigin::NextFrameBoundary)
    };
    ensure!(
        checked.manifest_sha256 == digest
            && m.runtime.adapter_id == "mednafen"
            && valid_origin
            && saved == m.request.save_start.is_some()
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.request.event_classes.len() == required.len()
            && required
                .iter()
                .all(|id| m.request.event_classes.iter().any(|c| c.id == *id))
            && m.request.event_filters.is_empty()
            && m.request.warmup_frames == 0
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && !(m.request.input_movie.is_some() && declared.is_some())
            && (pce || ws || m.request.input_movie.is_some() || declared.is_some())
            && declared.is_none_or(|p| p.format == format && p.valid()),
        "expected complete port-zero and active CPU recording interval"
    );
    let expected = plan
        .map(|p| -> Result<_> {
            let bytes = path_safety::read_bounded_regular_file_no_follow(p, 256 * 1024)?;
            let rows: Vec<ControllerPollWord> = serde_json::from_slice(&bytes)?;
            ensure!(
                rows.len() <= 1024 && declared.is_none_or(|p| p.entries == rows),
                "invalid external replay plan"
            );
            Ok((rows, hex::encode(Sha256::digest(bytes))))
        })
        .transpose()?;
    let member = m
        .members
        .iter()
        .find(|x| x.role == MemberRole::Events)
        .context("missing events")?;
    let mut reader = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let mut stream = Sha256::new();
    stream.update(if ws {
        b"emucap-wswan-keypad-latches-v1\0".as_slice()
    } else if pce {
        b"emucap-pce-controller-service-v1\0".as_slice()
    } else {
        b"emucap-md-port-a-transaction-v1\0".as_slice()
    });
    let mut pce_controller = None;
    let mut banks = [0u8; 8];
    let mut file = Sha256::new();
    let (mut bytes, mut seq, mut tx, mut polls, mut replayed) = (0, 0, 0, 0, 0);
    let (mut frame, mut owner, mut cpu, mut open, mut closing, mut cpu_close) =
        (None, None, None, None, None, None);
    let (mut epoch, mut cpu_open, mut previous_tick) = (None, None, None);
    while let Some((line, complete)) = read_bounded_line(
        &mut reader,
        seq + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut file,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            complete && e.sequence == seq,
            "controller event discontinuity"
        );
        seq += 1;
        if e.class == "frame_boundary" {
            ensure!(
                frame.replace(e.frame).is_none() && closing.is_none(),
                "unexpected frame boundary"
            );
            owner = None;
            continue;
        }
        ensure!(frame == Some(e.frame), "controller event outside its frame");
        let n = |k| get(&e, k);
        let tick = e.clock.tick;
        if e.class == "frame_completed" {
            frame = None;
            continue;
        }
        let ep = n("epoch")?;
        ensure!(
            *epoch.get_or_insert(ep) == ep,
            "controller native epoch changed"
        );
        if e.class == cpu_fence {
            ensure!(e.clock.domain == cpu_clock, "controller CPU fence domain");
            let ordinal = n("ordinal")?;
            let master = tick.checked_mul(scale).context("clock overflow")?;
            if bit(&e, "closing")? {
                ensure!(
                    closing == Some(master)
                        && cpu == Some(ordinal)
                        && cpu_close.replace(ordinal).is_none(),
                    "closing CPU fence differs from controller fence"
                );
            } else {
                ensure!(
                    cpu_open.replace((ordinal, master)).is_none() && cpu.replace(ordinal).is_none(),
                    "duplicate controller opening CPU fence"
                );
            }
            continue;
        }
        if e.class == cpu_class {
            let ordinal = n("ordinal")?;
            ensure!(
                open.is_some()
                    && closing.is_none()
                    && e.clock.domain == cpu_clock
                    && cpu == Some(ordinal),
                "controller guest instruction outside port zero fences"
            );
            if pce || ws {
                ensure!(
                    previous_tick.is_none_or(|port_tick| port_tick <= tick),
                    "{} port service extends beyond its owning instruction",
                    if ws { "WonderSwan" } else { "PCE" }
                );
            }
            if pce {
                const MPR: [&str; 8] = [
                    "mpr0", "mpr1", "mpr2", "mpr3", "mpr4", "mpr5", "mpr6", "mpr7",
                ];
                for (bank, key) in banks.iter_mut().zip(MPR) {
                    *bank = u8::try_from(get(&e, key)?)?;
                }
            }
            owner = Some((ordinal, tick, n("pc")?, n("opcode")?));
            cpu = ordinal.checked_add(1);
            continue;
        }
        ensure!(
            e.clock.domain == clock && previous_tick.is_none_or(|p| tick >= p),
            "controller port zero clock regressed"
        );
        previous_tick = Some(tick);
        let topo = if ws { 0 } else { n("topology")? };
        if pce {
            let basis = PcePortBasis {
                topology: topo,
                cd_attached: bit(&e, "cd_attached")?,
            };
            ensure!(
                *pce_controller.get_or_insert(basis) == basis,
                "PCE topology or CD attachment changed"
            );
        }
        if e.class == fence {
            ensure!(
                cpu == Some(n("next_cpu_ordinal")?),
                "port and CPU fence ordinal mismatch"
            );
            if bit(&e, "closing")? {
                let (_, _, basis, _) = open.context("missing opening port fence")?;
                ensure!(
                    closing.replace(tick).is_none()
                        && n(tx_field)? == tx
                        && n(poll_field)? == polls
                        && n("replay_count")? == replayed
                        && topo == basis,
                    "controller closing native counters differ from stream"
                );
            } else {
                tx = n(tx_field)?;
                polls = n(poll_field)?;
                ensure!(
                    open.replace((tx, polls, topo, tick)).is_none()
                        && cpu_open.is_some_and(|(_, t)| t == tick)
                        && n("replay_count")? == 0,
                    "opening counters or clock differ"
                );
            }
            continue;
        }
        let (_, start, basis, _) = open.context("missing opening fence")?;
        ensure!(
            e.class == sample
                && closing.is_none()
                && tx == n(tx_field)?
                && polls == n(poll_field)?
                && topo == basis
                && owner
                    == Some((
                        n("owner_ordinal")?,
                        n("owner_tick")?,
                        n("pc")?,
                        n("opcode")?
                    ))
                && n("owner_tick")? <= tick / scale,
            "controller port zero owner or counters differ"
        );
        let word = if ws {
            decoded_ws(&e)?
        } else if pce {
            decoded_pce(&e, &banks, bit(&e, "cd_attached")?)?
        } else {
            md::decoded_md(&e)?
        };
        let read = ws || pce || n("kind")? == 0;
        ensure!(
            bit(&e, "replayed")? == (read && declared.is_some())
                && ((read && declared.is_some()) || n("native_word")? == n("applied_word")?),
            "controller supplied word or replay ownership mismatch"
        );
        if read {
            let index = usize::try_from(polls - start)?;
            ensure!(
                declared.is_none_or(|p| p.entries.get(index) == Some(&word))
                    && expected
                        .as_ref()
                        .is_none_or(|(p, _)| p.get(index) == Some(&word)),
                "controller poll word or selector differs from plan"
            );
            if declared.is_some() {
                replayed += 1;
            }
            polls = polls.checked_add(1).context("poll overflow")?;
        }
        tx = tx.checked_add(1).context("transaction overflow")?;
        let mut payload = e.payload;
        payload
            .as_object_mut()
            .context("invalid controller payload")?
            .remove("epoch");
        let encoded = serde_json::to_vec(&(tick, payload))?;
        for h in std::iter::once(&mut stream).chain(campaign.as_deref_mut()) {
            h.update(&encoded);
            h.update(b"\n");
        }
    }
    let (first, start, topology, opening_tick) = open.context("missing opening fence")?;
    let end_cpu = cpu_close.context("missing closing CPU fence")?;
    ensure!(
        frame.is_none()
            && bytes == member.bytes
            && hex::encode(file.finalize()) == member.sha256
            && declared.is_none_or(|p| p.entries.len() as u64 == replayed)
            && expected
                .as_ref()
                .is_none_or(|(p, _)| p.len() as u64 == polls - start),
        "incomplete controller port zero receipt or unused plan entries"
    );
    Ok(Receipt {
        format: if ws {
            "emucap-wswan-keypad-latches-1"
        } else if pce {
            "emucap-pce-controller-service-1"
        } else {
            "emucap-md-port-a-1"
        },
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: clock,
        clock_epoch: epoch.context("missing epoch")?,
        opening_tick,
        closing_tick: closing.context("missing closing fence")?,
        opening_native_count: start,
        closing_native_count: polls,
        polls: polls - start,
        replayed,
        pce_controller,
        maple_pending: None,
        wii_acl: None,
        gc_si: None,
        psp_controller: None,
        md_transactions: (!pce && !ws).then_some(TransactionInterval {
            first,
            end: tx,
            topology,
        }),
        input_stream_sha256: Some(hex::encode(stream.finalize())),
        expected_replay_sha256: expected.map(|(_, h)| h),
        joybus_replay_span: None,
        poll_context: None,
        joybus_stream_sha256: None,
        p1_stream_sha256: None,
        nes_port_topology: None,
        latch_stream_sha256: None,
        declared_poll_replay_sha256: declared
            .map(|p| serde_json::to_vec(p).map(|b| hex::encode(Sha256::digest(b))))
            .transpose()?,
        instruction_trace: None,
        first_cpu_ordinal: cpu_open.map(|(n, _)| n),
        end_cpu_ordinal_exclusive: Some(end_cpu),
    })
}
