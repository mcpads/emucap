//! Check CPU-owned SM83 service phases, accepted vectors, RETI and HALT behavior.
use super::event::{read_bounded_line, EventEnvelope};
use super::interrupt_timing::DurationRange;
use super::publish::verify_published_recording;
use super::recording_manifest::{ExecutionOutcome, Integrity, MemberRole, RecordingOrigin};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{io::BufReader, path::Path};

const BLOCK: &str = "gb_sm83_irq_block";
const FENCE: &str = "gb_sm83_irq_fence";

#[derive(PartialEq, Eq, Clone, Copy, Serialize)]
struct Position {
    count: u64,
    fetches: u64,
    tick: u64,
    epoch: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    iflags: Option<u8>,
}
#[derive(Serialize)]
struct Frame {
    frame: u64,
    opening: Position,
    closing: Position,
    counts: Vec<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_requests: Option<DeviceRequests>,
}
#[derive(Clone, Copy, Default, Serialize)]
struct DeviceRequests {
    /// VBlank, LCD STAT, timer, serial and joypad (IF bits 0 through 4).
    by_source: [u64; 5],
    already_pending: u64,
    other_source_pending: u64,
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    frames: Vec<Frame>,
    /// Only pairs whose two endpoints occur in this recording contribute.
    accept_to_vector_cpu_ticks: Option<DurationRange>,
    reti_post_fetch_to_restored_pc_cpu_ticks: Option<DurationRange>,
}

#[derive(Clone, Copy)]
struct Row {
    pc: u16,
    context: u16,
    sp: u16,
    detail: u16,
    phase: u8,
    fetches: u64,
}
impl Row {
    fn validate(
        r: &[u8; 38],
        last: Option<Self>,
        mut current: Option<&mut u8>,
        stats: &mut DeviceRequests,
    ) -> Result<Self> {
        let short = |i| u16::from_le_bytes([r[i], r[i + 1]]);
        let s = Self {
            context: short(24),
            pc: short(26),
            sp: short(28),
            detail: short(30),
            phase: r[32],
            fetches: u64::from_le_bytes(r[16..24].try_into()?),
        };
        let [iflags, ie, latched, flags, zero]: [u8; 5] = r[33..].try_into()?;
        ensure!(
            zero == 0 && flags & !31 == 0 && matches!(latched, 0 | 1 | 2 | 4 | 8 | 16),
            "unknown SM83 flags"
        );
        let d = s.detail;
        if s.phase >= 13 {
            let previous = current.context("device phase in CPU-only interval")?;
            let [argument, before] = d.to_le_bytes();
            ensure!(
                before == *previous && s.context == s.pc,
                "SM83 IF pre-mutation value or PC differs"
            );
            let single = matches!(argument, 1 | 2 | 4 | 8 | 16);
            let after = match s.phase {
                13 if single => {
                    stats.by_source[argument.trailing_zeros() as usize] += 1;
                    stats.already_pending += u64::from(before & argument != 0);
                    stats.other_source_pending += u64::from(before & !argument != 0);
                    before | argument
                }
                14 => argument & 31,
                15 if single => {
                    ensure!(
                        s.pc == 0x40 + 8 * argument.trailing_zeros() as u16,
                        "SM83 service acknowledgement PC differs"
                    );
                    before & !argument
                }
                16 if argument == 255 => 0,
                _ => anyhow::bail!("invalid SM83 IF mutation kind or source"),
            };
            ensure!(after == iflags, "SM83 IF mutation value differs");
            *previous = after;
            return Ok(s);
        }
        ensure!(
            current.as_mut().is_none_or(|bits| **bits == iflags),
            "SM83 CPU IF sample disagrees with recorded mutations"
        );
        let ok = match s.phase {
            0 => flags & 12 == 4 && d == 0,
            1 => flags & 4 == 0 && latched != 0 && d == 0,
            2 => flags & 1 != 0 && latched != 0 && s.pc == s.context && d == 0,
            3 => d == s.context >> 8 && s.pc == s.context,
            4 => {
                let pending = iflags & ie & 31;
                d == u16::from(pending & pending.wrapping_neg()) && s.pc == s.context
            }
            5 => d == s.context & 255 && s.pc == s.context,
            6 => {
                matches!(
                    (d, s.pc),
                    (0, 0) | (1, 0x40) | (2, 0x48) | (4, 0x50) | (8, 0x58) | (16, 0x60)
                ) && flags & 3 == 0
                    && u16::from(iflags) & d == 0
            }
            7 => flags & 13 == 12 && d == 0,
            8 => flags & 12 == 0 && s.pc == s.context && d <= 255,
            9 => d == 0,
            10 | 11 => d <= 255,
            12 => flags & 1 != 0 && s.pc == d,
            _ => false,
        };
        ensure!(
            ok,
            "invalid SM83 phase {} or observed register value",
            s.phase
        );
        if let Some(prev) = last {
            let expected = match prev.phase {
                2..=5 | 7 | 9..=11 => Some(prev.phase + 1),
                _ => None,
            };
            ensure!(
                expected.is_none_or(|phase| phase == s.phase),
                "missing SM83 service phase"
            );
            if matches!(s.phase,3..=6|10..=12) {
                ensure!(
                    prev.phase + 1 == s.phase
                        && s.context == prev.context
                        && s.fetches == prev.fetches,
                    "SM83 service context changed"
                );
                let sp = match s.phase {
                    3 | 5 => prev.sp.wrapping_sub(1),
                    11 | 12 => prev.sp.wrapping_add(1),
                    _ => prev.sp,
                };
                ensure!(s.sp == sp, "SM83 stack address mismatch");
            }
        }
        Ok(s)
    }
}

