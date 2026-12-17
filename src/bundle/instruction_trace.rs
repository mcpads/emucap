//! Recheck the bytes and CPU dispatch coverage of one published recording.
//! A generic event sequence establishes transport continuity. Only native
//! opcode ordinals bracketed by independently sampled counters establish
//! coverage of the selected CPU across the requested interval.
#[path = "instruction_trace_devices.rs"]
mod devices;
#[path = "instruction_first_dispatch.rs"]
mod first_dispatch;
#[path = "instruction_power_fence.rs"]
mod power_fence;
#[path = "instruction_r4300_entry.rs"]
pub(super) mod r4300_entry;
#[path = "instruction_snes_joint_projection.rs"]
mod snes_joint;
#[path = "instruction_xbox_launch.rs"]
mod xbox_launch;

use std::io::{BufRead, BufReader};

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};

use super::event::{read_bounded_line, EventEnvelope};
use super::instruction_block::{self, Schema};
pub use super::md_scheduler_interval::MdSchedulerInterval;
use super::md_scheduler_interval::ObservedMdScheduler;
use super::nds_instruction_interval::ObservedScheduler;
pub use super::nds_instruction_interval::{SchedulerInterval, SchedulerPosition};
use super::recording_manifest::{
    ExecutionOutcome, Integrity, MemberRole, RecordingLimits, RecordingManifest, RecordingOrigin,
};
use crate::event_contracts::EventContractRegistry;

const CHUNK_INSTRUCTIONS: u64 = 4096;
const MD_INSTRUCTION: &str = "md_cpu_instruction";
const MD_FENCE: &str = "md_instruction_fence";
const SNES_INSTRUCTION: &str = "snes_cpu_instruction";

pub use super::instruction_receipt::{
    compare_receipt, DispatchPosition, InstructionPoint, InstructionTraceReceipt, ProducerCoverage,
    TraceChunk,
};

struct ChunkWriter {
    chunks: Vec<TraceChunk>,
    first: Option<InstructionPoint>,
    last: Option<InstructionPoint>,
    records: u64,
    bytes: u64,
    content: Sha256,
    prev: Option<[u8; 32]>,
}

impl ChunkWriter {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            first: None,
            last: None,
            records: 0,
            bytes: 0,
            content: Sha256::new(),
            prev: None,
        }
    }

    fn push(&mut self, line: &[u8], event: &EventEnvelope) -> Result<()> {
        self.push_parts(event, event.clock.tick, number(event, "pc")?, line, &[]);
        Ok(())
    }

    fn push_parts(
        &mut self,
        event: &EventEnvelope,
        tick: u64,
        pc: u64,
        prefix: &[u8],
        state: &[u8],
    ) {
        let point = || InstructionPoint {
            event_sequence: event.sequence,
            frame: event.frame,
            clock_tick: tick,
            pc,
        };
        self.first.get_or_insert_with(point);
        self.last = Some(point());
        self.content.update(prefix);
        self.content.update(state);
        self.records += 1;
        self.bytes += (prefix.len() + state.len()) as u64;
        if self.records == CHUNK_INSTRUCTIONS {
            self.finish_chunk();
        }
    }

    fn finish_chunk(&mut self) {
        let Some(first) = self.first.take() else {
            return;
        };
        let last = self.last.take().expect("first and last are set together");
        let first_record = self.chunks.len() as u64 * CHUNK_INSTRUCTIONS;
        let content = std::mem::take(&mut self.content).finalize();
        let mut chain = Sha256::new();
        chain.update(b"emucap-instruction-chunk-v1\0");
        chain.update(self.prev.unwrap_or([0; 32]));
        chain.update(first_record.to_be_bytes());
        chain.update(self.records.to_be_bytes());
        chain.update(self.bytes.to_be_bytes());
        chain.update(content);
        let digest: [u8; 32] = chain.finalize().into();
        self.chunks.push(TraceChunk {
            first_record,
            records: self.records,
            bytes: self.bytes,
            first,
            last,
            content_sha256: hex::encode(content),
            previous_chain_sha256: self.prev.map(hex::encode),
            chain_sha256: hex::encode(digest),
        });
        self.prev = Some(digest);
        self.records = 0;
        self.bytes = 0;
    }
}

