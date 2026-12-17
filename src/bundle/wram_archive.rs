use super::event::{read_bounded_line, EventEnvelope};
use super::publish::{verify_published_recording, verify_recording_members};
use super::publish_members::{Buffered, Members};
use super::recording_archive as codec;
use super::recording_manifest::{
    EventOrder, ExecutionOutcome, FinalExecutionState, Integrity, MemberRole, OperationOutcome,
    RecordingManifest, RecordingOrigin,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::BufReader, path::Path};

use super::snes_wram::{FENCE, WRITER_FENCE};
pub(super) const GB_BLOCK: &str = "gb_wram_bus_block";
pub(super) const GB_FENCE: &str = "gb_wram_writer_fence";
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
pub(super) struct Position {
    pub cpu: u64,
    pub writes: u64,
    pub master: u64,
    pub epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_write_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<u64>,
}
impl Position {
    fn order(self) -> Option<u64> {
        self.cpu
            .checked_add(self.writes)?
            .checked_add(self.services.unwrap_or(0))
    }
}

/// Select examples by native CPU ordinal while verifying the entire recording.
#[derive(Clone, Copy)]
pub struct RamWriterQuery {
    pub address: u32,
    pub from_ordinal: Option<u64>,
}

impl From<u32> for RamWriterQuery {
    fn from(address: u32) -> Self {
        Self {
            address,
            from_ordinal: None,
        }
    }
}

#[derive(Clone, Copy, Default, Serialize)]
pub(super) struct ExamplePage {
    from_ordinal: Option<u64>,
    skipped: u64,
    next_ordinal: Option<u64>,
}

impl ExamplePage {
    // This predicate only controls JSON materialization. Earlier rows still
    // establish code writers and every later row is checked even on a full page.
    pub(super) fn include(&mut self, ordinal: u64, has_room: bool) -> bool {
        if ordinal < self.from_ordinal.unwrap_or(0) {
            self.skipped += 1;
            return false;
        }
        if !has_room {
            self.next_ordinal.get_or_insert(ordinal);
        }
        has_room
    }
}

pub(super) trait WramLedger: Default {
    const REGION: &'static str;
    const BLOCK: &'static str;
    const GUARDED: &'static str;
    const CLOCK: &'static str;
    const SIZE: usize;
    const MAX_ROWS: u64 = 100_000;
    const FIRST: RecordingOrigin;
    const CHAIN: &'static [u8];
    const FORMAT: &'static str;
    fn system(system: &str) -> bool;
    fn page(&mut self) -> &mut ExamplePage;
    fn for_query(query: RamWriterQuery) -> Self {
        let mut ledger = Self::default();
        ledger.page().from_ordinal = query.from_ordinal;
        ledger
    }
    fn report(mut self, query: RamWriterQuery, first: Position, last: Position) -> Value {
        let page = *self.page();
        let mut result = self.summary(query.address, first, last);
        if query.from_ordinal.is_some() {
            result["page"] = json!(page);
        }
        result
    }
    fn frontier(&self) -> (u64, u64, u64);
    fn services(&self) -> Option<u64> {
        None
    }
    fn order(&self) -> Option<u64> {
        let (cpu, writes, _) = self.frontier();
        cpu.checked_add(writes)?
            .checked_add(self.services().unwrap_or(0))
    }
    fn open(&mut self, p: Position);
    fn rows(&mut self, bytes: &[u8], address: u32) -> Result<()>;
    fn summary(self, address: u32, first: Position, last: Position) -> Value;
}

struct Window {
    manifest: RecordingManifest,
    members: Members,
    fence: &'static str,
}

// A packed window must pass the same publication checks as a directory. Check
// the digest, class set and member bounds before allocating a decompression
// buffer. The campaign drops the current window before it opens the next.
fn load<L: WramLedger>(
    path: &Path,
    digest: &str,
    registry: &EventContractRegistry,
) -> Result<Window> {
    if path.symlink_metadata()?.is_dir() {
        let checked = verify_published_recording(path, registry)?;
        ensure!(
            checked.manifest_sha256 == digest,
            "WRAM manifest digest mismatch"
        );
        let fence = qualify::<L>(&checked.manifest)?;
        return Ok(Window {
            manifest: checked.manifest,
            members: Members::Directory(checked.bundle_path),
            fence,
        });
    }
    let mut input = codec::decoder(path_safety::open_regular_file_no_follow(path)?)?;
    let (manifest, _) = codec::read_manifest(&mut input, "", digest)?;
    let fence = qualify::<L>(&manifest)?;
    let mut files = Buffered::new();
    codec::read_members(
        &mut input,
        "",
        &manifest,
        codec::Destination::Buffer(&mut files),
    )?;
    codec::finish(input)?;
    let members = Members::Buffered(files);
    verify_recording_members(&members, &manifest, registry)?;
    Ok(Window {
        manifest,
        members,
        fence,
    })
}

