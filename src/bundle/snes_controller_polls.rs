//! Verify SNES port-zero latches and Game Boy P1 reads against native interval counters.
#[path = "cpu_controller_receipt.rs"]
mod cpu_controller;
#[path = "dc_maple_receipt.rs"]
mod dc_maple;
#[path = "gc_si_receipt.rs"]
mod gc_si;
#[path = "mednafen_controller_receipt.rs"]
pub(super) mod mednafen;
#[path = "msx_psg_receipt.rs"]
mod msx;
#[path = "n64_joybus.rs"]
mod n64;
#[path = "nds_key_receipt.rs"]
mod nds;
#[path = "neogeo_controller_receipt.rs"]
mod neo;
#[path = "pce_pad_receipt.rs"]
mod pce;
#[path = "pcfx_pad_receipt.rs"]
mod pcfx;
#[path = "psp_controller_receipt.rs"]
pub(super) mod psp;
#[path = "saturn_pad_receipt.rs"]
mod saturn;
#[path = "xbox_xid_receipt.rs"]
mod xbox_xid;
use std::{io::BufReader, path::Path};

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::event::{read_bounded_line, EventEnvelope};
use super::instruction_trace::{self, InstructionTraceReceipt};
use super::mesen_poll_context as context;
use super::publish::{verify_published_recording, VerifiedPublishedRecording};
use super::recording_manifest::{
    ControllerPollWord, ExecutionOutcome, Integrity, MemberRole, RecordingOrigin,
};
use crate::{event_contracts::EventContractRegistry, path_safety};

const SAMPLE: &str = "snes_controller_poll";
pub(super) const JOINT: &str = "snes_controller_poll_with_cpu";
const CPU: &str = "snes_cpu_dispatch";
const CPU_FENCE: &str = "snes_instruction_counter_fence";
const FENCE: &str = "snes_controller_poll_fence";

#[derive(Debug, PartialEq, Eq, Clone, Copy, Serialize)]
pub struct NesPortTopology {
    generation: u64,
    debugger_generation: u64,
    // Native device codes are pinned by the NES latch fence contract.
    port0_type: u64,
    port1_type: u64,
}

#[derive(Serialize)]
pub struct Receipt {
    format: &'static str,
    manifest_sha256: String,
    launch_id: String,
    f_start: u64,
    f_end: u64,
    clock_domain: &'static str,
    clock_epoch: u64,
    pub(super) opening_tick: u64,
    pub(super) closing_tick: u64,
    pub(super) opening_native_count: u64,
    pub(super) closing_native_count: u64,
    polls: u64,
    pub(super) replayed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    latch_stream_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    p1_stream_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_stream_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) nes_port_topology: Option<NesPortTopology>,
    #[serde(skip_serializing_if = "Option::is_none")]
    joybus_stream_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) psp_controller: Option<psp::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) wii_acl: Option<super::wii_acl::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) gc_si: Option<super::gc_si::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) maple_pending: Option<super::dc_maple_interval::Pending>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) md_transactions: Option<mednafen::TransactionInterval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pce_controller: Option<mednafen::PcePortBasis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) poll_context: Option<context::Coverage>,
    #[serde(skip)]
    pub(super) joybus_replay_span: Option<((u64, u64), (u64, u64))>,
    expected_replay_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    declared_poll_replay_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instruction_trace: Option<InstructionTraceReceipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_cpu_ordinal: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_cpu_ordinal_exclusive: Option<u64>,
}

pub fn verify(bundle: &Path, digest: &str, plan_path: Option<&Path>) -> Result<Receipt> {
    verify_for_system(bundle, digest, plan_path, Some("snes"))
}

