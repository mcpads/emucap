//! Verify the shared 32-byte Mesen cartridge-bus stream and its frame seals.
use super::event::{read_bounded_line, EventEnvelope};
use super::publish::verify_published_recording;
use super::recording_manifest::{
    EventOrder, ExecutionOutcome, Integrity, MemberRole, RecordingOrigin,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::BufReader, path::Path};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
struct Position {
    count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    opcodes: Option<u64>,
    tick: u64,
    master: u64,
    epoch: u64,
}

pub(super) fn lookup(dir: &Path, digest: &str, rom: &Path, pc: u16, sms: bool) -> Result<Value> {
    visit(dir, digest, rom, pc, sms, false, |_| Ok(()))
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct Fetch {
    pub ordinal: u64,
    pub tick: u64,
    pub master_clock: u64,
    pub pc: u16,
    pub opcode: u8,
    pub operand: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program_read_ordinal: Option<u64>,
    pub file_offset: Option<u32>,
}

pub(super) fn visit(
    dir: &Path,
    digest: &str,
    rom: &Path,
    pc: u16,
    sms: bool,
    allow_program: bool,
    mut observe: impl FnMut(Fetch) -> Result<()>,
) -> Result<Value> {
    let checked = verify_published_recording(dir, &EventContractRegistry::builtin()?)?;
    let m = &checked.manifest;
    let req = &m.request;
    let program = allow_program
        && req.event_classes.iter().any(|c| {
            c.id == if sms {
                "sms_program_read_fence"
            } else {
                "nes_program_read_fence"
            }
        });
    let width = if program { 40 } else { 32 };
    let (system, block, fence, clock) = if sms && program {
        (
            "gamegear",
            "sms_program_read_block",
            "sms_program_read_fence",
            "mesen.sms_program_read_order",
        )
    } else if sms {
        (
            "gamegear",
            "sms_cartridge_fetch_block",
            "sms_cartridge_fetch_fence",
            "mesen.sms_m1_order",
        )
    } else if program {
        (
            "nes",
            "nes_program_read_block",
            "nes_program_read_fence",
            "mesen.nes_program_read_order",
        )
    } else {
        (
            "nes",
            "nes_cartridge_fetch_block",
            "nes_cartridge_fetch_fence",
            "mesen.nes_opcode_read_order",
        )
    };
    let tag = if sms { "SMS" } else { "NES" };
    ensure!(
        checked.manifest_sha256 == digest
            && m.runtime.system == system
            && m.runtime.adapter_id == "mesen2-live"
            && m.runtime.runtime_components_sha256.is_some()
            && m.scope.event_order == Some(EventOrder::GuestEmission)
            && matches!(
                m.scope.origin,
                RecordingOrigin::ResetRelease | RecordingOrigin::NextFrameBoundary
            )
            && (!sms || m.scope.origin == RecordingOrigin::NextFrameBoundary)
            && req.frames > 0
            && req.warmup_frames == 0
            && req.input_movie.is_none()
            && req.poll_replay.is_none()
            && req.initial_state.is_none()
            && req.save_start.is_none()
            && req.event_arming.is_empty()
            && req.event_filters.is_empty()
            && req.start_on.is_none()
            && req.stop_on.is_none()
            && req.event_classes.len() == 4
            && [block, fence, "frame_boundary", "frame_completed"]
                .iter()
                .all(|id| req.event_classes.iter().any(|c| c.id == *id))
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached,
        "expected complete qualified {tag} cartridge receipt bound to the manifest digest"
    );
    let raw = path_safety::read_bounded_regular_file_no_follow(rom, 16 << 20)?;
    let sha = hex::encode(Sha256::digest(&raw));
    ensure!(
        m.runtime.content.sha256.as_deref() == Some(&sha)
            && m.runtime.content.bytes == raw.len() as u64,
        "raw {tag} image differs from managed launch identity"
    );
    let nes_image = if sms {
        None
    } else {
        Some(super::nes_cartridge_fetch::Image::parse(&raw)?)
    };
    let (expected_mapper, expected_sub, prg_base, prg_bytes) = if let Some(image) = &nes_image {
        let (mapper, sub, base, size) = image.identity();
        (mapper as u64, sub, base, size)
    } else {
        super::sms_cartridge_fetch::image_identity(&raw)?
    };
    let expected_sub = if sms {
        let hint = m.runtime.content.path_hint.as_deref().unwrap_or("");
        match Path::new(hint)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("sms") => Some(0),
            Some("gg") => Some(1),
            _ => anyhow::bail!("missing qualified GG/SMS cartridge model"),
        }
    } else {
        expected_sub
    };
    let mut queried_sources = BTreeMap::<&str, u64>::new();
    let member = m
        .members
        .iter()
        .find(|x| x.role == MemberRole::Events)
        .context("missing events")?;
    let mut stream = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let (mut hash, mut rows) = (Sha256::new(), Sha256::new());
    let (mut bytes, mut seq, mut frame, mut phase) = (0, 0, m.scope.f_start, 0);
    let (mut opening, mut closing) = (None, None);
    let mut state = Position {
        count: 0,
        opcodes: None,
        tick: 0,
        master: 0,
        epoch: 0,
    };
    let (mut direct, mut other, mut unknown) = (0u64, 0u64, 0u64);
    let mut locations = BTreeMap::<u32, (u8, u64, u64, u64)>::new();
    let mut effective_submapper = None;
    let mut frame_start = 0;
    while let Some((line, complete)) = read_bounded_line(
        &mut stream,
        seq + 1,
        req.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            complete && e.sequence == seq && e.frame == frame && frame < m.scope.f_end,
            "{tag} cartridge event frame or order differs"
        );
        seq += 1;
        let p = &e.payload;
        match (phase, e.class.as_str()) {
            (0, "frame_boundary") => phase = 1,
            (1 | 2, id) if id == fence => {
                let pos: Position = serde_json::from_value(p.clone())?;
                let sub = u8::try_from(
                    p[if sms { "model" } else { "submapper" }]
                        .as_u64()
                        .context("missing submapper")?,
                )?;
                ensure!(
                    p["closing"] == (phase == 2)
                        && e.clock.domain == clock
                        && pos.opcodes.is_some() == program
                        && pos.opcodes.is_none_or(|n| n <= pos.count)
                        && pos.epoch > 0
                        && e.clock.tick == pos.count
                        && p["mapper"] == expected_mapper
                        && expected_sub.is_none_or(|s| s == sub)
                        && effective_submapper.is_none_or(|s| s == sub)
                        && p["prg_base"] == prg_base
                        && p["prg_bytes"] == prg_bytes
                        && p["image_bytes"] == raw.len()
                        && p["image_sha256"] == sha,
                    "{tag} native mapper, cartridge identity or fence differs"
                );
                effective_submapper = Some(sub);
                ensure!(
                    p["rows_sha256"] == hex::encode(rows.finalize_reset()),
                    "{tag} native opcode row digest differs"
                );
                if phase == 1 {
                    ensure!(
                        closing.is_none_or(|prior| prior == pos),
                        "{tag} fetch frame seam differs"
                    );
                    opening.get_or_insert(pos);
                    frame_start = pos.count;
                    phase = 2;
                } else {
                    ensure!(
                        pos.count == state.count
                            && pos.opcodes == state.opcodes
                            && pos.count.saturating_sub(frame_start) <= 100_000
                            && pos.epoch == state.epoch
                            && pos.tick >= state.tick
                            && pos.master >= state.master,
                        "{tag} closing opcode count, clock or epoch differs"
                    );
                    closing = Some(pos);
                    phase = 3;
                }
                state = pos;
            }
            (2, id) if id == block => {
                let data = hex::decode(p["data"].as_str().context("missing NES opcode bytes")?)?;
                let n = p["rows"].as_u64().context("missing NES row count")?;
                ensure!(
                    (1..=256).contains(&n)
                        && data.len() == width * n as usize
                        && e.clock.domain == clock
                        && e.clock.tick == state.count
                        && p["ordinal"] == state.count,
                    "{tag} opcode block layout differs"
                );
                rows.update(&data);
                for row in data.chunks_exact(width) {
                    let q = |i| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
                    let ordinal = q(0);
                    let tail = &row[width - 8..];
                    let offset = u32::from_le_bytes(tail[..4].try_into()?);
                    let addr = u16::from_le_bytes(tail[4..6].try_into()?);
                    let value = tail[6];
                    ensure!(
                        ordinal == state.count && q(8) >= state.tick && q(16) >= state.master,
                        "{tag} serviced opcode or clock discontinuity"
                    );
                    state.count = state
                        .count
                        .checked_add(1)
                        .context("cartridge read ordinal overflow")?;
                    state.tick = q(8);
                    state.master = q(16);
                    let flags = tail[7];
                    let operand_bit = if sms { 8 } else { 2 };
                    let operand = program && flags & operand_bit != 0;
                    let kind = if program { flags & !operand_bit } else { flags };
                    let owner = if let Some(opcodes) = state.opcodes.as_mut() {
                        let expected = if operand {
                            opcodes
                                .checked_sub(1)
                                .context("program operand before first opcode")?
                        } else {
                            *opcodes
                        };
                        ensure!(
                            q(24) == expected && kind <= if sms { 5 } else { 1 },
                            "{tag} program read opcode owner or flags differ"
                        );
                        if !operand {
                            *opcodes = opcodes
                                .checked_add(1)
                                .context("NES opcode counter overflow")?;
                        }
                        expected
                    } else {
                        ordinal
                    };
                    if kind != 1 {
                        let source = if sms {
                            super::sms_cartridge_fetch::non_rom_source(
                                expected_mapper,
                                addr,
                                kind,
                                prg_bytes,
                                value,
                            )?
                        } else {
                            ensure!(kind == 0 && addr < 0x8000, "invalid NES non-PRG source");
                            "unmapped"
                        };
                        ensure!(offset == 0, "invalid {tag} non-PRG source");
                        other += 1;
                        if addr == pc {
                            unknown += 1;
                            *queried_sources.entry(source).or_default() += 1;
                        }
                        observe(Fetch {
                            ordinal: owner,
                            operand,
                            program_read_ordinal: program.then_some(ordinal),
                            tick: state.tick,
                            master_clock: state.master,
                            pc: addr,
                            opcode: value,
                            file_offset: None,
                        })?;
                        continue;
                    }
                    if let Some(image) = &nes_image {
                        image.bank_location(offset, addr)?;
                    } else {
                        super::sms_cartridge_fetch::verify_offset(
                            expected_mapper,
                            prg_bytes,
                            offset,
                            addr,
                        )?;
                    }
                    let file = prg_base + offset;
                    ensure!(
                        raw[file as usize] == value,
                        "{tag} serviced opcode differs from raw PRG byte"
                    );
                    observe(Fetch {
                        ordinal: owner,
                        operand,
                        program_read_ordinal: program.then_some(ordinal),
                        tick: state.tick,
                        master_clock: state.master,
                        pc: addr,
                        opcode: value,
                        file_offset: Some(file),
                    })?;
                    direct += 1;
                    if addr == pc {
                        let x = locations
                            .entry(file)
                            .or_insert((value, 0, ordinal, ordinal));
                        x.1 += 1;
                        x.3 = ordinal;
                    }
                }
            }
            (3, "frame_completed") => {
                frame += 1;
                phase = 0;
            }
            _ => anyhow::bail!("unexpected {tag} cartridge event"),
        }
    }
    ensure!(
        phase == 0
            && closing.is_some()
            && frame == m.scope.f_end
            && bytes == member.bytes
            && hex::encode(hash.finalize()) == member.sha256,
        "incomplete {tag} cartridge stream"
    );
    let locations:Vec<_>=locations.into_iter().map(|(file,(value,n,first,last))|json!({"file_offset":file,"prg_offset":file-prg_base,"opcode":value,"occurrences":n,"first_ordinal":first,"last_ordinal":last})).collect();
    let mut result = json!({"manifest_sha256":digest,"image_sha256":sha,"mapper":expected_mapper,"effective_submapper":effective_submapper,"prg_base":prg_base,"bus_pc":pc,
       "opening":opening,"closing":closing,"verified_cartridge_fetches":direct,"non_cartridge_fetches":other,"query_non_cartridge_fetches":unknown,"locations":locations});
    if program {
        result["join_identity"] =
            json!({"runtime":m.runtime,"mapper":expected_mapper,"submapper":effective_submapper});
        result["capture_id"] = json!(m.capture_id);
        result["scope"] =
            json!({"origin":m.scope.origin,"start":m.scope.f_start,"end":m.scope.f_end});
    }
    if sms {
        let model = result
            .as_object_mut()
            .unwrap()
            .remove("effective_submapper")
            .unwrap();
        result["model"] = match model.as_u64() {
            Some(0) => json!("sms"),
            Some(1) => json!("gg"),
            _ => anyhow::bail!("invalid SMS model"),
        };
        result["query_non_cartridge_sources"] = json!(queried_sources);
    }
    Ok(result)
}