fn qualify<L: WramLedger>(m: &RecordingManifest) -> Result<&'static str> {
    let r = &m.request;
    let fence =
        if L::GUARDED == WRITER_FENCE && !r.event_classes.iter().any(|c| c.id == WRITER_FENCE) {
            FENCE
        } else {
            L::GUARDED
        };
    ensure!(
        L::system(&m.runtime.system)
            && m.runtime.adapter_id == "mesen2-live"
            && m.runtime.runtime_components_sha256.is_some()
            && m.scope.event_order == Some(EventOrder::GuestEmission)
            && (m.scope.origin == RecordingOrigin::NextFrameBoundary || m.scope.origin == L::FIRST)
            && r.frames > 0
            && r.warmup_frames == 0
            && r.input_movie.is_none()
            && r.poll_replay.is_none()
            && r.initial_state.is_none()
            && r.save_start.is_none()
            && r.event_arming.is_empty()
            && r.event_filters.is_empty()
            && r.start_on.is_none()
            && r.stop_on.is_none()
            && m.scope.f_start.checked_add(r.frames) == Some(m.scope.f_end)
            && m.terminal.operation_outcome == OperationOutcome::Completed
            && m.terminal.final_execution_state == FinalExecutionState::Frozen
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && r.event_classes.len() == 4
            && [L::BLOCK, fence, "frame_boundary", "frame_completed"]
                .iter()
                .all(|id| r.event_classes.iter().any(|c| c.id == *id)),
        "expected a complete qualified WRAM recording"
    );
    Ok(fence)
}

fn scan<L: WramLedger>(
    checked: &Window,
    address: u32,
    ledger: &mut L,
    expected_open: Option<Position>,
) -> Result<(Position, Position)> {
    let m = &checked.manifest;
    let r = &m.request;
    let fence = checked.fence;
    let member = m
        .members
        .iter()
        .find(|x| x.role == MemberRole::Events)
        .context("missing events")?;
    let mut file = BufReader::new(checked.members.events()?);
    let (mut hash, mut rows_hash) = (Sha256::new(), Sha256::new());
    let (mut size, mut sequence, mut frame, mut phase) = (0, 0, m.scope.f_start, 0);
    let mut first_position = None;
    let mut previous = expected_open;
    let mut opening = None;
    while let Some((line, full)) = read_bounded_line(
        &mut file,
        sequence + 1,
        r.limits.max_line_bytes,
        member.bytes,
        &mut size,
        &mut hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        let p = &e.payload;
        ensure!(
            full && e.sequence == sequence && e.frame == frame && frame < m.scope.f_end,
            "WRAM event frame or order differs"
        );
        sequence += 1;
        match (phase, e.class.as_str()) {
            (0, "frame_boundary") => phase = 1,
            (1 | 2, id) if id == fence => {
                let pos: Position = serde_json::from_value(p.clone())?;
                let closing = phase == 2;
                ensure!(
                    p["closing"] == closing
                        && pos.epoch > 0
                        && (fence != L::GUARDED || pos.host_write_generation.is_some())
                        && (L::BLOCK != GB_BLOCK || pos.model.is_some_and(|m| m <= 1))
                        && pos.services.is_some() == ledger.services().is_some()
                        && e.clock.domain == L::CLOCK
                        && pos.order() == Some(e.clock.tick),
                    "invalid WRAM native fence"
                );
                ensure!(
                    p["rows_sha256"] == hex::encode(rows_hash.finalize_reset()),
                    "{} native row digest differs",
                    L::REGION
                );
                if closing {
                    let start: Position = opening.take().context("missing native open")?;
                    ensure!(
                        pos.cpu == ledger.frontier().0
                            && pos.writes == ledger.frontier().1
                            && pos.services == ledger.services()
                            && pos.epoch == start.epoch
                            && pos.model == start.model
                            && pos.host_write_generation == start.host_write_generation
                            && pos.master >= ledger.frontier().2
                            && start
                                .order()
                                .and_then(|n| e.clock.tick.checked_sub(n))
                                .is_some_and(|n| n <= L::MAX_ROWS),
                        "WRAM native counts, epoch, or end clock differ"
                    );
                    previous = Some(pos);
                    phase = 3;
                } else {
                    ensure!(
                        previous.is_none_or(|v| v == pos),
                        "WRAM native frame seam differs"
                    );
                    if first_position.is_none()
                        && m.scope.origin == RecordingOrigin::LaunchFirstInstruction
                    {
                        ensure!(
                            pos.cpu == 0
                                && (L::BLOCK == GB_BLOCK || pos.order() == Some(0))
                                && pos.epoch == 1
                                && m.scope.f_start == 0,
                            "WRAM launch origin did not precede the first native opcode"
                        );
                    }
                    ledger.open(pos);
                    first_position.get_or_insert(pos);
                    opening = Some(pos);
                    phase = 2;
                }
            }
            (2, id) if id == L::BLOCK => {
                let data = hex::decode(p["data"].as_str().context("missing WRAM rows")?)?;
                let n = p["rows"].as_u64().context("missing WRAM row count")?;
                ensure!(
                    (1..=256).contains(&n)
                        && data.len() == L::SIZE * n as usize
                        && e.clock.domain == L::CLOCK
                        && ledger.order() == Some(e.clock.tick)
                        && p["ordinal"] == e.clock.tick,
                    "WRAM block layout or ordinal differs"
                );
                rows_hash.update(&data);
                ledger.rows(&data, address)?;
            }
            (3, "frame_completed") => {
                frame += 1;
                phase = 0;
            }
            _ => anyhow::bail!("unexpected WRAM interval event"),
        }
    }
    ensure!(
        phase == 0
            && previous.is_some()
            && frame == m.scope.f_end
            && size == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "incomplete WRAM stream"
    );
    Ok((
        first_position.context("missing first WRAM fence")?,
        previous.context("missing final WRAM fence")?,
    ))
}