pub(super) use super::instruction_receipt::number;

#[path = "instruction_encoding.rs"]
mod encoding;

#[derive(Default)]
struct DispatchInterval {
    aica: super::dc_aica::Observed,
    psx_exceptions: super::psx_exception::Observed,
    md_irq: super::md_irq::Observed,
    ngp_port: super::ngp_port::Observed,
    ngp_input: super::ngp_input::Observed,
    psx_serial: super::psx_serial::Observed,
    pcfx_program: super::pcfx_program::Observed,
    ngp_program: super::ngp_program::Observed,
    pcfx_pad: super::pcfx_pad::Observed,
    saturn_pad: super::saturn_pad::Observed,
    gba_irq: super::gba_irq::Observed,
    dma: super::nds_dma::Observed,
    irq: super::nds_irq::Observed,
    pce_irq: super::pce_irq::Observed,
    psp_module: Option<super::psp_launch_module::Module>,
    ps2_entry: Option<super::ps2_elf_entry::Entry>,
    launch_pc: Option<u64>,
    launch_opcode: Option<u64>,
    xbox_reset: Option<[u8; 16]>,
    launch_first_seen: bool,
    sound_z80_open_counts: Option<[u64; 4]>,
    slave_open_power: Option<(bool, u64, u64)>,
    scheduler: ObservedScheduler,
    ws_dma: super::wswan_sound_dma::Observed,
    md_scheduler: ObservedMdScheduler,
    saturn_sound: Option<super::saturn_sound::Interval>,
    saturn_shared: super::saturn_shared_interval::Observed,
    rsp_tasks: super::n64_rsp_tasks::Observed,
    rsp_joint: super::n64_joint::Observed,
    rsp_r4300: Option<super::n64_rsp_clock::Interval>,
    neo_scheduler: super::neogeo_scheduler::Observed,
    cartridge: super::mednafen_fetch::Observed,
    snes_joint: Option<super::snes_joint_bus::Interval>,
    epoch: Option<u64>,
    first: u64,
    next: u64,
    closed: bool,
    active_frame: Option<u64>,
    neo_cold_sp: Option<u64>,
    start_position: Option<DispatchPosition>,
    end_position: Option<DispatchPosition>,
}