pub fn verify(path: &Path, digest: &str) -> Result<Receipt> {
    let checked = verify_published_recording(path, &EventContractRegistry::builtin()?)?;
    let m = &checked.manifest;
    let source = m
        .request
        .event_classes
        .iter()
        .any(|c| c.id == "gb_sm83_irq_source_block");
    let (block, fence) = if source {
        ("gb_sm83_irq_source_block", "gb_sm83_irq_source_fence")
    } else {
        (BLOCK, FENCE)
    };
    let classes = [block, fence, "frame_boundary", "frame_completed"];
    ensure!(
        checked.manifest_sha256 == digest
            && matches!(m.runtime.system.as_str(), "gb" | "gbc")
            && m.runtime.adapter_id == "mesen2-live"
            && matches!(
                m.scope.origin,
                RecordingOrigin::NextFrameBoundary | RecordingOrigin::LaunchFirstInstruction
            )
            && m.request.event_classes.len() == 4
            && classes
                .iter()
                .all(|id| m.request.event_classes.iter().any(|e| e.id == *id))
            && m.request.warmup_frames == 0
            && m.request.event_arming.is_empty()
            && m.request.event_filters.is_empty()
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached,
        "expected a complete GB interrupt interval"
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
    let (mut bytes, mut seq, mut phase, mut frame) = (0, 0, 0, m.scope.f_start);
    let (mut hash, mut seal) = (Sha256::new(), Sha256::new());
    let mut frames: Vec<Frame> = Vec::new();
    let mut start = None;
    let (mut ordinal, mut fetches, mut tick) = (0, 0, 0);
    let mut counts = [0u64; 17];
    let mut current_if = None;
    let mut requests = DeviceRequests::default();
    let mut acknowledged = None;
    let mut last = None;
    let (mut accept_start, mut reti_start) = (None, None);
    let (mut accept_to_vector_cpu_ticks, mut reti_post_fetch_to_restored_pc_cpu_ticks) =
        (None, None);
    let (mut return_lo, mut return_hi, mut selected) = (None, None, None);
    while let Some((line, complete)) = read_bounded_line(
        &mut reader,
        seq + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            complete && e.frame == frame && e.sequence == seq,
            "SM83 frame or sequence mismatch"
        );
        seq += 1;
        let p = &e.payload;
        match e.class.as_str() {
            "frame_boundary" if phase == 0 => phase = 1,
            k if k == fence => {
                let pos = Position {
                    count: p["count"].as_u64().context("count")?,
                    fetches: p["fetches"].as_u64().context("fetches")?,
                    epoch: p["epoch"].as_u64().context("epoch")?,
                    tick: e.clock.tick,
                    iflags: if source {
                        Some(u8::try_from(
                            p["iflags"].as_u64().context("IF at native fence")?,
                        )?)
                    } else {
                        None
                    },
                };
                let actual = hex::encode(seal.finalize_reset());
                ensure!(p["rows_sha256"] == actual, "SM83 native row digest differs");
                if p["closing"].as_bool().context("closing")? {
                    let opening: Position = start.take().context("missing SM83 opening")?;
                    ensure!(
                        phase == 2
                            && pos.epoch == opening.epoch
                            && pos.iflags == current_if
                            && pos.count == ordinal
                            && pos.tick >= tick
                            && pos.fetches >= fetches,
                        "SM83 closing count or clock mismatch"
                    );
                    frames.push(Frame {
                        frame,
                        opening,
                        closing: pos,
                        counts: counts[..if source { 17 } else { 13 }].to_vec(),
                        device_requests: source.then_some(requests),
                    });
                    phase = 3;
                } else {
                    ensure!(
                        phase == 1 && frames.last().is_none_or(|f| f.closing == pos),
                        "SM83 opening seam mismatch"
                    );
                    start = Some(pos);
                    ordinal = pos.count;
                    tick = pos.tick;
                    fetches = pos.fetches;
                    current_if = pos.iflags;
                    counts.fill(0);
                    requests = DeviceRequests::default();
                    phase = 2;
                }
            }
            k if k == block && phase == 2 => {
                let raw = hex::decode(p["data"].as_str().context("SM83 bytes")?)?;
                let (rows, remainder) = raw.as_chunks::<38>();
                ensure!(
                    remainder.is_empty()
                        && (1..=256).contains(&rows.len())
                        && p["rows"] == rows.len()
                        && p["ordinal"] == ordinal,
                    "SM83 block bounds"
                );
                for (idx, r) in rows.iter().enumerate() {
                    let cycle = u64::from_le_bytes(r[8..16].try_into()?);
                    let row = Row::validate(r, last, current_if.as_mut(), &mut requests)?;
                    ensure!(
                        u64::from_le_bytes(r[0..8].try_into()?) == ordinal
                            && cycle >= tick
                            && (idx != 0 || cycle == e.clock.tick)
                            && row.fetches >= fetches,
                        "SM83 row ordinal or clock mismatch"
                    );
                    match row.phase {
                        2 => {
                            selected = None;
                            accept_start = Some(cycle);
                            acknowledged = None;
                        }
                        15 => {
                            let arg = row.detail & 255;
                            ensure!(
                                acknowledged.replace(arg).is_none()
                                    && selected.is_none_or(|v| v == arg)
                                    && last.is_none_or(|v: Row| v.phase == 5),
                                "SM83 acknowledgement outside selected service"
                            );
                        }
                        4 => selected = Some(row.detail),
                        6 => {
                            let ack = acknowledged.take();
                            ensure!(
                                (!source
                                    || selected.is_none()
                                    || ack == (row.detail != 0).then_some(row.detail))
                                    && selected.take().is_none_or(|v| v == row.detail),
                                "SM83 selected vector changed"
                            );
                            if let Some(start) = accept_start.take() {
                                DurationRange::record(
                                    &mut accept_to_vector_cpu_ticks,
                                    cycle - start,
                                );
                            }
                        }
                        9 => {
                            reti_start = Some(cycle);
                            return_lo = None;
                            return_hi = None
                        }
                        10 => return_lo = Some(row.detail),
                        11 => return_hi = Some(row.detail),
                        12 => {
                            ensure!(
                                return_lo.take().is_none_or(|v| v == row.pc & 255)
                                    && return_hi.take().is_none_or(|v| v == row.pc >> 8),
                                "SM83 RETI stack bytes disagree"
                            );
                            if let Some(start) = reti_start.take() {
                                DurationRange::record(
                                    &mut reti_post_fetch_to_restored_pc_cpu_ticks,
                                    cycle - start,
                                );
                            }
                        }
                        _ => {}
                    }
                    counts[usize::from(row.phase)] += 1;
                    if row.phase < 13 {
                        last = Some(row);
                    }
                    ordinal += 1;
                    tick = cycle;
                    fetches = row.fetches;
                }
                seal.update(raw);
            }
            "frame_completed" if phase == 3 => {
                frame += 1;
                phase = 0
            }
            _ => anyhow::bail!("unexpected SM83 event"),
        }
    }
    ensure!(
        phase == 0
            && frame == m.scope.f_end
            && !frames.is_empty()
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "incomplete SM83 event member"
    );
    Ok(Receipt {
        manifest_sha256: digest.into(),
        frames,
        accept_to_vector_cpu_ticks,
        reti_post_fetch_to_restored_pc_cpu_ticks,
    })
}