pub fn verify_for_system(
    bundle: &Path,
    digest: &str,
    plan_path: Option<&Path>,
    system: Option<&str>,
) -> Result<Receipt> {
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    if let Some(system) = system {
        ensure!(
            checked.manifest.runtime.system == system,
            "expected a {system} poll recording"
        );
    }
    let mut receipt = read_interval(&checked, digest, plan_path, None)?;
    if receipt.end_cpu_ordinal_exclusive.is_some() {
        receipt.instruction_trace = Some(
            instruction_trace::verify_checked_window(checked, digest, &registry, None)?.receipt,
        );
    }
    Ok(receipt)
}

pub(super) fn read_interval(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan_path: Option<&Path>,
    mut campaign_stream: Option<&mut Sha256>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    if matches!(m.runtime.system.as_str(), "md" | "wswan")
        || (m.runtime.system == "pce"
            && m.request.event_classes.iter().any(|c| {
                c.id == "pce_controller_poll_with_cpu" || c.id == "pce_controller_poll_fence"
            }))
    {
        return mednafen::read(checked, digest, plan_path, campaign_stream).with_context(|| {
            format!(
                "verifying {} controller interval",
                m.runtime.system.to_uppercase()
            )
        });
    }
    if m.runtime.system == "pce" {
        ensure!(
            plan_path.is_none() && campaign_stream.is_none(),
            "PCE pad verifier accepts individual observation windows"
        );
        return pce::read(checked, digest);
    }
    if matches!(m.runtime.system.as_str(), "msx" | "msx1" | "msx2" | "msx2p") {
        return msx::read(checked, digest, plan_path, campaign_stream);
    }
    if (m.runtime.system == "pc98" && m.runtime.adapter_id == "np2kai-libretro")
        || (m.runtime.system == "ps2" && m.runtime.adapter_id == "pcsx2-rust-pine")
    {
        return cpu_controller::read(checked, digest, plan_path, campaign_stream);
    }
    if m.runtime.system == "xbox" {
        return xbox_xid::read(checked, digest, plan_path, campaign_stream);
    }
    if matches!(m.runtime.system.as_str(), "dc" | "dreamcast") {
        return dc_maple::read(checked, digest, plan_path, campaign_stream);
    }
    if matches!(m.runtime.system.as_str(), "gamecube" | "wii") {
        return gc_si::read(checked, digest, plan_path, campaign_stream);
    }
    if m.runtime.system == "pcfx" {
        return pcfx::read(checked, digest, plan_path, campaign_stream);
    }
    if m.runtime.system == "saturn" {
        return saturn::read(checked, digest, plan_path, campaign_stream);
    }
    if m.runtime.system == "psp" {
        return psp::read(
            checked,
            digest,
            plan_path,
            campaign_stream,
            &mut psp::Ring::default(),
        );
    }
    if matches!(
        m.runtime.system.as_str(),
        "neogeo_mvs" | "neogeo_aes" | "neogeo_cd"
    ) {
        return neo::read(checked, digest, plan_path, campaign_stream);
    }
    if m.runtime.system == "nds" {
        return nds::read(checked, digest, plan_path, campaign_stream);
    }
    if m.runtime.system == "n64" {
        return n64::read(checked, digest, plan_path, campaign_stream);
    }
    let classes = &m.request.event_classes;
    let profile = classes
        .iter()
        .find_map(|c| super::portable_input::for_class(&c.id));
    let nes = m.runtime.system == "nes";
    let mut nes_port_topology = None;
    let gb = matches!(m.runtime.system.as_str(), "gb" | "gbc");
    let sms_save =
        m.runtime.system == "gamegear" && m.scope.origin == RecordingOrigin::ExternalSaveAlignment;
    let nes_cold = nes
        && m.scope.origin == RecordingOrigin::LaunchFirstInstruction
        && m.runtime.execution_profile.as_ref().is_some_and(|profile| {
            profile.id == crate::launch::mesen::NES_REPEATABLE_PROFILE_ID
                && profile.conditions_sha256
                    == crate::launch::mesen::NES_REPEATABLE_CONDITIONS_SHA256
        });
    let nes_save = nes && m.scope.origin == RecordingOrigin::ExternalSaveAlignment;
    let gb_save = gb && m.scope.origin == RecordingOrigin::ExternalSaveAlignment;
    let gba_save =
        m.runtime.system == "gba" && m.scope.origin == RecordingOrigin::ExternalSaveAlignment;
    let (joint, fence, cpu, cpu_fence) = match profile {
        Some(p) if sms_save => (p.joint, p.fence, p.cpu, super::sms_save_boundary::FENCE),
        Some(p) if nes_save => (p.joint, p.fence, p.cpu, super::nes_save_boundary::FENCE),
        Some(p) if gb_save => (p.joint, p.fence, p.cpu, super::gb_save_boundary::FENCE),
        Some(p) if gba_save => (p.joint, p.fence, p.cpu, super::gba_save_boundary::FENCE),
        Some(p) => (p.joint, p.fence, p.cpu, "mesen_instruction_counter_fence"),
        None => (JOINT, FENCE, CPU, CPU_FENCE),
    };
    let joined = classes.iter().any(|c| c.id == joint);
    let contextual = classes.iter().any(|c| c.id == context::CLASS);
    ensure!(
        !contextual || (joined && !nes),
        "Mesen poll context requires a supported joined controller sample"
    );
    let mut coverage = contextual.then(context::Coverage::default);
    let mut pending = None;
    let required: &[&str] = if joined {
        &[
            joint,
            fence,
            cpu,
            cpu_fence,
            "frame_boundary",
            "frame_completed",
        ]
    } else {
        &[SAMPLE, FENCE, "frame_boundary", "frame_completed"]
    };
    ensure!(
        checked.manifest_sha256 == digest
            && ((m.runtime.system == "snes" && profile.is_none())
                || (profile.is_some_and(|p| (p.accepts_system)(&m.runtime.system))
                    && joined
                    && (m.scope.origin == RecordingOrigin::NextFrameBoundary
                        || nes_cold
                        || nes_save
                        || ((gb_save || gba_save || sms_save) && contextual))
                    && m.request.input_movie.is_none()))
            && m.runtime.adapter_id == "mesen2-live"
            && match m.scope.origin {
                RecordingOrigin::NextFrameBoundary => m.request.poll_replay.is_none(),
                RecordingOrigin::LaunchFirstInstruction =>
                    nes_cold && m.request.poll_replay.is_none(),
                RecordingOrigin::ResetRelease | RecordingOrigin::ExternalSaveAlignment =>
                    joined
                        && m.request.input_movie.is_none()
                        && m.request
                            .poll_replay
                            .as_ref()
                            .is_some_and(|plan| plan.format
                                == if nes_save {
                                    super::recording_manifest::PollReplayFormat::NesPort0V1
                                } else if gb_save {
                                    super::recording_manifest::PollReplayFormat::GbP1V1
                                } else if sms_save {
                                    super::recording_manifest::PollReplayFormat::SmsPortV1
                                } else if gba_save {
                                    super::recording_manifest::PollReplayFormat::GbaKeyinputV1
                                } else {
                                    super::recording_manifest::PollReplayFormat::SnesPort0V1
                                }
                                && plan.valid()),
                _ => false,
            }
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.request.event_filters.is_empty()
            && m.request.warmup_frames == 0
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && classes.len() == required.len() + usize::from(contextual)
            && required
                .iter()
                .all(|id| classes.iter().any(|c| c.id == *id)),
        "expected a complete pinned controller input interval"
    );
    let mut first_cpu = None;
    let mut next_cpu = None;
    let mut cpu_open_tick = None;
    let expected = plan_path
        .map(|path| -> Result<_> {
            let raw = path_safety::read_bounded_regular_file_no_follow(path, 256 * 1024)?;
            let rows: Vec<ControllerPollWord> = serde_json::from_slice(&raw)?;
            ensure!(
                rows.len() <= 1024,
                "expected replay exceeds native capacity"
            );
            Ok((rows, hex::encode(Sha256::digest(raw))))
        })
        .transpose()?;
    let declared = m.request.poll_replay.as_ref();
    if let (Some(declared), Some((external, _))) = (declared, &expected) {
        ensure!(
            declared.entries == *external,
            "external plan differs from declared reset plan"
        );
    }
    let planned = declared
        .map(|plan| plan.entries.as_slice())
        .or_else(|| expected.as_ref().map(|(rows, _)| rows.as_slice()));
    let member = m
        .members
        .iter()
        .find(|m| m.role == MemberRole::Events)
        .context("missing event member")?;
    let mut reader = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let mut file_hash = Sha256::new();
    let mut stream = Sha256::new();
    if let Some(p) = profile {
        stream.update(p.interval_hash_domain);
    } else if joined {
        stream.update(b"emucap-snes-controller-latches-with-cpu-v1\0");
    } else {
        stream.update(b"emucap-snes-controller-latches-v1\0");
    }
    if contextual {
        stream.update(context::HASH_DOMAIN);
    }
    let (mut bytes, mut sequence) = (0, 0);
    let (mut opening, mut closing, mut epoch, mut replay_count) = (None, None, None, 0);
    let mut opening_tick = None;
    let (mut count, mut last_tick, mut active_frame) = (0u64, 0, None);
    while let Some((line, complete)) = read_bounded_line(
        &mut reader,
        sequence + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut file_hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            complete && e.sequence == sequence,
            "incomplete poll event stream"
        );
        sequence += 1;
        let field = |s: &str| {
            e.payload[s]
                .as_u64()
                .with_context(|| format!("invalid poll {s}"))
        };
        if pending.is_some() {
            ensure!(
                e.class == joint,
                "Mesen poll context must immediately precede its joint sample"
            );
        }
        match e.class.as_str() {
            context::CLASS if contextual => {
                ensure!(
                    opening.is_some()
                        && closing.is_none()
                        && active_frame == Some(e.frame)
                        && e.clock.tick >= last_tick,
                    "Mesen poll context outside open frame"
                );
                pending = Some(context::Paired::read(
                    &e,
                    coverage.as_mut().context("missing poll context coverage")?,
                )?);
            }
            "frame_boundary" => {
                ensure!(
                    active_frame.replace(e.frame).is_none() && closing.is_none(),
                    "unpaired frame boundary"
                );
            }
            "frame_completed" => {
                ensure!(
                    active_frame.take() == Some(e.frame)
                        && opening.is_some()
                        && (closing.is_some() == (e.frame + 1 == m.scope.f_end)),
                    "incomplete poll frame"
                );
            }
            id if joined && id == cpu_fence => {
                ensure!(
                    e.clock.tick >= last_tick,
                    "CPU and controller clock order differs"
                );
                let poll_end_tick = last_tick;
                last_tick = e.clock.tick;
                let ordinal = field("native_count")?;
                let stamp = field("epoch")?;
                if next_cpu.is_none() {
                    first_cpu = Some(ordinal);
                    cpu_open_tick = Some(e.clock.tick);
                    next_cpu = Some(ordinal);
                    epoch = Some(stamp);
                } else {
                    ensure!(
                        Some(ordinal) == next_cpu
                            && Some(stamp) == epoch
                            && closing.is_some()
                            && e.clock.tick == poll_end_tick,
                        "joint CPU closing coordinates differ"
                    );
                }
            }
            id if joined && id == cpu => {
                ensure!(
                    opening.is_some()
                        && closing.is_none()
                        && active_frame == Some(e.frame)
                        && Some(field("epoch")?) == epoch
                        && e.clock.tick >= last_tick,
                    "CPU dispatch outside joint latch interval"
                );
                last_tick = e.clock.tick;
                next_cpu = Some(
                    next_cpu
                        .context("missing joint CPU opening fence")?
                        .checked_add(1)
                        .context("CPU counter overflow")?,
                );
            }
            id if id == fence || id == SAMPLE || id == joint => {
                ensure!(
                    active_frame == Some(e.frame) && closing.is_none() && e.clock.tick >= last_tick,
                    "poll outside open frame or regressed clock"
                );
                last_tick = e.clock.tick;
                let stamp = field("epoch")?;
                ensure!(
                    stamp > 0 && epoch.is_none_or(|prev| prev == stamp),
                    "poll epoch changed"
                );
                epoch = Some(stamp);
                if e.class == fence {
                    if profile.is_some() {
                        ensure!(
                            field("cpu_tick")? == e.clock.tick,
                            "input and CPU fence clocks differ"
                        );
                    }
                    if nes {
                        let port = NesPortTopology {
                            generation: field("topology_generation")?,
                            debugger_generation: field("debugger_generation")?,
                            port0_type: field("port0_type")?,
                            port1_type: field("port1_type")?,
                        };
                        ensure!(
                            port.generation > 0
                                && port.debugger_generation > 0
                                && (1..=2).contains(&port.port0_type)
                                && port.port1_type <= 3
                                && nes_port_topology.is_none_or(|prior| prior == port),
                            "unsupported or changed NES port configuration"
                        );
                        nes_port_topology = Some(port);
                    }
                    let counter = field("native_count")?;
                    let queued = field("replay_count")?;
                    ensure!(queued <= 1024, "invalid replay capacity");
                    if e.payload["closing"]
                        .as_bool()
                        .context("invalid poll fence")?
                    {
                        ensure!(
                            opening.is_some()
                                && counter == count
                                && queued == replay_count
                                && e.frame + 1 == m.scope.f_end,
                            "closing native latch count differs"
                        );
                        closing = Some(counter);
                    } else {
                        ensure!(
                            opening.is_none()
                                && e.frame == m.scope.f_start
                                && (!joined || cpu_open_tick == Some(e.clock.tick)),
                            "unexpected opening poll fence"
                        );
                        opening = Some(counter);
                        opening_tick = Some(e.clock.tick);
                        count = counter;
                        replay_count = queued;
                    }
                } else {
                    let base = opening.context("sample before opening poll fence")?;
                    count = count.checked_add(1).context("poll counter overflow")?;
                    if joined {
                        let next = field("next_cpu_ordinal")?.to_le_bytes();
                        stream.update(next);
                        if let Some(hash) = campaign_stream.as_deref_mut() {
                            hash.update(next);
                            hash.update([u8::from(replay_count > 0)]);
                        }
                        ensure!(
                            Some(field("next_cpu_ordinal")?) == next_cpu,
                            "latch CPU coordinate differs from dispatch order"
                        );
                    }
                    let supplied = field("supplied_word")?;
                    let selector = field("selector")?;
                    let valid_selector = profile.map_or(selector == 0x4016, |p| {
                        (p.valid_selector)(selector, supplied)
                    });
                    ensure!(
                        field("ordinal")? == count
                            && field("port")? == 0
                            && valid_selector
                            && supplied <= if profile.is_some() { 0xff } else { 0xfff }
                            && field("applied_word")? == supplied
                            && e.payload["replayed"].as_bool() == Some(replay_count > 0),
                        "poll count, selector or applied bits differ"
                    );
                    if contextual {
                        let pair = pending.take().context(
                            "joint sample missing immediately preceding Mesen poll context",
                        )?;
                        for value in pair.validate(&e, selector, supplied, replay_count > 0)? {
                            stream.update(value.to_le_bytes());
                            if let Some(hash) = campaign_stream.as_deref_mut() {
                                hash.update(value.to_le_bytes());
                            }
                        }
                    }
                    if nes {
                        let port = nes_port_topology.context("missing NES port fence")?;
                        let raw = field("native_word")?;
                        ensure!(
                            field("debugger_generation")? == port.debugger_generation
                                && field("topology_generation")? == port.generation
                                && Some(field("main_cpu_boundary_count")?) == next_cpu
                                && field("replay_mask")? == 255
                                && raw <= 255
                                && (replay_count > 0 || raw == supplied),
                            "NES native latch context differs"
                        );
                        stream.update(raw.to_le_bytes());
                        if let Some(hash) = campaign_stream.as_deref_mut() {
                            hash.update(raw.to_le_bytes());
                        }
                    }
                    // On GB the select lines are encoded in the bus byte. Preserve its original
                    // hash format; the other portable buses need an explicit port/address.
                    if profile.is_some() && !gb {
                        stream.update(selector.to_le_bytes());
                        if let Some(hash) = campaign_stream.as_deref_mut() {
                            hash.update(selector.to_le_bytes());
                        }
                    }
                    if let Some(rows) = planned {
                        let row = rows
                            .get(usize::try_from(count - base - 1)?)
                            .context("unexpected extra controller latch")?;
                        ensure!(
                            replay_count > 0
                                && u64::from(row.selector) == selector
                                && u64::from(row.controller_word) == supplied,
                            "supplied replay differs from expected plan"
                        );
                    }
                    for value in [
                        e.frame,
                        field("native_frame")?,
                        count,
                        e.clock.tick,
                        supplied,
                    ] {
                        stream.update(value.to_le_bytes());
                        if let Some(hash) = campaign_stream.as_deref_mut() {
                            hash.update(value.to_le_bytes());
                        }
                    }
                }
            }
            _ => anyhow::bail!("unexpected event in controller interval"),
        }
    }
    let first = opening.context("missing opening poll fence")?;
    let end = closing.context("missing closing poll fence")?;
    ensure!(
        active_frame.is_none()
            && pending.is_none()
            && bytes == member.bytes
            && hex::encode(file_hash.finalize()) == member.sha256
            && (replay_count == 0 || replay_count == end - first)
            && planned
                .is_none_or(|r| r.len() as u64 == replay_count && end - first == replay_count),
        "poll closure, replay length or member digest mismatch"
    );
    let digest = hex::encode(stream.finalize());
    let (latch_digest, p1_digest, input_digest) = match (profile, gb) {
        (None, _) => (Some(digest), None, None),
        (Some(_), true) => (None, Some(digest), None),
        (Some(_), false) => (None, None, Some(digest)),
    };
    if nes_cold {
        ensure!(
            first == 0 && first_cpu == Some(0),
            "NES launch-first controller or CPU counter did not start at zero"
        );
    }
    Ok(Receipt {
        maple_pending: None,
        wii_acl: None,
        gc_si: None,
        psp_controller: None,
        md_transactions: None,
        pce_controller: None,
        format: profile.map_or("emucap-snes-controller-polls-1", |p| p.format),
        manifest_sha256: checked.manifest_sha256.clone(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: if profile.is_some() {
            "mesen_master_clock"
        } else {
            "snes_master"
        },
        clock_epoch: epoch.context("missing poll epoch")?,
        opening_tick: opening_tick.context("missing opening poll tick")?,
        closing_tick: last_tick,
        opening_native_count: first,
        closing_native_count: end,
        polls: end - first,
        replayed: replay_count,
        latch_stream_sha256: latch_digest,
        p1_stream_sha256: p1_digest,
        input_stream_sha256: input_digest,
        nes_port_topology,
        declared_poll_replay_sha256: declared
            .map(|plan| serde_json::to_vec(plan).map(|raw| hex::encode(Sha256::digest(raw))))
            .transpose()?,
        joybus_stream_sha256: None,
        poll_context: coverage,
        joybus_replay_span: None,
        expected_replay_sha256: expected.map(|(_, hash)| hash),
        first_cpu_ordinal: first_cpu,
        end_cpu_ordinal_exclusive: next_cpu,
        instruction_trace: None,
    })
}