impl DispatchInterval {
    fn observe(&mut self, event: &EventEnvelope, scope: &TraceScope) -> Result<()> {
        if self.epoch.is_none() {
            ensure!(
                (event.sequence == 0
                    && event.class == "frame_boundary"
                    && event.frame == scope.start)
                    || (event.sequence == 1 && Some(event.class.as_str()) == scope.profile.fence),
                "opening instruction fence must immediately follow the initial frame boundary"
            );
        }
        if self.closed {
            ensure!(
                event.class == "frame_completed" && event.frame.checked_add(1) == Some(scope.end),
                "event observed after the closing instruction fence"
            );
        }
        match event.class.as_str() {
            "frame_boundary" => {
                self.active_frame = Some(event.frame);
                return Ok(());
            }
            "frame_completed" => {
                self.active_frame = None;
                return Ok(());
            }
            super::dc_aica_dma::ROW if scope.profile.fence == Some(super::dc_aica_dma::FENCE) => {
                ensure!(
                    self.active_frame == Some(event.frame),
                    "G2 DMA outside its native field"
                );
                return self.aica.dma_row(event, self.next, self.epoch);
            }
            super::dc_aica::UPLOAD
                if matches!(
                    scope.profile.fence,
                    Some(super::dc_aica::UPLOAD_FENCE | super::dc_aica_dma::FENCE)
                ) =>
            {
                ensure!(
                    self.active_frame == Some(event.frame),
                    "SH4 upload outside its native field"
                );
                return self.aica.upload(event, self.next, self.epoch);
            }
            class if Some(class) == scope.profile.fence || class == scope.profile.class => {}
            _ => return Ok(()),
        }
        ensure!(
            self.active_frame == Some(event.frame),
            "opcode or fence outside its native frame"
        );
        let ordinal = number(event, "ordinal")?;
        r4300_entry::check_rsp_order(scope.profile.class, event, ordinal)?;
        let epoch = number(event, "epoch")?;
        if scope.profile.class == super::ngp_program::ROW {
            self.ngp_program.observe(event)?;
        }
        if scope.profile.class == super::pcfx_program::ROW {
            self.pcfx_program.observe(event)?;
        }
        if scope.profile.class == super::dc_aica::ROW {
            self.aica.observe(event)?;
        }
        if Some(event.class.as_str()) == scope.profile.fence {
            let closing = event.payload["closing"]
                .as_bool()
                .context("fence needs closing flag")?;
            self.observe_power_fence(event, scope, closing, ordinal)?;
            self.observe_xbox_fence(event, scope, closing, ordinal, epoch)?;
            if matches!(
                scope.profile.fence,
                Some(super::ps2_elf_entry::FENCE | super::ps2_elf_entry::BIOS_FENCE)
            ) {
                super::ps2_elf_entry::Entry::observe_fence(
                    &mut self.ps2_entry,
                    event,
                    closing,
                    self.launch_first_seen,
                    scope.ps2_boot_identity.as_deref(),
                )?;
            }
            if matches!(
                scope.profile.class,
                "pcfx_v810_instruction_block" | super::pcfx_program::ROW
            ) && scope.origin == RecordingOrigin::ResetRelease
            {
                ensure!(
                    epoch > 0
                        && (if closing {
                            ordinal > 0
                        } else {
                            event.clock.tick == 0
                        }),
                    "empty V810 reset interval or invalid opening clock"
                );
            }
            if scope.profile.fence == Some("msx_z80_reset_fence") {
                super::msx_fetch::check_reset_fence(
                    event,
                    closing,
                    self.launch_first_seen,
                    epoch,
                    ordinal,
                )?;
            }
            if scope.profile.fence == Some(super::neogeo_cold::FENCE) {
                super::neogeo_cold::check_fence(
                    event,
                    closing,
                    self.launch_first_seen,
                    epoch,
                    ordinal,
                    &mut self.launch_pc,
                    &mut self.neo_cold_sp,
                )?;
            }
            if scope.profile.fence == Some(super::np2kai_launch::FENCE) {
                super::np2kai_launch::check_fence(event, closing, self.launch_first_seen)?;
                if !closing {
                    self.launch_pc = Some(super::np2kai_launch::ENTRY_PC);
                }
            }
            if scope.profile.fence == Some(super::dc_maple::ELF_FENCE) {
                ensure!(
                    number(event, "entry_pc")? == 0x8c010000 && epoch > 0,
                    "invalid Reios ELF title entry"
                );
                if closing {
                    ensure!(
                        self.launch_first_seen
                            && self.launch_opcode == Some(number(event, "entry_opcode")?),
                        "missing or changed SH-4 ELF entry instruction"
                    );
                } else {
                    ensure!(
                        ordinal == 0 && event.frame == 0,
                        "late SH-4 ELF launch fence"
                    );
                    self.launch_pc = Some(0x8c010000);
                    self.launch_opcode = Some(number(event, "entry_opcode")?);
                }
            }
            let rsp_cold = scope.profile.cpu == "rsp"
                && scope.origin == RecordingOrigin::LaunchFirstInstruction;
            if matches!(
                event.class.as_str(),
                super::n64_rsp_clock::FENCE | super::n64_rsp_clock::VI_FENCE
            ) {
                super::n64_rsp_clock::observe(&mut self.rsp_r4300, event, rsp_cold, closing)?;
            }
            if rsp_cold {
                ensure!(
                    epoch > 0
                        && if closing {
                            self.launch_first_seen && number(event, "lle_tasks")? > 0
                        } else {
                            event.frame == 0 && ordinal == 0 && number(event, "lle_tasks")? == 0
                        },
                    "invalid RSP cold task or dispatch fence"
                );
            }
            if scope.profile.fence == Some(r4300_entry::FENCE) {
                self.observe_r4300_launch_fence(event, closing, ordinal, epoch)?;
            }
            if matches!(
                event.class.as_str(),
                "psp_allegrex_launch_fence" | super::psp_launch_module::FENCE
            ) {
                self.launch_pc = Some(super::psp_launch_module::check_fence(
                    event,
                    scope.origin,
                    scope.start,
                    self.launch_pc,
                    self.launch_first_seen,
                    &mut self.psp_module,
                )?);
            }
            if scope.profile.fence == Some("dolphin_ppc_launch_fence") {
                let pc = number(event, "entry_pc")?;
                ensure!(
                    event.payload["initial_partial_field"].as_bool() == Some(!closing),
                    "invalid Dolphin initial partial field"
                );
                if closing {
                    ensure!(
                        (self.launch_first_seen || ordinal == 0) && self.launch_pc == Some(pc),
                        "unobserved Dolphin entry dispatch"
                    );
                } else {
                    ensure!(
                        ordinal == 0
                            && epoch != 0
                            && event.frame == 0
                            && pc <= u32::MAX as u64
                            && pc.is_multiple_of(4),
                        "invalid Dolphin launch fence"
                    );
                    self.launch_pc = Some(pc);
                }
            }
            let native_count = match scope.profile.fence {
                Some("snes_instruction_fence" | "mesen_instruction_fence") => None,
                Some(
                    "snes_instruction_counter_fence"
                    | "snes_spc_instruction_counter_fence"
                    | super::gb_save_boundary::FENCE
                    | super::sms_save_boundary::FENCE
                    | super::nes_save_boundary::FENCE
                    | super::gba_save_boundary::FENCE
                    | "mesen_instruction_counter_fence",
                ) => {
                    ensure!(
                        closing || ordinal == 0,
                        "relative opening fence must start at zero"
                    );
                    Some(number(event, "native_count")?)
                }
                _ => Some(ordinal),
            };
            let position = native_count.map(|ordinal| DispatchPosition {
                ordinal,
                tick: event.clock.tick,
            });
            if !closing {
                self.start_position = position;
                ensure!(
                    self.epoch.is_none() && event.frame == scope.start,
                    "duplicate or late opening fence"
                );
                ensure!(
                    !matches!(
                        scope.origin,
                        RecordingOrigin::ResetRelease | RecordingOrigin::LaunchFirstInstruction
                    ) || ordinal == 0
                        || scope.profile.fence == Some(super::ps2_elf_entry::FENCE),
                    "reset recording missed initial opcodes"
                );
                self.epoch = Some(epoch);
                self.first = ordinal;
                self.next = ordinal;
                return Ok(());
            }
            self.end_position = position;
            if let (Some(start), Some(end)) = (self.start_position, position) {
                ensure!(
                    end.ordinal.checked_sub(start.ordinal) == ordinal.checked_sub(self.first)
                        && end.ordinal >= start.ordinal
                        && end.tick >= start.tick,
                    "native counter or clock span differs from the dispatch interval"
                );
            }
            ensure!(
                event.frame.checked_add(1) == Some(scope.end),
                "closing fence outside final frame"
            );
        }
        ensure!(
            self.epoch == Some(epoch) && !self.closed,
            "opcode or fence outside its native epoch"
        );
        ensure!(
            self.next == ordinal,
            "native opcode ordinal mismatch: expected {}, observed {ordinal}",
            self.next
        );
        if Some(event.class.as_str()) == scope.profile.fence {
            self.closed = true;
        } else {
            self.observe_xbox_first(event, ordinal)?;
            self.check_first_dispatch(event, scope, ordinal)?;
            let count = if Schema::for_class(&event.class).is_some() {
                number(event, "rows")?
            } else {
                1
            };
            self.next = ordinal
                .checked_add(count)
                .context("native opcode ordinal overflow")?;
        }
        Ok(())
    }

