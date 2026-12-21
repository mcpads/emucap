//! Incremental verification of independently published PC-98 native page archives.
use super::event::{read_bounded_line, EventEnvelope};
use super::np2kai_reset_stream::{verify_part, BLOCK, FRAME, PATCHSET};
use super::publish::verify_published_recording;
use super::recording_manifest::{
    ExecutionOutcome, Integrity, MemberRole, RecordingOrigin, RuntimeIdentity,
};
use crate::event_contracts::EventContractRegistry;
use crate::launch::np2kai::{REPEATABLE_CONDITIONS_SHA256, REPEATABLE_PROFILE_ID};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    bundle_path: PathBuf,
    manifest_sha256: String,
}

/// Read one caller-pinned window at a time; acknowledge only after its last member check.
pub fn verify(
    mut input: impl BufRead,
    mut output: impl Write,
    start: u64,
    frames: u64,
) -> Result<()> {
    let registry = EventContractRegistry::builtin()?;
    ensure!((1..=1_000_000).contains(&frames), "invalid campaign extent");
    let end = start
        .checked_add(frames)
        .context("requested frame extent overflow")?;
    let mut runtime: Option<RuntimeIdentity> = None;
    let mut pos = None;
    let mut digest = Sha256::new();
    digest.update(b"NP2RST01");
    let (mut empty, mut expected, mut windows) = (0, start, 0);
    let mut chain = [0u8; 32];
    let mut edges = Vec::new();
    loop {
        let mut line = String::new();
        if input.by_ref().take(16385).read_line(&mut line)? == 0 {
            break;
        }
        ensure!(
            line.ends_with('\n') && line.len() <= 16384,
            "oversize or unterminated campaign entry"
        );
        let reference: Reference = serde_json::from_str(&line)?;
        let verified = verify_published_recording(&reference.bundle_path, &registry)?;
        ensure!(
            verified.manifest_sha256 == reference.manifest_sha256,
            "manifest digest mismatch"
        );
        let m = &verified.manifest;
        let r = &m.runtime;
        let q = &m.request;
        let scope = &m.scope;
        ensure!(
            r.system == "pc98"
                && r.adapter_id == "np2kai-libretro"
                && r.emulator_upstream_revision == super::np2kai_launch::UPSTREAM
                && r.emulator_patchset_sha256 == PATCHSET
                && super::publish::valid_hex_digest(&r.emulator_build, 32)
                && r.execution_profile
                    .as_ref()
                    .is_some_and(|p| p.id == REPEATABLE_PROFILE_ID
                        && p.conditions_sha256 == REPEATABLE_CONDITIONS_SHA256)
                && r.content
                    .sha256
                    .as_ref()
                    .is_some_and(|s| super::publish::valid_hex_digest(s, 32))
                && r.content.bytes > 0
                && r.firmware_manifest_sha256.as_deref()
                    == Some(super::np2kai_reset_stream::FIRMWARE),
            "unqualified PC-98 core, generated firmware or HDI identity"
        );
        ensure!(
            m.terminal.integrity == Integrity::Complete
                && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
                && q.event_classes.len() == 4
                && [BLOCK, FRAME, "frame_boundary", "frame_completed"]
                    .iter()
                    .all(|id| q.event_classes.iter().any(|c| c.id == *id))
                && q.event_filters.is_empty()
                && q.start_on.is_none()
                && q.stop_on.is_none()
                && q.save_start.is_none()
                && q.poll_replay.is_none()
                && q.input_movie.is_none()
                && q.initial_state.is_none()
                && q.warmup_frames == 0
                && q.event_arming.is_empty()
                && scope.origin
                    == if expected == 0 {
                        RecordingOrigin::LaunchFirstInstruction
                    } else {
                        RecordingOrigin::NextFrameBoundary
                    }
                && scope.f_start == expected
                && scope.f_end > expected
                && scope.f_end <= end,
            "wrong window origin, extent or request"
        );
        ensure!(
            runtime.as_ref().is_none_or(|v| v == r),
            "runtime identity or launch changed at seam"
        );
        runtime.get_or_insert_with(|| r.clone());
        let member = m
            .members
            .iter()
            .find(|e| e.role == MemberRole::Events)
            .context("no events")?;
        let mut reader = BufReader::new(crate::path_safety::open_regular_file_no_follow(
            &verified.bundle_path.join(&member.path),
        )?);
        let mut bytes = 0;
        let mut count = 0;
        let mut member_hash = Sha256::new();
        let mut packed = tempfile::tempfile()?;
        let (mut field, mut active, mut header, mut ordinal, mut end) =
            (expected, false, false, 0u64, 0);
        while let Some((line, complete)) = read_bounded_line(
            &mut reader,
            count + 1,
            q.limits.max_line_bytes,
            member.bytes,
            &mut bytes,
            &mut member_hash,
        )? {
            ensure!(complete, "incomplete archive row");
            let e: EventEnvelope = serde_json::from_slice(&line)?;
            ensure!(
                e.frame == field && e.sequence == count,
                "frame or sequence changed unexpectedly"
            );
            count += 1;
            match e.class.as_str() {
                "frame_boundary" => {
                    ensure!(!active && !header, "repeated native frame");
                    active = true;
                }
                FRAME => {
                    ensure!(active && !header, "misplaced native header");
                    let raw = hex::decode(
                        e.payload["header_le"]
                            .as_str()
                            .context("missing native header")?,
                    )?;
                    ensure!(matches!(raw.len(), 80 | 192), "wrong native header length");
                    let w =
                        |i: usize| u64::from_le_bytes(raw[i * 8..i * 8 + 8].try_into().unwrap());
                    ensure!(
                        w(0) == field
                            && w(1) > 0
                            && w(4) == field + 1
                            && w(9) == u64::from(raw.len() == 192)
                            && e.clock.tick == w(2),
                        "native frame header mismatch"
                    );
                    if start > 0 && field == start && pos.is_none() {
                        pos = Some([w(0), w(1), w(2), w(3)]);
                    }
                    ordinal = w(2);
                    end = w(6);
                    header = true;
                    packed.write_all(&raw)?;
                }
                BLOCK => {
                    let rows = e.payload["rows"].as_u64().context("missing page count")?;
                    let raw = hex::decode(
                        e.payload["rows_le"]
                            .as_str()
                            .context("missing native rows")?,
                    )?;
                    ensure!(
                        active
                            && header
                            && (1..=32).contains(&rows)
                            && rows as usize * 200 == raw.len()
                            && e.clock.tick == ordinal,
                        "misplaced or invalid native page"
                    );
                    ordinal = ordinal.checked_add(rows).context("page ordinal overflow")?;
                    ensure!(ordinal <= end, "page past closing fence");
                    packed.write_all(&raw)?;
                }
                "frame_completed" => {
                    ensure!(
                        active && header && ordinal == end,
                        "incomplete native frame"
                    );
                    active = false;
                    header = false;
                    field += 1;
                }
                _ => anyhow::bail!("unexpected reset archive event"),
            }
        }
        ensure!(
            !active
                && !header
                && field == scope.f_end
                && bytes == member.bytes
                && Some(count) == member.records
                && hex::encode(member_hash.finalize()) == member.sha256,
            "window member hash or extent mismatch"
        );
        packed.rewind()?;
        let receipt = verify_part(
            BufReader::new(packed),
            expected,
            scope.f_end - expected,
            pos,
            &mut digest,
        )?;
        empty += receipt.empty_frames;
        ensure!(
            edges.len() + receipt.reset_edges.len() <= 4096,
            "too many campaign resets"
        );
        edges.extend(receipt.reset_edges);
        pos = Some(receipt.closing);
        expected = scope.f_end;
        windows += 1;
        let mut h = Sha256::new();
        h.update(chain);
        h.update(hex::decode(reference.manifest_sha256)?);
        chain = h.finalize().into();
        writeln!(
            output,
            "{}",
            json!({"accepted_through":expected,"windows":windows})
        )?;
        output.flush()?;
    }
    ensure!(expected == end, "incomplete campaign extent");
    writeln!(
        output,
        "{}",
        json!({"format":"emucap-pc98-reset-campaign-1","runtime":runtime,"f_start":start,"frames":frames,"windows":windows,
        "closing":pos,"empty_frames":empty,"hardware_resets":edges,"stream_sha256":hex::encode(digest.finalize()),"chain_sha256":hex::encode(chain)})
    )?;
    Ok(())
}
