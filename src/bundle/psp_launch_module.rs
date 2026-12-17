//! Loader coordinates for the primary PSP module over its first native dispatch interval.
use super::event::{read_bounded_line, EventEnvelope};
use super::instruction_trace::number;
use super::publish::VerifiedPublishedRecording;
use super::recording_manifest::{MemberRole, RecordingOrigin, RecordingRequest, RuntimeIdentity};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::BufReader;

pub(crate) const FENCE: &str = "psp_allegrex_module_launch_fence";

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct LoadSegment {
    pub index: u32,
    pub address: u32,
    pub file_offset: u32,
    pub file_size: u32,
    pub memory_size: u32,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Module {
    pub content_sha256: String,
    pub content_bytes: u64,
    pub elf_offset: u64,
    pub elf_bytes: u64,
    pub entry_pc: u32,
    pub load_bias: u32,
    pub segments: Vec<LoadSegment>,
}

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    req: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    if !req.event_classes.iter().any(|e| e.id == FENCE) {
        return Ok(());
    }
    let classes = [
        "frame_boundary",
        "frame_completed",
        super::psp_save_boundary::CPU,
        FENCE,
    ];
    ensure!(
        runtime.adapter_id == "ppsspp-rust-ws"
            && runtime.system == "psp"
            && origin == RecordingOrigin::LaunchFirstInstruction
            && runtime
                .execution_profile
                .as_ref()
                .is_some_and(|p| p.id == crate::launch::ppsspp::REPEATABLE_PROFILE_ID
                    && p.conditions_sha256 == crate::launch::ppsspp::REPEATABLE_CONDITIONS_SHA256)
            && req.event_classes.len() == classes.len()
            && classes
                .iter()
                .all(|&id| req.event_classes.iter().any(|c| c.id == id))
            && req.warmup_frames == 0
            && req.event_arming.is_empty()
            && req.event_filters.is_empty()
            && req.start_on.is_none()
            && req.stop_on.is_none()
            && req.save_start.is_none(),
        "PSP module mapping requires the complete primary launch instruction interval"
    );
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct LaunchWindow {
    pub f_end: u64,
    pub module: Module,
}

impl Module {
    pub(super) fn parse(e: &EventEnvelope) -> Result<Self> {
        let raw = hex::decode(
            e.payload["segments_le"]
                .as_str()
                .context("missing PSP load segments")?,
        )?;
        let (records, tail) = raw.as_chunks::<20>();
        ensure!(
            tail.is_empty() && (1..=64).contains(&records.len()),
            "invalid PSP load segment count"
        );
        let mut segments = Vec::<LoadSegment>::new();
        let elf_bytes = number(e, "elf_bytes")?;
        let content_bytes = number(e, "content_bytes")?;
        let elf_offset = number(e, "elf_offset")?;
        ensure!(
            elf_bytes > 0
                && elf_offset
                    .checked_add(elf_bytes)
                    .is_some_and(|n| n <= content_bytes),
            "invalid primary ELF member range"
        );
        for raw in records {
            let [index, address, file_offset, file_size, memory_size] = raw
                .as_chunks::<4>()
                .0
                .try_into()
                .map(|w: &[[u8; 4]; 5]| w.map(u32::from_le_bytes))?;
            ensure!(
                segments.last().is_none_or(|prev| prev.index < index)
                    && file_size <= memory_size
                    && u64::from(file_offset) + u64::from(file_size) <= elf_bytes
                    && u64::from(address) + u64::from(memory_size) <= 1 << 32,
                "invalid native PSP load segment"
            );
            segments.push(LoadSegment {
                index,
                address,
                file_offset,
                file_size,
                memory_size,
            });
        }
        let content_sha256 = e.payload["content_sha256"]
            .as_str()
            .context("missing primary PSP image identity")?
            .to_owned();
        Ok(Self {
            content_sha256,
            content_bytes,
            elf_offset,
            elf_bytes,
            entry_pc: u32::try_from(number(e, "entry_pc")?)?,
            load_bias: u32::try_from(number(e, "load_bias")?)?,
            segments,
        })
    }

    pub(super) fn matches_runtime(&self, r: &RuntimeIdentity) -> bool {
        r.content.bytes == self.content_bytes
            && r.content.sha256.as_deref() == Some(&self.content_sha256)
    }
}

pub(super) fn opening(checked: &VerifiedPublishedRecording) -> Result<Option<Module>> {
    let m = &checked.manifest;
    if !m.request.event_classes.iter().any(|e| e.id == FENCE) {
        return Ok(None);
    }
    let member = m
        .members
        .iter()
        .find(|x| x.role == MemberRole::Events)
        .context("missing PSP event stream")?;
    let mut stream = BufReader::new(crate::path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let limits = &m.request.limits;
    let mut bytes = 0;
    let mut sha = Sha256::new();
    for sequence in 0..=1 {
        let (line, complete) = read_bounded_line(
            &mut stream,
            sequence + 1,
            limits.max_line_bytes,
            limits.max_bytes,
            &mut bytes,
            &mut sha,
        )?
        .context("missing PSP module opening fence")?;
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            complete && e.sequence == sequence && e.frame == 0,
            "invalid PSP module opening coordinates"
        );
        if sequence == 1 {
            ensure!(
                e.class == FENCE && e.payload["closing"] == false,
                "missing opening PSP module"
            );
            return Ok(Some(Module::parse(&e)?));
        }
        ensure!(
            e.class == "frame_boundary",
            "missing initial frame boundary"
        );
    }
    unreachable!()
}

pub(super) fn check_fence(
    e: &EventEnvelope,
    origin: RecordingOrigin,
    start: u64,
    opening_pc: Option<u64>,
    first_seen: bool,
    mapping: &mut Option<Module>,
) -> Result<u64> {
    let pc = number(e, "entry_pc")?;
    let closing = e.payload["closing"]
        .as_bool()
        .context("missing Allegrex fence phase")?;
    ensure!(
        e.payload["initial_partial_frame"].as_bool() == Some(!closing),
        "invalid PSP initial partial-frame marker"
    );
    if closing {
        ensure!(
            first_seen && opening_pc == Some(pc),
            "PSP launch fence missing its verified first dispatch"
        );
    } else {
        ensure!(
            origin == RecordingOrigin::LaunchFirstInstruction
                && start == 0
                && e.frame == 0
                && number(e, "ordinal")? == 0
                && e.clock.tick == 0
                && number(e, "epoch")? != 0
                && pc <= u32::MAX as u64
                && pc.is_multiple_of(4),
            "invalid PSP launch coordinates"
        );
    }
    if e.class == FENCE {
        let parsed = Module::parse(e)?;
        if closing {
            ensure!(
                mapping.as_ref() == Some(&parsed),
                "PSP primary module changed before the closing fence"
            );
        } else {
            *mapping = Some(parsed);
        }
    }
    Ok(pc)
}
