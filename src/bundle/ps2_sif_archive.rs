//! Reconstruct both native FIFO histories across caller-pinned VSync windows.
use super::event::{read_bounded_line, EventEnvelope};
use super::instruction_trace::number;
use super::publish::verify_published_recording;
use super::recording_manifest::{ExecutionOutcome, Integrity, MemberRole, RecordingOrigin};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;

pub const WORD: &str = "ps2_sif_fifo_word";
pub const FENCE: &str = "ps2_sif_fifo_fence";
pub(crate) const FIFO: [&str; 10] = [
    "sif0_writes",
    "sif0_reads",
    "sif0_resident",
    "sif0_read_slot",
    "sif0_write_slot",
    "sif1_writes",
    "sif1_reads",
    "sif1_resident",
    "sif1_read_slot",
    "sif1_write_slot",
];
pub(crate) const CPU: [&str; 8] = [
    "ee_next",
    "ee_pc",
    "ee_opcode",
    "ee_tick",
    "iop_next",
    "iop_pc",
    "iop_opcode",
    "iop_tick",
];
fn fields<const N: usize>(e: &EventEnvelope, keys: [&str; N]) -> Result<[u64; N]> {
    let mut result = [0; N];
    for (out, k) in result.iter_mut().zip(keys) {
        *out = number(e, k)?;
    }
    Ok(result)
}
fn anchors(prev: [u64; 8], next: [u64; 8]) -> Result<()> {
    for (a, b) in prev.as_chunks::<4>().0.iter().zip(next.as_chunks::<4>().0) {
        ensure!(
            a[0] <= b[0]
                && (a[0] != b[0] || a == b)
                && (b[0] != 0 || b == &[0; 4])
                && b[1] <= u64::from(u32::MAX)
                && b[2] <= u64::from(u32::MAX),
            "stale or fabricated CPU instruction anchor"
        );
    }
    Ok(())
}
#[derive(Default, PartialEq, Debug)]
struct Cursor {
    epoch: u64,
    ordinal: u64,
    fifo: [u64; 10],
    cpu: [u64; 8],
}
impl Cursor {
    fn parse(e: &EventEnvelope) -> Result<Self> {
        let c = Self {
            epoch: number(e, "epoch")?,
            ordinal: number(e, "ordinal")?,
            fifo: fields(e, FIFO)?,
            cpu: fields(e, CPU)?,
        };
        anchors([0; 8], c.cpu)?;
        let mut sum = 0u64;
        for [w, r, n, rp, wp] in c.fifo.as_chunks::<5>().0 {
            ensure!(
                *n <= 128 && *rp < 128 && *wp < 128 && (rp + n) % 128 == *wp,
                "invalid FIFO pointer/occupancy"
            );
            sum = sum
                .checked_add(*w)
                .and_then(|v| v.checked_add(*r))
                .context("FIFO counter overflow")?;
        }
        ensure!(
            c.epoch > 0 && c.ordinal == sum && e.clock.tick == sum,
            "independent native FIFO counters disagree"
        );
        Ok(c)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    bundle_path: PathBuf,
    manifest_sha256: String,
}
pub fn verify(
    mut input: impl BufRead,
    start: u64,
    frames: u64,
    require_cpu_lanes: bool,
) -> Result<Value> {
    ensure!((1..=1_000_000).contains(&frames), "invalid campaign length");
    let end = start.checked_add(frames).context("extent overflow")?;
    let registry = EventContractRegistry::builtin()?;
    let mut runtime = None;
    let mut with_lanes = None;
    let mut lanes = super::ps2_sif_lanes::Lanes::default();
    let (mut frame, mut total, mut windows) = (start, 0u64, 0);
    let mut c: Option<Cursor> = None;
    let mut slots = [[None; 128]; 2];
    let mut base = [0; 2];
    let mut first = None;
    let mut words_hash = Sha256::new();
    words_hash.update(b"PS2SIF-WORDS01");
    let mut hash = Sha256::new();
    hash.update(b"PS2SIF01");
    loop {
        let mut line = String::new();
        if input.by_ref().take(16385).read_line(&mut line)? == 0 {
            break;
        }
        ensure!(
            line.len() <= 16384 && line.ends_with('\n'),
            "invalid pinned window reference"
        );
        let pin: Pin = serde_json::from_str(&line)?;
        let checked = verify_published_recording(&pin.bundle_path, &registry)?;
        let m = &checked.manifest;
        let r = &m.runtime;
        let q = &m.request;
        let ids = super::ps2_sif_lanes::CLASSES;
        let joint = ids
            .iter()
            .any(|id| q.event_classes.iter().any(|e| e.id == *id));
        ensure!(
            !require_cpu_lanes || joint,
            "complete EE/IOP instruction lanes required"
        );
        ensure!(
            !joint
                || ids
                    .iter()
                    .all(|id| q.event_classes.iter().any(|e| e.id == *id)),
            "incomplete joint SIF CPU classes"
        );
        ensure!(
            with_lanes.replace(joint).is_none_or(|v| v == joint),
            "changed SIF lane scope at seam"
        );
        let profile = crate::launch::pcsx2::Secondary::Iop.identity();
        ensure!(
            checked.manifest_sha256 == pin.manifest_sha256
                && r.system == "ps2"
                && r.adapter_id == "pcsx2-rust-pine"
                && r.execution_profile.as_ref().is_some_and(
                    |p| p.id == profile.id && p.conditions_sha256 == profile.conditions_sha256
                )
                && [
                    r.content.sha256.as_deref(),
                    r.firmware_manifest_sha256.as_deref(),
                    r.runtime_components_sha256.as_deref(),
                    Some(&r.emulator_build),
                    Some(&r.emulator_patchset_sha256)
                ]
                .iter()
                .all(|s| s.is_some_and(|h| super::publish::valid_hex_digest(h, 32)))
                && m.terminal.integrity == Integrity::Complete
                && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
                && m.scope.origin == RecordingOrigin::NextFrameBoundary
                && m.scope.f_start == frame
                && m.scope.f_end > frame
                && m.scope.f_end <= end
                && q.event_classes.len() == if joint { 8 } else { 4 }
                && [WORD, FENCE, "frame_boundary", "frame_completed"]
                    .iter()
                    .all(|id| q.event_classes.iter().any(|t| t.id == *id))
                && q.event_filters.is_empty()
                && q.start_on.is_none()
                && q.stop_on.is_none()
                && q.event_arming.is_empty()
                && q.warmup_frames == 0
                && q.save_start.is_none()
                && q.initial_state.is_none()
                && q.input_movie.is_none()
                && q.poll_replay.is_none(),
            "unqualified SIF recording or wrong campaign extent"
        );
        ensure!(
            runtime.as_ref().is_none_or(|v| v == r),
            "runtime or managed launch changed at seam"
        );
        runtime.get_or_insert_with(|| r.clone());
        let member = m
            .members
            .iter()
            .find(|v| v.role == MemberRole::Events)
            .context("missing events")?;
        let mut rd = BufReader::new(crate::path_safety::open_regular_member_no_follow(
            &pin.bundle_path,
            &member.path,
        )?);
        let (mut bytes, mut seq, mut phase) = (0, 0, 0);
        let mut member_hash = Sha256::new();
        let mut in_field = 0;
        while let Some((line, complete)) = read_bounded_line(
            &mut rd,
            seq + 1,
            q.limits.max_line_bytes,
            member.bytes,
            &mut bytes,
            &mut member_hash,
        )? {
            let e: EventEnvelope = serde_json::from_slice(&line)?;
            ensure!(
                complete && e.sequence == seq && e.frame == frame && frame < m.scope.f_end,
                "archive sequence or frame differs"
            );
            seq += 1;
            match (e.class.as_str(), phase) {
                ("frame_boundary", 0) => {
                    phase = 1;
                    in_field = 0;
                }
                (FENCE, 1) => {
                    let f = Cursor::parse(&e)?;
                    ensure!(
                        e.payload["closing"] == false && c.as_ref().is_none_or(|p| p == &f),
                        "SIF opening counters or CPU anchors disagree at seam"
                    );
                    if first.is_none() {
                        first = Some(f.ordinal);
                        base = [f.fifo[0] + f.fifo[1], f.fifo[5] + f.fifo[6]];
                    }
                    if joint {
                        lanes.begin_field(f.cpu)?;
                    }
                    c = Some(f);
                    phase = 2;
                }
                (WORD, 2) => {
                    let c = c.as_mut().context("missing SIF opening fence")?;
                    let [epoch, order, ch, local, role, addr, slot, word, ticket] = fields(
                        &e,
                        [
                            "epoch",
                            "ordinal",
                            "channel",
                            "local",
                            "role",
                            "address",
                            "slot",
                            "word",
                            "source_ticket",
                        ],
                    )?;
                    ensure!(
                        epoch == c.epoch
                            && order == c.ordinal
                            && e.clock.tick == order
                            && ch < 2
                            && slot < 128
                            && word <= u64::from(u32::MAX)
                            && addr <= u64::from(u32::MAX)
                            && in_field < 65536,
                        "SIF order, epoch, slot or word outside interval"
                    );
                    let id = ch as usize;
                    let fifo = &mut c.fifo[id * 5..id * 5 + 5];
                    ensure!(
                        fifo[0].checked_add(fifo[1]) == Some(local)
                            && matches!(role, 1..=5)
                            && (role != 5 || ch == 0)
                            && (!matches!(role, 4 | 5) || addr == u64::from(u32::MAX)),
                        "SIF channel, role, source address or local counter differs"
                    );
                    let entry = &mut slots[id][slot as usize];
                    if matches!(role, 1 | 2 | 5) {
                        ensure!(
                            fifo[2] < 128
                                && slot == fifo[4]
                                && local.checked_add(1) == Some(ticket)
                                && entry.is_none(),
                            "invalid FIFO write slot, source or overwrite"
                        );
                        fifo[0] = fifo[0].checked_add(1).context("write overflow")?;
                        fifo[2] += 1;
                        fifo[4] = (slot + 1) % 128;
                        *entry = Some((ticket, word));
                    } else {
                        ensure!(
                            fifo[2] > 0
                                && slot == fifo[3]
                                && ticket <= local
                                && match entry.take() {
                                    Some(v) => v == (ticket, word),
                                    None => ticket <= base[id],
                                },
                            "FIFO read lost its actual producing word or slot"
                        );
                        fifo[1] = fifo[1].checked_add(1).context("read overflow")?;
                        fifo[2] -= 1;
                        fifo[3] = (slot + 1) % 128;
                    }
                    let cpu = fields(&e, CPU)?;
                    ensure!(
                        cpu[0] > 0 && cpu[4] > 0,
                        "SIF edge has no actual EE/IOP instruction anchor"
                    );
                    if joint {
                        lanes.note(cpu)?;
                    }
                    anchors(c.cpu, cpu)?;
                    c.cpu = cpu;
                    c.ordinal = c.ordinal.checked_add(1).context("ordinal overflow")?;
                    hash.update(epoch.to_le_bytes());
                    for n in [order, ch, local, role, addr, slot, word, ticket]
                        .into_iter()
                        .chain(cpu)
                    {
                        hash.update(n.to_le_bytes());
                        words_hash.update(n.to_le_bytes());
                    }
                    total += 1;
                    in_field += 1;
                }
                (class, 2) if joint && ids.contains(&class) => lanes.event(&e)?,
                (FENCE, 2) => {
                    let f = Cursor::parse(&e)?;
                    if joint {
                        lanes.end_field(f.cpu)?;
                    }
                    let old = c.as_mut().context("missing cursor")?;
                    anchors(old.cpu, f.cpu)?;
                    old.cpu = f.cpu;
                    ensure!(
                        e.payload["closing"] == true && old == &f,
                        "closing SIF counters or pointer differ from actual words"
                    );
                    phase = 3;
                }
                ("frame_completed", 3) => {
                    phase = 0;
                    frame += 1;
                }
                _ => anyhow::bail!("unexpected SIF event order"),
            }
        }
        ensure!(
            phase == 0
                && frame == m.scope.f_end
                && bytes == member.bytes
                && hex::encode(member_hash.finalize()) == member.sha256,
            "SIF window changed or incomplete"
        );
        windows += 1;
    }
    ensure!(
        frame == end && windows > 0,
        "campaign ended before requested frame"
    );
    let last = c.context("missing closing SIF fence")?;
    Ok(
        json!({"format":"ps2-sif-duplex-campaign-v1","cpu_lanes":with_lanes.unwrap_or(false).then(||lanes.summary()),"windows":windows,"f_start":start,"f_end":frame,"opening_ordinal":first,"closing_ordinal":last.ordinal,"epoch":last.epoch,"fifo_words":total,"stream_sha256":hex::encode(hash.finalize()),"words_and_anchors_sha256":hex::encode(words_hash.finalize())}),
    )
}