pub(super) fn lookup<L: WramLedger>(
    path: &Path,
    digest: &str,
    query: RamWriterQuery,
) -> Result<Value> {
    let checked = load::<L>(path, digest, &EventContractRegistry::builtin()?)?;
    let mut ledger = L::for_query(query);
    let (first, last) = scan(&checked, query.address, &mut ledger, None)?;
    let mut result = ledger.report(query, first, last);
    result["manifest_sha256"] = json!(digest);
    Ok(result)
}

pub(super) fn campaign<L: WramLedger>(index: &Path, query: RamWriterQuery) -> Result<Value> {
    use super::instruction_campaign::{read_row, same_build_and_content, Scope, WindowRef};
    use super::recording_manifest::RuntimeIdentity;

    let mut reader = BufReader::new(path_safety::open_regular_file_no_follow(index)?);
    let parent = index.parent().unwrap_or(Path::new("."));
    let scope: Scope =
        serde_json::from_slice(&read_row(&mut reader)?.context("empty WRAM campaign index")?)?;
    ensure!(scope.f_start < scope.f_end, "empty WRAM campaign interval");
    let registry = EventContractRegistry::builtin()?;
    let mut runtime: Option<RuntimeIdentity> = None;
    let mut ledger = L::for_query(query);
    let mut first = None;
    let mut last = None;
    let mut next_frame = scope.f_start;
    let mut windows = 0_u64;
    let mut chain = [0_u8; 32];
    while let Some(row) = read_row(&mut reader)? {
        let reference: WindowRef = serde_json::from_slice(&row)?;
        let checked = load::<L>(
            &parent.join(reference.bundle_path),
            &reference.manifest_sha256,
            &registry,
        )?;
        let m = &checked.manifest;
        ensure!(
            m.request.event_classes.iter().any(|c| c.id == L::GUARDED),
            "WRAM campaign requires a managed host-write generation fence"
        );
        let origin = if windows == 0 {
            scope.origin
        } else {
            RecordingOrigin::NextFrameBoundary
        };
        ensure!(
            m.scope.origin == origin
                && m.scope.f_start == next_frame
                && m.scope.f_end > next_frame
                && m.scope.f_end <= scope.f_end,
            "WRAM origin or frame seam differs"
        );
        if let Some(start) = &runtime {
            ensure!(
                start.launch_id == m.runtime.launch_id && same_build_and_content(start, &m.runtime),
                "WRAM campaign launch, build or content changed"
            );
        } else {
            runtime = Some(m.runtime.clone());
        }
        let (open, close) = scan(&checked, query.address, &mut ledger, last)?;
        first.get_or_insert(open);
        last = Some(close);
        next_frame = m.scope.f_end;
        windows += 1;
        let mut hash = Sha256::new();
        hash.update(L::CHAIN);
        hash.update(chain);
        hash.update(hex::decode(&reference.manifest_sha256)?);
        chain = hash.finalize().into();
    }
    ensure!(
        next_frame == scope.f_end,
        "incomplete WRAM campaign interval"
    );
    let mut result = ledger.report(
        query,
        first.context("empty WRAM campaign")?,
        last.context("empty WRAM campaign")?,
    );
    result["campaign"] = json!({
        "format": L::FORMAT,
        "runtime": runtime,
        "origin": scope.origin,
        "f_start": scope.f_start,
        "f_end": scope.f_end,
        "windows": windows,
        "chain_sha256": hex::encode(chain),
    });
    Ok(result)
}
