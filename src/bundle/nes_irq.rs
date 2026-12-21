//! Verify the RP2A03's real hardware/BRK entry, vector reads, stack and RTI phases.
mod dmc;
use super::event::{read_bounded_line, EventEnvelope};
use super::interrupt_timing::DurationRange;
use super::publish::verify_published_recording;
use super::recording_manifest::{ExecutionOutcome, Integrity, MemberRole, RecordingOrigin};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{io::BufReader, path::Path};

const APU_BLOCK: &str = "nes_apu_frame_irq_block";
const APU_FENCE: &str = "nes_apu_frame_irq_fence";
const FRAME_IRQ: u8 = 2;
const BLOCK: &str = "nes_rp2a03_irq_block";
const FENCE: &str = "nes_rp2a03_irq_fence";

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Position {
    count: u64,
    tick: u64,
    master: u64,
    fetches: u64,
    epoch: u64,
}
#[derive(Serialize)]
struct Frame {
    frame: u64,
    opening: Position,
    closing: Position,
    counts: Vec<u64>,
}
#[derive(Default, Serialize)]
struct Observations {
    /// Changes in the sampled IRQ/edge detector state, not duration in cycles.
    masked_irq_samples: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    apu: Option<ApuObservations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dmc: Option<dmc::DmcObservations>,
    hardware_entries: u64,
    brk_entries: u64,
    simultaneous_irq_nmi_admission: u64,
    irq_admissions_selecting_nmi: u64,
    brk_selecting_nmi: u64,
    irq_vectors: u64,
    nmi_vectors: u64,
    hardware_accept_to_pc_cpu_ticks: Option<DurationRange>,
    brk_execution_to_pc_cpu_ticks: Option<DurationRange>,
    rti_execution_to_pc_cpu_ticks: Option<DurationRange>,
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    frames: Vec<Frame>,
    observations: Observations,
}

#[derive(Default, Serialize)]
struct ApuObservations {
    assertions: u64,
    repeated_assertions: u64,
    status_reads: u64,
    high_status_clears: u64,
    inhibit_writes: u64,
    high_inhibit_clears: u64,
    sole_frame_irq_admissions: u64,
    assertion_to_sole_admission_cpu_ticks: Option<DurationRange>,
}

#[derive(Default)]
struct ApuSource {
    visible: Option<u8>,
    high_since: Option<u64>,
    samples: IrqSamples,
}

#[derive(Default)]
struct IrqSamples {
    latest_sample: Option<(u64, u8)>,
    preceding_sample: Option<(u64, u8)>,
}

impl IrqSamples {
    fn observe(&mut self, r: Row, tick: u64, sources: u8, mask: u8) -> Result<Option<(u64, u8)>> {
        if r.kind == 0 {
            self.preceding_sample = self.latest_sample;
            self.latest_sample = Some((tick, if r.ps & 4 == 0 { sources & mask } else { 0 }));
        } else if r.kind == 1 && r.latches & 8 != 0 {
            // EndCpuCycle copies the preceding cycle's IRQ decision into prevRunIrq.
            // Between change-only samples the effective interrupt sources stay constant.
            let prior = [self.latest_sample, self.preceding_sample]
                .into_iter()
                .flatten()
                .find(|(cycle, _)| *cycle < tick);
            if let Some((_, effective)) = prior {
                ensure!(
                    effective != 0,
                    "NES acceptance contradicts the preceding CPU IRQ decision"
                );
            }
            return Ok(prior);
        }
        Ok(None)
    }
}