    fn finish(&self, cpu: &'static str) -> Result<ProducerCoverage> {
        ensure!(self.closed, "missing closing instruction fence");
        Ok(ProducerCoverage::NativeOrdinals {
            cpu,
            clock_epoch: self.epoch.context("missing opening instruction fence")?,
            first_ordinal: self.first,
            end_ordinal_exclusive: self.next,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct InstructionProfile {
    pub(super) cpu: &'static str,
    pub(super) class: &'static str,
    pub(super) fence: Option<&'static str>,
}

#[path = "instruction_profile.rs"]
mod instruction_profile;
pub(super) use instruction_profile::selected_profile;

struct TraceScope {
    neo_transfer: bool,
    xbox_firmware: Option<String>,
    ps2_boot_identity: Option<String>,
    pce_irq: super::pce_irq::Selection,
    dma: bool,
    dma_irq: bool,
    irq: bool,
    rsp_tasks: bool,
    rsp_joint: bool,
    ngp_port: bool,
    ngp_port_plan: Option<super::recording_manifest::ControllerPollReplay>,
    ngp_input: Option<super::ngp_input::Profile>,
    psx_serial: Option<super::psx_serial::Profile>,
    pcfx_pad: Option<super::pcfx_pad::Profile>,
    saturn_pad: Option<super::saturn_pad::Profile>,
    gba_irq: bool,
    psx_exceptions: bool,
    md_irq: bool,
    neo_cd: bool,
    md_bus: bool,
    ws_dma: bool,
    md_fm: bool,
    saturn_scu: bool,
    start: u64,
    end: u64,
    origin: RecordingOrigin,
    profile: InstructionProfile,
    fenced: bool,
}

#[derive(Default)]
pub(super) struct TraceHistory {
    sound: Option<super::saturn_sound::Position>,
    neo: super::neogeo_transfer::Ledger,
    direct: std::collections::BTreeMap<u32, u32>,
    dma: std::collections::BTreeMap<u32, u32>,
}

fn read_trace(
    mut reader: impl BufRead,
    limits: &RecordingLimits,
    scope: &TraceScope,
    expected_hash: &str,
    history: &mut TraceHistory,
    mut guest_stream: Option<&mut Sha256>,
    mut observe: impl FnMut(&EventEnvelope) -> Result<()>,
) -> Result<(Vec<TraceChunk>, DispatchInterval)> {
    let mut stream_hash = Sha256::new();
    let mut bytes = 0;
    let mut records = 0u64;
    let mut writer = ChunkWriter::new();
    let mut dispatch = DispatchInterval::default();
    dispatch.aica.pending = std::mem::take(&mut history.direct);
    dispatch.aica.dma.pending = std::mem::take(&mut history.dma);
    let mut sound_fields = (scope.profile.class == super::saturn_sound::OP)
        .then(|| super::saturn_sound::Fields::new(scope.start, history.sound));
    let block_schema = Schema::for_class(scope.profile.class);
    let mut micro_clock = super::pcsx2_secondary::PairClock::default();
    let mut frame_rows = 0u64;
    let mut last_tick = None;
    if block_schema.is_some() {
        ensure!(
            scope.fenced
                && scope
                    .end
                    .checked_sub(scope.start)
                    .is_some_and(|n| (1..=instruction_block::MAX_FRAMES).contains(&n)),
            "instruction block interval exceeds frame bounds"
        );
    }
    while let Some((line, complete)) = read_bounded_line(
        &mut reader,
        records + 1,
        limits.max_line_bytes,
        limits.max_bytes,
        &mut bytes,
        &mut stream_hash,
    )? {
        ensure!(complete, "unterminated event record");
        records += 1;
        ensure!(
            records <= limits.max_events,
            "event count exceeds recording limit"
        );
        let mut event: EventEnvelope = serde_json::from_slice(&line)?;
        if matches!(
            event.class.as_str(),
            super::dc_aica::UPLOAD | super::dc_aica_dma::ROW
        ) {
            if let Some(hash) = guest_stream.as_deref_mut() {
                let mut data = event.payload.clone();
                data.as_object_mut()
                    .context("missing SH4 upload data")?
                    .remove("epoch");
                data.sort_all_objects();
                hash.update(event.class.as_bytes());
                hash.update(event.clock.tick.to_le_bytes());
                hash.update(serde_json::to_vec(&data)?);
            }
        }
        dispatch.observe_devices(&event, scope, guest_stream.as_deref_mut())?;
        micro_clock.fence(&event)?;
        if scope.fenced {
            let mut interior_sound_fence = false;
            if let Some(fields) = sound_fields.as_mut() {
                fields.observe(
                    &event,
                    dispatch.next,
                    dispatch.epoch,
                    guest_stream.as_deref_mut(),
                )?;
                if event.class == super::saturn_sound::FENCE {
                    interior_sound_fence = if event.payload["closing"] == true {
                        event.frame.checked_add(1) != Some(scope.end)
                    } else {
                        event.frame != scope.start
                    };
                }
            }
            if !interior_sound_fence {
                dispatch.observe(&event, scope)?;
            }
            if matches!(
                scope.profile.class,
                super::pce_decode::CLASS
                    | super::mednafen_fetch::PCE_CLASS
                    | super::mednafen_fetch::WS_CLASS
                    | super::md_cartridge_fetch::CLASS
                    | super::md_cartridge_fetch::STREAM
                    | super::wswan_stream::CLASS
            ) {
                dispatch.cartridge.observe(&event)?;
            }
            if scope.profile.class == super::neogeo_scheduler::CLASS {
                if scope.neo_transfer {
                    history.neo.observe(&event)?;
                }
                dispatch.neo_scheduler.observe_hashed(
                    &event,
                    scope.neo_cd,
                    guest_stream.as_deref_mut(),
                )?;
            }
            if scope.profile.class == super::saturn_shared_interval::OP {
                if matches!(
                    event.class.as_str(),
                    super::saturn_shared_interval::BUS
                        | super::saturn_shared_interval::BUS_FENCE
                        | super::saturn_scu_words::SERVICE
                        | super::saturn_scu_words::FENCE
                ) {
                    ensure!(
                        dispatch.active_frame == Some(event.frame),
                        "Saturn shared RAM event outside active field"
                    );
                }
                dispatch.saturn_shared.observe(
                    &event,
                    scope.saturn_scu,
                    guest_stream.as_deref_mut(),
                )?;
                if matches!(
                    event.class.as_str(),
                    super::saturn_shared_interval::BUS | super::saturn_scu_words::SERVICE
                ) {
                    observe(&event)?;
                }
            }
            if scope.ws_dma {
                if matches!(
                    event.class.as_str(),
                    super::wswan_sound_dma::ROW | super::wswan_sound_dma::FENCE
                ) {
                    ensure!(
                        dispatch.active_frame == Some(event.frame),
                        "SoundDMA outside active field"
                    );
                }
                dispatch.ws_dma.observe(
                    &event,
                    dispatch.next,
                    dispatch.epoch,
                    scope.origin,
                    guest_stream.as_deref_mut(),
                )?;
            }
            if scope.profile.class == "md_scheduler_instruction" {
                let fence = Some(event.class.as_str()) == scope.profile.fence;
                if fence || event.class == scope.profile.class {
                    dispatch.md_scheduler.observe(&event, fence)?;
                }
                if scope.md_fm {
                    if matches!(
                        event.class.as_str(),
                        super::md_fm::EVENT | super::md_fm::FENCE
                    ) {
                        ensure!(
                            dispatch.active_frame == Some(event.frame),
                            "YM2612 write outside active frame"
                        );
                    }
                    dispatch.md_scheduler.observe_fm(
                        &event,
                        dispatch.epoch,
                        guest_stream.as_deref_mut(),
                    )?;
                }
                if scope.md_bus {
                    if matches!(
                        event.class.as_str(),
                        super::md_bus_control::EVENT | super::md_bus_control::FENCE
                    ) {
                        ensure!(
                            dispatch.active_frame == Some(event.frame),
                            "MD bus observation outside active frame"
                        );
                    }
                    dispatch.md_scheduler.observe_bus(
                        &event,
                        dispatch.epoch,
                        guest_stream.as_deref_mut(),
                    )?;
                }
            }
            if scope.profile.class.starts_with("nds_") {
                let fence = Some(event.class.as_str()) == scope.profile.fence;
                if fence || event.class == scope.profile.class {
                    dispatch
                        .scheduler
                        .observe(scope.profile.cpu, &event, fence)?;
                }
            }
        }
        if event.class == scope.profile.class
            || (scope.rsp_joint && event.class == super::n64_joint::BLOCK)
            || (scope.dma && event.class == super::nds_dma::EVENT)
        {
            observe(&event)?;
        }
        if let Some(schema) = block_schema {
            if event.class == "frame_boundary" {
                frame_rows = 0;
            }
            if event.class == scope.profile.class
                || Some(event.class.as_str()) == scope.profile.fence
            {
                ensure!(
                    last_tick.is_none_or(|previous| previous <= event.clock.tick),
                    "instruction block or fence clock regressed"
                );
                last_tick = Some(event.clock.tick);
            }
            if event.class == scope.profile.class {
                let rows = number(&event, "rows")?;
                frame_rows = frame_rows
                    .checked_add(rows)
                    .context("instruction frame row count overflow")?;
                ensure!(
                    frame_rows <= instruction_block::MAX_ROWS_PER_FRAME,
                    "instruction frame exceeds logical row budget"
                );
                let hex = event.payload["block_hex"]
                    .as_str()
                    .context("missing instruction block bytes")?;
                ensure!(
                    hex.len() <= 2 * instruction_block::MAX_BYTES,
                    "instruction block exceeds encoded size limit"
                );
                let data = hex::decode(hex)?;
                let header = instruction_block::header(schema, &data)?;
                ensure!(
                    header.rows == rows
                        && header.ordinal == number(&event, "ordinal")?
                        && header.tick == event.clock.tick,
                    "instruction block header and envelope disagree"
                );
                let mut prefix = [0; 16];
                prefix[..8].copy_from_slice(&event.frame.to_le_bytes());
                instruction_block::decode(schema, &data, |ordinal, tick, pc, state| {
                    if matches!(schema, Schema::Vu0 | Schema::Vu1) {
                        micro_clock.row(tick, state, matches!(schema, Schema::Vu1))?;
                    }
                    if matches!(schema, Schema::V810)
                        && scope.origin == RecordingOrigin::ResetRelease
                        && ordinal == 0
                    {
                        ensure!(
                            pc == 0xfffffff0 && tick == 0,
                            "unexpected V810 reset dispatch"
                        );
                    }
                    if matches!(schema, Schema::Rsp) {
                        ensure!(
                            tick == ordinal,
                            "RSP block tick differs from dispatch ordinal"
                        );
                    }
                    prefix[8..].copy_from_slice(&tick.to_le_bytes());
                    writer.push_parts(&event, tick, pc.into(), &prefix, state);
                    if let Some(hash) = guest_stream.as_deref_mut() {
                        hash.update(prefix);
                        hash.update(state);
                    }
                    last_tick = Some(tick);
                    Ok(())
                })?;
            }
            continue;
        }
        if event.class == scope.profile.class {
            encoding::validate_dispatch(&event, scope.neo_cd)?;
            writer.push(&line, &event)?;
            if let Some(hash) = guest_stream.as_deref_mut() {
                // Fences already check local ordinals and epochs. Neither identifies guest
                // state across different launches or partitions of the same interval.
                event.payload.sort_all_objects();
                let payload = event
                    .payload
                    .as_object_mut()
                    .context("expected opcode fields")?;
                payload.remove("ordinal");
                payload.remove("epoch");
                let row = serde_json::to_vec(&(event.frame, event.clock.tick, payload))?;
                hash.update(row);
                hash.update(b"\n");
            }
        }
    }
    // This pass derives chunks from the checked member. A replacement between
    // passes cannot supply receipt bytes for a different verified stream.
    ensure!(
        hex::encode(stream_hash.finalize()) == expected_hash,
        "trace member digest mismatch"
    );
    writer.finish_chunk();
    if let Some(fields) = sound_fields {
        let span = fields.finish(scope.end)?;
        history.sound = Some(span.end);
        dispatch.saturn_sound = Some(span);
    }
    history.direct = std::mem::take(&mut dispatch.aica.pending);
    history.dma = std::mem::take(&mut dispatch.aica.dma.pending);
    Ok((writer.chunks, dispatch))
}

pub use super::instruction_receipt::verify;

pub(super) struct VerifiedWindow {
    pub receipt: InstructionTraceReceipt,
    pub runtime: super::recording_manifest::RuntimeIdentity,
    pub irq_edges: super::nds_irq::Edges,
    pub aica_upload_span: Option<(u64, u64)>,
    pub positions: Option<(DispatchPosition, DispatchPosition)>,
}

pub(super) use super::instruction_receipt::verify_window;

#[path = "instruction_trace_read.rs"]
mod read;
pub(super) use read::{
    only_class, verify_checked_window, verify_checked_window_observing, verify_window_with_history,
};

#[cfg(test)]
#[path = "instruction_block_trace_tests.rs"]
mod compact_tests;
