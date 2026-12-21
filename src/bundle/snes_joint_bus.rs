//! Verify the actual 65816/SPC opcode and sound-port operation order at Mesen's CPU owners.
use super::event::{read_bounded_line, EventEnvelope};
use super::publish::verify_published_recording;
use super::recording_manifest::{ExecutionOutcome, Integrity, MemberRole, RecordingOrigin};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{io::BufReader, path::Path};

pub(super) const BLOCK: &str = "snes_joint_bus_block";
pub(super) const FENCE: &str = "snes_joint_bus_fence";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub(super) cpu: u64,
    pub(super) spc: u64,
    pub(super) ports: u64,
    pub(super) master: u64,
    pub(super) spc_cycle: u64,
    pub(super) epoch: u64,
}

impl Position {
    fn lanes(&self) -> [u64; 3] {
        [self.cpu, self.spc, self.ports]
    }
}

#[derive(Serialize)]
pub struct Frame {
    frame: u64,
    pub(super) opening: Position,
    pub(super) closing: Position,
    /// Native kinds 0/1 are CPU/SPC fetch, 2/3 CPU-visible port read/write, 4/5 SPC read/write.
    counts_by_kind: [u64; 6],
    /// Hash covers every native row, including its absolute sequence.
    native_rows_sha256: String,
}

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    pub(super) frames: Vec<Frame>,
    /// Removes only the lifetime ordinal fields (bytes 0..16); keeps all clocks and registers.
    ordered_state_sha256: String,
}

pub fn verify(path: &Path, digest: &str) -> Result<Receipt> {
    let checked = verify_published_recording(path, &EventContractRegistry::builtin()?)?;
    read(&checked, digest, |_, _| Ok(()))
}

pub(super) fn read(
    checked: &super::publish::VerifiedPublishedRecording,
    digest: &str,
    mut observe: impl FnMut(&EventEnvelope, &[u8; 52]) -> Result<()>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    let classes = [BLOCK, FENCE, "frame_boundary", "frame_completed"];
    ensure!(
        checked.manifest_sha256 == digest
            && m.runtime.system == "snes"
            && m.runtime.adapter_id == "mesen2-live"
            && matches!(
                m.scope.origin,
                RecordingOrigin::NextFrameBoundary | RecordingOrigin::ResetRelease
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
        "expected a complete SNES joint bus interval"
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
    let (mut bytes, mut sequence, mut frame) = (0, 0, m.scope.f_start);
    let (mut hash, mut native, mut ordered) = (Sha256::new(), Sha256::new(), Sha256::new());
    let mut frames: Vec<Frame> = Vec::new();
    let mut phase = 0;
    let mut opening = None;
    let mut lanes = [0u64; 3];
    let mut clocks = [0u64; 3]; // master, main CPU cycle, SPC cycle
    let mut counts = [0u64; 6];
    while let Some((line, complete)) = read_bounded_line(
        &mut reader,
        sequence + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            complete && sequence == e.sequence && frame == e.frame,
            "SNES joint event frame or sequence mismatch"
        );
        sequence += 1;
        let p = &e.payload;
        match e.class.as_str() {
            "frame_boundary" if phase == 0 => phase = 1,
            FENCE => {
                let pos: Position = serde_json::from_value(p.clone())?;
                ensure!(
                    pos.lanes().iter().sum::<u64>() == e.clock.tick,
                    "SNES joint fence ordinal mismatch"
                );
                let closing = p["closing"].as_bool().context("missing fence phase")?;
                let seal = p["rows_sha256"].as_str().context("missing native seal")?;
                if !closing {
                    ensure!(
                        phase == 1
                            && frames.last().is_none_or(|f| f.closing == pos)
                            && seal == hex::encode(Sha256::digest([])),
                        "SNES joint opening fence mismatch"
                    );
                    lanes = pos.lanes();
                    clocks[0] = pos.master;
                    clocks[2] = pos.spc_cycle;
                    opening = Some(pos);
                    phase = 2;
                    counts = [0; 6];
                } else {
                    let start: Position =
                        opening.take().context("missing SNES joint opening fence")?;
                    ensure!(
                        phase == 2
                            && start.epoch == pos.epoch
                            && lanes == pos.lanes()
                            && pos.master >= clocks[0]
                            && pos.spc_cycle >= clocks[2],
                        "SNES joint closing counters or clocks disagree"
                    );
                    let actual = hex::encode(native.finalize_reset());
                    ensure!(actual == seal, "SNES joint native row digest differs");
                    frames.push(Frame {
                        frame,
                        opening: start,
                        closing: pos,
                        counts_by_kind: counts,
                        native_rows_sha256: actual,
                    });
                    phase = 3;
                }
            }
            BLOCK if phase == 2 => {
                let data = hex::decode(p["data"].as_str().context("missing native bytes")?)?;
                let rows = p["rows"].as_u64().context("missing row count")?;
                ensure!(
                    data.len() as u64 == 52 * rows
                        && rows > 0
                        && rows <= 256
                        && p["ordinal"] == e.clock.tick
                        && e.clock.tick == lanes.iter().sum::<u64>(),
                    "SNES joint block range mismatch"
                );
                native.update(&data);
                for r in data.as_chunks::<52>().0 {
                    let word = |i: usize| u64::from_le_bytes(r[i..i + 8].try_into().unwrap());
                    let kind = usize::from(r[46]);
                    ensure!(
                        kind < 6 && r[51] == 0 && r[50] <= 1,
                        "unknown SNES joint row kind or flag"
                    );
                    let lane = kind.min(2);
                    let cpu_clock = if kind == 0 { 1 } else { 2 };
                    let pc = u32::from_le_bytes(r[32..36].try_into()?);
                    ensure!(
                        word(0) == lanes.iter().sum::<u64>()
                            && word(8) == lanes[lane]
                            && word(16) >= clocks[0]
                            && word(24) >= clocks[cpu_clock],
                        "SNES joint row ordinal or clock mismatch"
                    );
                    let valid = match kind {
                        0 => pc <= 0xffffff,
                        1 => {
                            pc <= 0xffff
                                && [37, 39, 41, 43, 44, 45, 48, 50].iter().all(|i| r[*i] == 0)
                        }
                        2 | 3 => (0x2140..=0x2143).contains(&pc),
                        _ => (0xf4..=0xf7).contains(&pc),
                    };
                    ensure!(
                        valid
                            && (kind < 2
                                || (r[36..46].iter().all(|b| *b == 0)
                                    && r[48..51].iter().all(|b| *b == 0))),
                        "invalid SNES joint register or mailbox address"
                    );
                    clocks[0] = word(16);
                    clocks[cpu_clock] = word(24);
                    lanes[lane] += 1;
                    counts[kind] += 1;
                    ordered.update(&r[16..]);
                    observe(&e, r)?;
                }
            }
            "frame_completed" if phase == 3 => {
                frame += 1;
                phase = 0;
            }
            _ => anyhow::bail!("unexpected SNES joint interval event"),
        }
    }
    ensure!(
        phase == 0
            && frame == m.scope.f_end
            && !frames.is_empty()
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "incomplete or changed SNES joint event member"
    );
    Ok(Receipt {
        manifest_sha256: digest.into(),
        frames,
        ordered_state_sha256: hex::encode(ordered.finalize()),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub start: Position,
    pub end: Position,
}