impl ApuSource {
    fn observe(
        &mut self,
        r: Row,
        tick: u64,
        sources: u8,
        mask: u8,
        before: u8,
        out: &mut ApuObservations,
    ) -> Result<()> {
        if r.kind < 15 {
            ensure!(
                before == 0 && self.visible.is_none_or(|bit| bit == sources & FRAME_IRQ),
                "NES CPU disagrees with APU frame IRQ source"
            );
            self.visible = Some(sources & FRAME_IRQ);
            if let Some((sample_tick, effective)) = self.samples.observe(r, tick, sources, mask)? {
                if effective == FRAME_IRQ {
                    out.sole_frame_irq_admissions += 1;
                    if let Some(start) = self.high_since.filter(|start| *start <= sample_tick) {
                        DurationRange::record(
                            &mut out.assertion_to_sole_admission_cpu_ticks,
                            tick - start,
                        );
                    }
                }
            }
            return Ok(());
        }
        ensure!(
            self.visible.is_none_or(|bit| bit == before & FRAME_IRQ)
                && r.latches < 64
                && r.ps & 0x30 == 0,
            "NES APU frame IRQ before-state differs"
        );
        match r.kind {
            15 => {
                ensure!(
                    r.addr == 0 && (3..=5).contains(&r.val) && sources == before | FRAME_IRQ,
                    "invalid NES APU four-step IRQ assertion"
                );
                out.assertions += 1;
                if before & FRAME_IRQ != 0 {
                    out.repeated_assertions += 1;
                } else {
                    self.high_since = Some(tick);
                }
            }
            16 | 17 => {
                ensure!(
                    sources == before & !FRAME_IRQ,
                    "invalid NES APU frame IRQ clear"
                );
                if r.kind == 16 {
                    ensure!(r.addr == 0x4015, "invalid NES APU status read");
                    out.status_reads += 1;
                    out.high_status_clears += u64::from(before & FRAME_IRQ != 0);
                } else {
                    ensure!(
                        r.addr == 0x4017 && r.val & 0x40 != 0,
                        "invalid NES APU inhibit write"
                    );
                    out.inhibit_writes += 1;
                    out.high_inhibit_clears += u64::from(before & FRAME_IRQ != 0);
                }
                self.high_since = None;
            }
            _ => anyhow::bail!("unknown NES APU frame IRQ phase"),
        }
        self.visible = Some(sources & FRAME_IRQ);
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Row {
    kind: u8,
    pc: u16,
    opcode_pc: u16,
    addr: u16,
    val: u8,
    sp: u8,
    ps: u8,
    latches: u8,
    fetch: u64,
}
#[derive(Default)]
struct Service {
    entry_tick: Option<u64>,
    rti_tick: Option<u64>,
    prev: Option<Row>,
    entry: Option<Row>,
    choice: Option<u16>,
    vector_low: Option<u8>,
    vector_high: Option<u8>,
    return_ps: Option<u8>,
    return_low: Option<u8>,
    return_high: Option<u8>,
}
impl Service {
    fn observe(
        &mut self,
        r: Row,
        cycle: u64,
        irq: u8,
        mask: u8,
        stats: &mut Observations,
    ) -> Result<()> {
        ensure!(
            r.kind < 15 && r.latches < 64 && r.ps & 0x30 == 0,
            "invalid NES phase or flag"
        );
        let nmi = r.latches & 1 != 0;
        let captured_irq = r.latches & 8 != 0;
        let captured_nmi = r.latches & 2 != 0;
        let vector = matches!(r.addr, 0xfffa | 0xfffe);
        let prev = self.prev;
        if r.kind == 0 {
            ensure!(
                r.addr == 0
                    && r.val == 0
                    && (r.latches & 4 != 0) == (irq & mask != 0 && r.ps & 4 == 0)
                    && (r.latches & 16 != 0) == (r.latches & 32 != 0),
                "NES end-cycle sample disagrees with mask or NMI line"
            );
            stats.masked_irq_samples += u64::from(irq & mask != 0 && r.ps & 4 != 0);
            return Ok(());
        }
        if let Some(p) = prev {
            let next = match p.kind {
                1 | 2 => Some(3),
                3..=8 | 10..=13 => Some(p.kind + 1),
                _ => None,
            };
            ensure!(
                next.is_none_or(|k| k == r.kind),
                "missing native NES service phase"
            );
            if matches!(r.kind,3..=9|11..=14) {
                ensure!(
                    p.fetch == r.fetch && p.opcode_pc == r.opcode_pc,
                    "NES service changed opcode context"
                );
                ensure!(
                    if r.kind == 3 {
                        matches!(p.kind, 1 | 2)
                    } else {
                        p.kind + 1 == r.kind
                    },
                    "unexpected NES service continuation"
                );
                let sp = match r.kind {
                    3 | 4 | 6 => p.sp.wrapping_sub(1),
                    11..=13 => p.sp.wrapping_add(1),
                    _ => p.sp,
                };
                ensure!(sp == r.sp, "NES service stack pointer mismatch");
            }
        }
        let valid = match r.kind {
            1 | 2 => {
                self.entry_tick = Some(cycle);
                self.entry = Some(r);
                self.choice = None;
                self.vector_low = None;
                self.vector_high = None;
                if r.kind == 1 {
                    stats.hardware_entries += 1;
                    stats.simultaneous_irq_nmi_admission += u64::from(captured_irq && captured_nmi);
                } else {
                    stats.brk_entries += 1;
                }
                r.addr == 0 && r.val == 0 && (r.kind == 2 || captured_irq || captured_nmi)
            }
            3 | 4 => {
                r.addr == 256 + u16::from(r.sp.wrapping_add(1))
                    && self.entry.is_none_or(|e| {
                        let ret = e.pc.wrapping_add(u16::from(e.kind == 2));
                        r.val
                            == if r.kind == 3 {
                                (ret >> 8) as u8
                            } else {
                                ret as u8
                            }
                            && r.pc == e.pc
                    })
            }
            5 => {
                self.choice = Some(r.addr);
                if nmi {
                    stats.nmi_vectors += 1;
                    if let Some(e) = self.entry {
                        stats.irq_admissions_selecting_nmi +=
                            u64::from(e.kind == 1 && e.latches & 8 != 0 && e.latches & 2 == 0);
                        stats.brk_selecting_nmi += u64::from(e.kind == 2);
                    }
                } else {
                    stats.irq_vectors += 1
                }
                r.val == 0 && r.addr == if nmi { 0xfffa } else { 0xfffe }
            }
            6 => {
                r.addr == 256 + u16::from(r.sp.wrapping_add(1))
                    && r.val & 0xcf == r.ps
                    && r.val & 0x20 != 0
                    && self
                        .entry
                        .is_none_or(|e| (r.val & 16 != 0) == (e.kind == 2))
            }
            7 => {
                self.vector_low = Some(r.val);
                vector && self.choice.is_none_or(|x| x == r.addr) && r.ps & 4 != 0
            }
            8 => {
                self.vector_high = Some(r.val);
                matches!(r.addr, 0xfffb | 0xffff)
                    && self.choice.is_none_or(|x| x + 1 == r.addr)
                    && prev.is_none_or(|p| p.addr == r.addr - 1)
            }
            9 => {
                vector
                    && r.val == 0
                    && self.choice.take().is_none_or(|x| x == r.addr)
                    && self.vector_low.take().is_none_or(|x| x == r.pc as u8)
                    && self
                        .vector_high
                        .take()
                        .is_none_or(|x| x == (r.pc >> 8) as u8)
            }
            10 => {
                self.rti_tick = Some(cycle);
                self.return_ps = None;
                self.return_low = None;
                self.return_high = None;
                r.addr == 0 && r.val == 0
            }
            11 => {
                self.return_ps = Some(r.val & 0xcf);
                r.addr == 256 + u16::from(r.sp)
            }
            12 => {
                self.return_low = Some(r.val);
                r.addr == 256 + u16::from(r.sp) && self.return_ps.is_none_or(|x| x == r.ps)
            }
            13 => {
                self.return_high = Some(r.val);
                r.addr == 256 + u16::from(r.sp)
            }
            14 => {
                r.addr == 0
                    && r.val == 0
                    && self.return_ps.take().is_none_or(|x| x == r.ps)
                    && self.return_low.take().is_none_or(|x| x == r.pc as u8)
                    && self
                        .return_high
                        .take()
                        .is_none_or(|x| x == (r.pc >> 8) as u8)
            }
            _ => false,
        };
        ensure!(
            valid,
            "invalid NES IRQ phase {} value, stack or selected vector",
            r.kind
        );
        if r.kind == 9 {
            if let (Some(entry), Some(start)) = (self.entry.take(), self.entry_tick.take()) {
                let range = if entry.kind == 1 {
                    &mut stats.hardware_accept_to_pc_cpu_ticks
                } else {
                    &mut stats.brk_execution_to_pc_cpu_ticks
                };
                DurationRange::record(range, cycle - start);
            }
        } else if r.kind == 14 {
            if let Some(start) = self.rti_tick.take() {
                DurationRange::record(&mut stats.rti_execution_to_pc_cpu_ticks, cycle - start);
            }
        }
        self.prev = Some(r);
        Ok(())
    }
}

pub fn verify(path: &Path, digest: &str) -> Result<Receipt> {
    let checked = verify_published_recording(path, &EventContractRegistry::builtin()?)?;
    let m = &checked.manifest;
    let apu = m.request.event_classes.iter().any(|e| e.id == APU_BLOCK);
    let dmc_profile = m
        .request
        .event_classes
        .iter()
        .any(|e| e.id == "nes_dmc_irq_block");
    let (block, fence) = if dmc_profile {
        ("nes_dmc_irq_block", "nes_dmc_irq_fence")
    } else if apu {
        (APU_BLOCK, APU_FENCE)
    } else {
        (BLOCK, FENCE)
    };
    ensure!(
        checked.manifest_sha256 == digest
            && m.runtime.system == "nes"
            && m.runtime.adapter_id == "mesen2-live"
            && matches!(
                m.scope.origin,
                RecordingOrigin::LaunchFirstInstruction | RecordingOrigin::NextFrameBoundary
            )
            && m.request.event_classes.len() == 4
            && [block, fence, "frame_boundary", "frame_completed"]
                .iter()
                .all(|id| m.request.event_classes.iter().any(|e| e.id == *id))
            && m.request.warmup_frames == 0
            && m.request.event_arming.is_empty()
            && m.request.event_filters.is_empty()
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached,
        "expected a complete NES IRQ interval"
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
    let (mut bytes, mut seq, mut frame, mut phase) = (0, 0, m.scope.f_start, 0);
    let (mut hash, mut seal) = (Sha256::new(), Sha256::new());
    let (mut counts, mut stats, mut service) = (
        vec![
            0u64;
            if dmc_profile {
                22
            } else if apu {
                18
            } else {
                15
            }
        ],
        Observations::default(),
        Service::default(),
    );
    let mut source = ApuSource::default();
    let mut dmc_source = dmc::Source::default();
    stats.dmc = dmc_profile.then(dmc::DmcObservations::default);
    stats.apu = apu.then(ApuObservations::default);
    let (mut start, mut frames) = (None, Vec::<Frame>::new());
    let (mut count, mut tick, mut master, mut fetches) = (0, 0, 0, 0);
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
            complete && e.sequence == seq && e.frame == frame,
            "NES frame or sequence mismatch"
        );
        seq += 1;
        let p = &e.payload;
        match e.class.as_str() {
            "frame_boundary" if phase == 0 => phase = 1,
            id if id == fence => {
                let pos = Position {
                    count: p["count"].as_u64().context("count")?,
                    tick: e.clock.tick,
                    master: p["master"].as_u64().context("master")?,
                    fetches: p["fetches"].as_u64().context("fetches")?,
                    epoch: p["epoch"].as_u64().context("epoch")?,
                };
                ensure!(
                    p["rows_sha256"] == hex::encode(seal.finalize_reset()),
                    "NES native rows digest differs"
                );
                if p["closing"].as_bool().context("closing")? {
                    let opening: Position = start.take().context("missing NES opening fence")?;
                    ensure!(
                        phase == 2
                            && opening.epoch == pos.epoch
                            && count == pos.count
                            && tick <= pos.tick
                            && master <= pos.master
                            && fetches <= pos.fetches,
                        "NES closing count or clock mismatch"
                    );
                    frames.push(Frame {
                        frame,
                        opening,
                        closing: pos,
                        counts: counts.clone(),
                    });
                    phase = 3;
                } else {
                    ensure!(
                        phase == 1 && frames.last().is_none_or(|f| f.closing == pos),
                        "NES opening seam differs"
                    );
                    start = Some(pos);
                    count = pos.count;
                    tick = pos.tick;
                    master = pos.master;
                    fetches = pos.fetches;
                    counts.fill(0);
                    phase = 2;
                }
            }
            id if id == block && phase == 2 => {
                let bytes = hex::decode(p["data"].as_str().context("native data")?)?;
                let rows = bytes.chunks_exact(if dmc_profile { 51 } else { 46 });
                ensure!(
                    rows.remainder().is_empty()
                        && (1..=256).contains(&rows.len())
                        && p["rows"] == rows.len()
                        && p["ordinal"] == count,
                    "NES block bounds"
                );
                for (idx, r) in rows.enumerate() {
                    let wide = |n: usize| u64::from_le_bytes(r[n..n + 8].try_into().unwrap());
                    let short = |n: usize| u16::from_le_bytes([r[n], r[n + 1]]);
                    ensure!(
                        (apu || dmc_profile || r[45] == 0)
                            && wide(0) == count
                            && wide(8) >= tick
                            && wide(16) >= master
                            && wide(24) >= fetches
                            && (idx != 0 || e.clock.tick == wide(8)),
                        "NES row ordinal or clock mismatch"
                    );
                    let row = Row {
                        kind: r[38],
                        val: r[39],
                        sp: r[40],
                        ps: r[41],
                        pc: short(32),
                        opcode_pc: short(34),
                        addr: short(36),
                        latches: r[44],
                        fetch: wide(24),
                    };
                    if let Some(out) = &mut stats.apu {
                        source.observe(row, wide(8), r[42], r[43], r[45], out)?;
                    }
                    if let Some(out) = &mut stats.dmc {
                        dmc_source.observe(
                            row,
                            dmc::Context {
                                tick: wide(8),
                                master: wide(16),
                                sources: r[42],
                                mask: r[43],
                                previous: r[45],
                                remaining: short(46),
                                next_addr: short(48),
                                flags: r[50],
                            },
                            out,
                        )?;
                    }
                    if (!apu && !dmc_profile) || row.kind < 15 {
                        service.observe(row, wide(8), r[42], r[43], &mut stats)?;
                    }
                    count += 1;
                    counts[usize::from(row.kind)] += 1;
                    tick = wide(8);
                    master = wide(16);
                    fetches = row.fetch;
                }
                seal.update(bytes);
            }
            "frame_completed" if phase == 3 => {
                phase = 0;
                frame += 1
            }
            _ => anyhow::bail!("unexpected NES interrupt event"),
        }
    }
    ensure!(
        phase == 0
            && frame == m.scope.f_end
            && !frames.is_empty()
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "incomplete NES interrupt event member"
    );
    Ok(Receipt {
        manifest_sha256: digest.into(),
        frames,
        observations: stats,
    })
}
