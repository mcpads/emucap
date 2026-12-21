use super::dispatch::{coordinates, registers, Position, Row, View, ROW_BYTES};
use super::*;
use crate::bundle::recording_manifest::ContentIdentity;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::recording_capability::RecordingCapability;
use std::collections::VecDeque;

// NDT1 permits 256 rows (112,640 hex bytes) per RSP reply.
const PAGE: u64 = 256;
const MAX_ROWS: u64 = 1_200_000;
const PROFILES: [Profile; 3] = [
    Profile {
        opcode: "nds_arm9_instruction",
        fence: "nds_arm9_instruction_fence",
        clock: "desmume.scheduler",
        page: PAGE,
        rows: MAX_ROWS,
    },
    Profile {
        opcode: "nds_arm7_instruction",
        fence: "nds_arm7_instruction_fence",
        clock: "desmume.scheduler",
        page: PAGE,
        rows: MAX_ROWS,
    },
    Profile {
        opcode: "nds_scheduler_instruction",
        fence: "nds_scheduler_instruction_fence",
        clock: "desmume.dispatch_order",
        page: PAGE,
        rows: MAX_ROWS,
    },
];
pub(super) struct Recorder {
    pub host: Value,
    pub capability: RecordingCapability,
    pub(super) content: ContentIdentity,
    pub(super) saved_scheduler: bool,
    pub entry: Option<direct_entry::Entry>,
}
fn map_archive(error: archive::Error) -> NdsBridgeError {
    match error {
        archive::Error::Invalid(s) => NdsBridgeError::BadParams(s),
        archive::Error::Cancelled => NdsBridgeError::Cancelled,
        other => NdsBridgeError::Emulator(other.to_string()),
    }
}
impl<G: GdbTransport> NdsBridge<G> {
    pub(super) fn initialize_recording(&mut self) -> NdsResult<()> {
        let env = |key| std::env::var_os(key).filter(|s| !s.is_empty());
        let host = env("EMUCAP_NDS_HOST_BUILD");
        let content = env("EMUCAP_NDS_CONTENT_IDENTITY");
        if host.is_none() && content.is_none() {
            return Ok(());
        }
        let bad = || NdsBridgeError::BadState("invalid NDS recording launch identity".into());
        let parse = |text: Option<std::ffi::OsString>| -> NdsResult<Value> {
            serde_json::from_str(text.as_deref().and_then(|v| v.to_str()).ok_or_else(bad)?)
                .map_err(|_| bad())
        };
        let host = parse(host)?;
        let content: ContentIdentity =
            serde_json::from_value(parse(content)?).map_err(|_| bad())?;
        let sha = |v: &str| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit());
        if [
            "binary_sha256",
            "patchset_sha256",
            "firmware_manifest_sha256",
        ]
        .iter()
        .any(|k| host[k].as_str().is_none_or(|v| !sha(v)))
            || ["upstream", "commit"]
                .iter()
                .any(|k| host[k].as_str().is_none_or(str::is_empty))
            || content.sha256.as_deref().is_none_or(|v| !sha(v))
            || content.bytes == 0
            || self.env.launch_id.is_none()
        {
            return Err(bad());
        }
        if self.owned_exchange("qEmucap,traceVersion")? != "NDT1" {
            return Err(NdsBridgeError::BadState(
                "NDT1 interpreter trace unavailable".into(),
            ));
        }
        let mut capability =
            archive::profiles_capability(&PROFILES, 1_200_004, 1024 * 1024 * 1024, 120_000)
                .map_err(map_archive)?;
        self.dma_archive = self.owned_exchange("qEmucap,dmaVersion")? == "NDMA1";
        if self.dma_archive {
            key_reads::add_classes(&mut capability, [dma_archive::EVENT, dma_archive::FENCE])?;
        }
        self.dma_irq_archive = self.owned_exchange("qEmucap,dmaIrqVersion")? == "NDIRQ1";
        if self.dma_irq_archive {
            key_reads::add_classes(
                &mut capability,
                [dma_archive::IRQ_EVENT, dma_archive::IRQ_FENCE],
            )?;
        }
        self.irq_history = self.owned_exchange("qEmucap,irqVersion")? == "NIRQ1";
        if self.irq_history {
            self.irq_frame_archive = self.owned_exchange("qEmucap,irqArchiveVersion")? == "NIRQ2";
            key_reads::add_classes(&mut capability, [irq_archive::EVENT, irq_archive::FENCE])?;
        }
        self.probe_ram_writer()?;
        self.keys.available = self.owned_exchange("qEmucap,keysVersion")? == "NDK1";
        if self.keys.available {
            key_reads::capability(&mut capability)?;
        }
        let entry = if env("EMUCAP_NDS_DIRECT_ENTRY").as_deref() == Some(std::ffi::OsStr::new("1"))
        {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.native_halt()?.0 {
                if Instant::now() >= deadline {
                    return Err(NdsBridgeError::BadState(
                        "direct DS boot did not park".into(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let e = direct_entry::Entry::parse(&self.owned_exchange("qEmucap,entryPosition")?)
                .map_err(map_archive)?;
            capability.origins.push(crate::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction);
            key_reads::add_classes(&mut capability, [direct_entry::FENCE])?;
            Some(e)
        } else {
            None
        };
        if let Some(rtc) = host["firmware_manifest"].get("rtc") {
            if rtc != "NRTC1"
                || entry.is_none()
                || self.owned_exchange("qEmucap,traceRtc")? != "NRTC1"
            {
                return Err(NdsBridgeError::BadState(
                    "native DS scheduler clock did not confirm the selected RTC".into(),
                ));
            }
        }
        let saved_scheduler = self.owned_exchange("qEmucap,savedVersion")? == "NDSR1";
        if saved_scheduler {
            capability.origins.push(
                crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment,
            );
            if self.keys.available && self.owned_exchange("qEmucap,keysPlanVersion")? == "NDKP1" {
                use crate::live::recording_capability::RecordingCapabilityOrigin::{
                    ExternalSaveAlignment, NextFrameBoundary,
                };
                capability.poll_replay =
                    Some(crate::bundle::recording_manifest::PollReplayFormat::NdsKeyV1);
                capability.poll_replay_origins = vec![ExternalSaveAlignment, NextFrameBoundary];
            }
            key_reads::add_classes(&mut capability, [])?;
        }
        self.recording = Some(Recorder {
            saved_scheduler,
            entry,
            host,
            content,
            capability,
        });
        Ok(())
    }
    pub(super) fn record_window(&mut self, params: &Value) -> NdsResult<Value> {
        let req: archive::Window = serde_json::from_value(params.clone())
            .map_err(|e| NdsBridgeError::BadParams(e.to_string()))?;
        let rec = self
            .recording
            .as_ref()
            .ok_or_else(|| NdsBridgeError::BadState("NDS recording not admitted".into()))?;
        let joint_keys = req.selects(crate::bundle::nds_key_input::READ);
        if !crate::bundle::nds_key_input::valid_plan(req.poll_replay.as_ref(), joint_keys)
            || (self.queued_keys() && (req.save_start.is_some() || req.poll_replay.is_some()))
        {
            return Err(NdsBridgeError::BadParams(
                "DS keypad plan conflicts with the selected recording".into(),
            ));
        }
        if joint_keys != req.selects(crate::bundle::nds_key_input::FENCE)
            || (joint_keys && (!req.selects(PROFILES[2].opcode) || !req.selects("frame_completed")))
        {
            return Err(NdsBridgeError::BadParams(
                "DS keypad reads require both key classes with complete joint CPU frames".into(),
            ));
        }
        let irqs = req.selects(irq_archive::EVENT);
        if irqs != req.selects(irq_archive::FENCE)
            || (irqs
                && (joint_keys
                    || !req.selects(PROFILES[2].opcode)
                    || !req.selects("frame_completed")
                    || !req.selects(PROFILES[2].fence)))
        {
            return Err(NdsBridgeError::BadParams(
                "IRQ history requires complete joint CPU frames and the two IRQ classes".into(),
            ));
        }
        let beats = req.selects(dma_archive::EVENT);
        let lifecycle = req.selects(dma_archive::IRQ_EVENT);
        let dma = beats || lifecycle;
        if beats != req.selects(dma_archive::FENCE)
            || lifecycle != req.selects(dma_archive::IRQ_FENCE)
            || (lifecycle && (!self.dma_irq_archive || beats))
            || (dma
                && (!self.dma_archive
                    || irqs
                    || joint_keys
                    || req.origin
                        != crate::bundle::recording_manifest::RecordingOrigin::NextFrameBoundary
                    || !req.selects(PROFILES[2].opcode)
                    || !req.selects(PROFILES[2].fence)
                    || !req.selects("frame_completed")))
        {
            return Err(NdsBridgeError::BadParams(
                "DMA requires complete joint interpreter VBlank frames".into(),
            ));
        }
        if let Some(start) = &req.save_start {
            if !rec.saved_scheduler
                || !matches!(
                    start.declaration.alignment,
                    crate::bundle::save_start::InstructionBoundary::Nds(_)
                )
                || irqs
                || ![
                    PROFILES[2].opcode,
                    PROFILES[2].fence,
                    "frame_boundary",
                    "frame_completed",
                ]
                .iter()
                .all(|id| req.selects(id))
            {
                return Err(NdsBridgeError::BadParams(
                    "restored DS recording requires the complete joint scheduler profile".into(),
                ));
            }
        }
        let launch = req.origin
            == crate::bundle::recording_manifest::RecordingOrigin::LaunchFirstInstruction;
        if launch != req.selects(direct_entry::FENCE)
            || (launch
                && (rec.entry.is_none()
                    || joint_keys
                    || irqs
                    || !req.selects(PROFILES[2].opcode)
                    || req.selects(PROFILES[2].fence)
                    || !req.selects("frame_boundary")
                    || !req.selects("frame_completed")))
        {
            return Err(NdsBridgeError::BadParams(
                "direct DS boot requires both CPUs and the native launch fence".into(),
            ));
        }
        let index = req
            .profile_index_with_side_events(
                &PROFILES,
                &[
                    direct_entry::FENCE,
                    dma_archive::EVENT,
                    dma_archive::FENCE,
                    dma_archive::IRQ_EVENT,
                    dma_archive::IRQ_FENCE,
                    irq_archive::EVENT,
                    irq_archive::FENCE,
                    crate::bundle::nds_key_input::READ,
                    crate::bundle::nds_key_input::FENCE,
                ],
            )
            .map_err(map_archive)?;
        req.validate(
            if launch {
                &direct_entry::PROFILE
            } else {
                &PROFILES[index]
            },
            &rec.capability,
            self.env.launch_id.as_deref(),
        )
        .map_err(map_archive)?;
        if req.content_identity.sha1 != rec.content.sha1
            || req.content_identity.sha256 != rec.content.sha256
            || req.content_identity.bytes != rec.content.bytes
        {
            return Err(NdsBridgeError::BadState(
                "NDS recording content differs from launch".into(),
            ));
        }
        self.drain_scheduler_stops()?;
        if !self.events.is_empty()
            || !self.arm9.events.is_empty()
            || self.arm7.as_ref().is_some_and(|c| !c.events.is_empty())
            || !self.native_halt()?.0
        {
            return Err(NdsBridgeError::BadState(
                "NDS recording requires a verified halt and drained events".into(),
            ));
        }
        let (last, terminal) = match index {
            0 => self.capture::<0>(&req),
            1 => self.capture::<1>(&req),
            2 => self.capture::<2>(&req),
            _ => unreachable!(),
        }
        .map_err(map_archive)?;
        self.last_recording = Some(last);
        Ok(terminal)
    }
    fn capture<const INDEX: usize>(
        &mut self,
        req: &archive::Window,
    ) -> archive::Result<(Value, Value)> {
        let progress = self.recording_progress.clone();
        let cancel = self.request_cancellation.clone().unwrap_or_default();
        let entry = if req.selects(direct_entry::FENCE) {
            self.recording.as_ref().and_then(|r| r.entry)
        } else {
            None
        };
        let mut source = Producer::<G, INDEX> {
            entry,
            bridge: self,
            position: None,
            open: None,
            close: None,
            queued: Default::default(),
            consumed: [0; 2],
            last_tick: [0; 2],
            last_global: None,
            keys: req.selects(crate::bundle::nds_key_input::READ),
            dma: req.selects(dma_archive::EVENT) || req.selects(dma_archive::IRQ_EVENT),
            dma_lifecycle: req.selects(dma_archive::IRQ_EVENT),
            irqs: req.selects(irq_archive::EVENT),
            device_limit: req.event_limit().min(MAX_ROWS),
            device_open: None,
            device_events: Default::default(),
            key_cursor: None,
            declared_keys: req.poll_replay.as_ref().map(|p| p.entries.clone().into()),
            acquired_replay: false,
        };
        archive::record(&mut source, req, progress, cancel)
    }
}
struct Producer<'a, G, const INDEX: usize> {
    bridge: &'a mut NdsBridge<G>,
    entry: Option<direct_entry::Entry>,
    position: Option<Position>,
    open: Option<Position>,
    close: Option<Position>,
    queued: [VecDeque<Row>; 2],
    consumed: [u64; 2],
    last_tick: [u64; 2],
    last_global: Option<u64>,
    declared_keys: Option<VecDeque<crate::bundle::recording_manifest::ControllerPollWord>>,
    acquired_replay: bool,
    dma_lifecycle: bool,
    dma: bool,
    irqs: bool,
    device_limit: u64,
    device_open: Option<archive::ResponsePosition>,
    device_events: VecDeque<archive::DispatchSideEvent>,
    keys: bool,
    key_cursor: Option<archive::ResponsePosition>,
}
const TAGGED: usize = ROW_BYTES + 1;
impl<G: GdbTransport, const INDEX: usize> Producer<'_, G, INDEX> {
    fn view() -> View {
        [View::Arm9, View::Arm7, View::Joint][INDEX]
    }
    fn key_plan(&self, prefix: &str) -> archive::Result<Option<String>> {
        use std::fmt::Write;
        let Some(rows) = &self.declared_keys else {
            return Ok(None);
        };
        let mut packet = prefix.to_owned();
        for row in rows {
            let (cpu, address, width) =
                crate::bundle::nds_key_input::selector_parts(row.selector, row.controller_word)
                    .ok_or_else(|| archive::protocol("invalid DS key plan"))?;
            write!(packet, "{cpu},{address},{width},{};", row.controller_word).unwrap();
        }
        Ok(Some(packet))
    }
    fn packet(&mut self, request: &str) -> archive::Result<String> {
        self.bridge
            .owned_exchange(request)
            .map_err(archive::protocol)
    }
    fn fill(&mut self, cpu: usize, open: Position, close: Position) -> archive::Result<()> {
        let total = close.ordinal[cpu] - open.ordinal[cpu];
        if !self.queued[cpu].is_empty() || self.consumed[cpu] == total {
            return Ok(());
        }
        let count = PAGE.min(total - self.consumed[cpu]);
        let raw = self.packet(&format!(
            "qEmucap,tracePart:{cpu},{},{count}",
            self.consumed[cpu]
        ))?;
        if raw.len() != count as usize * ROW_BYTES * 2 {
            return Err(archive::protocol("invalid NDT1 page size"));
        }
        let bytes = hex::decode(raw).map_err(archive::protocol)?;
        self.queued[cpu].extend(bytes.as_chunks::<ROW_BYTES>().0.iter().copied());
        Ok(())
    }
}
impl<G: GdbTransport, const INDEX: usize> Source<TAGGED> for Producer<'_, G, INDEX> {
    fn complete_inputs(&self) -> archive::Result<()> {
        if self.declared_keys.as_ref().is_some_and(|p| !p.is_empty()) {
            return Err(archive::protocol("unconsumed DS keypad replay entries"));
        }
        Ok(())
    }
    fn acquired_replay(&self) -> bool {
        self.acquired_replay
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        self.key_cursor
    }
    fn response_events(
        &mut self,
        open: Fence,
        close: Fence,
        first: archive::ResponsePosition,
        last: archive::ResponsePosition,
    ) -> archive::Result<VecDeque<archive::DispatchSideEvent>> {
        if self.irqs || self.dma {
            return Ok(std::mem::take(&mut self.device_events));
        }
        key_reads::events(&self.bridge.keys.last, open, close, first, last)
    }
    fn profile() -> &'static Profile {
        &PROFILES[INDEX]
    }
    fn selected_profile(&self) -> &'static Profile {
        if self.entry.is_some() {
            &direct_entry::PROFILE
        } else {
            Self::profile()
        }
    }
    fn restore_position(
        &mut self,
        start: &crate::bundle::save_start::SaveStartInput,
        _plan: Option<&crate::bundle::recording_manifest::ControllerPollReplay>,
    ) -> archive::Result<Fence> {
        let crate::bundle::save_start::InstructionBoundary::Nds(a) = &start.declaration.alignment
        else {
            return Err(archive::protocol("missing DS scheduler declaration"));
        };
        let rec = self
            .bridge
            .recording
            .as_ref()
            .ok_or_else(|| archive::protocol("missing DS recording identity"))?;
        if !rec.saved_scheduler
            || Some(a.saved_scheduler.content_sha256.as_str()) != rec.content.sha256.as_deref()
            || rec.host["firmware_manifest_sha256"] != a.saved_scheduler.firmware_manifest_sha256
            || rec.content.bytes != u64::from(a.saved_scheduler.cartridge_bytes)
        {
            return Err(archive::protocol(
                "DS save origin differs from launch identity",
            ));
        }
        let bytes = start.acquire().map_err(archive::protocol)?;
        let (p, keys) = self
            .bridge
            .restore_scheduler(&bytes, &a.saved_scheduler)
            .map_err(archive::protocol)?;
        let planned = self.key_plan("qEmucap,savedStartKeysMore:")?;
        let command = if let Some(ref cmd) = planned {
            cmd.as_str()
        } else if self.keys {
            "qEmucap,savedStartKeys"
        } else {
            "qEmucap,savedStart"
        };
        if Position::parse(&self.packet(command)?, false)?.0 != p {
            return Err(archive::protocol(
                "DS restored scheduler moved before arming",
            ));
        }
        self.acquired_replay = planned.is_some();
        self.position = Some(p);
        self.open = Some(p);
        self.last_tick = p.tick;
        if self.keys {
            self.key_cursor = Some(archive::ResponsePosition {
                count: keys,
                tick: p.global,
                epoch: p.epoch,
            });
        }
        Ok(p.fence(View::Joint))
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        let entry = direct_entry::Entry::parse(&self.packet("qEmucap,entryPosition")?)?;
        if self.entry != Some(entry) {
            return Err(archive::protocol("direct DS entry changed"));
        }
        self.position = Some(entry.position);
        Ok(entry.position.fence(View::Joint))
    }
    fn frame(&mut self) -> archive::Result<u64> {
        let (parked, frame) = self.bridge.native_halt().map_err(archive::protocol)?;
        if !parked {
            return Err(archive::protocol("NDS scheduler left verified halt"));
        }
        Ok(frame)
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let raw = self.packet("qEmucap,tracePosition")?;
        self.position = if raw == "OFF_FENCE" {
            None
        } else {
            let next = Position::parse(&raw, false)?.0;
            if self.open.is_some_and(|open| {
                next.frame != open.frame
                    && (next.epoch != open.epoch
                        || (0..2).any(|cpu| {
                            next.ordinal[cpu] < open.ordinal[cpu] || next.tick[cpu] < open.tick[cpu]
                        }))
            }) {
                return Err(archive::protocol(
                    "NDS parked component coordinates moved backward or changed epoch",
                ));
            }
            Some(next)
        };
        if self.keys && self.position.is_some() {
            let [count, tick, epoch] = self.bridge.key_cursor().map_err(archive::protocol)?;
            self.key_cursor = Some(archive::ResponsePosition { count, tick, epoch });
        }
        if self.irqs || self.dma {
            self.key_cursor = match self.position {
                Some(p) => {
                    let (epoch, count) = if self.dma {
                        self.bridge.dma_cursor(self.dma_lifecycle)?
                    } else {
                        let [epoch, _, count] =
                            self.bridge.irq_cursor().map_err(archive::protocol)?;
                        (epoch, count)
                    };
                    if epoch != p.epoch {
                        return Err(archive::protocol("device and scheduler epochs differ"));
                    }
                    Some(archive::ResponsePosition {
                        count,
                        tick: p.global,
                        epoch,
                    })
                }
                None => None,
            };
        }
        Ok(self.position.map(|p| p.fence(Self::view())))
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let raw = if self.entry.is_some() && open.frame == 0 {
            self.packet("qEmucap,entryStart")?
        } else if self.dma || (self.irqs && self.bridge.irq_frame_archive) {
            let (name, limit) = if self.dma {
                (
                    if self.dma_lifecycle { "dmaIrq" } else { "dma" },
                    self.device_limit.min(65_536),
                )
            } else {
                ("irq", self.device_limit)
            };
            let reply = self.packet(&format!(
                "qEmucap,{name}Start:{},{MAX_ROWS},{limit}",
                open.frame
            ))?;
            let (position, seq) = reply
                .rsplit_once(' ')
                .ok_or_else(|| archive::protocol("invalid joint IRQ arm"))?;
            if seq.parse::<u64>().ok() != self.key_cursor.map(|p| p.count) {
                return Err(archive::protocol("IRQ opening count moved"));
            }
            position.to_owned()
        } else {
            self.packet(&format!(
                "qEmucap,traceStart:{},{},{}",
                open.frame,
                Self::view().mask(),
                MAX_ROWS
            ))?
        };
        let p = Position::parse(&raw, false)?.0;
        if Some(p) != self.position {
            return Err(archive::protocol("NDS opening component fences moved"));
        }
        if self.irqs || self.dma {
            self.device_open = self.key_cursor;
        } else if let Some(cursor) = self.key_cursor {
            self.acquired_replay |= self.bridge.arm_keys(open, cursor)?;
            if let Some(cmd) = self.key_plan("qEmucap,keysPlanMore:")? {
                if self.packet(&cmd)? != "OK" {
                    return Err(archive::protocol("DS declared key plan refused"));
                }
                self.acquired_replay = true;
            }
        }
        self.open = Some(p);
        self.close = None;
        self.consumed = [0; 2];
        self.last_tick = p.tick;
        self.last_global = None;
        Ok(p.fence(Self::view()))
    }
    fn step(&mut self) -> archive::Result<()> {
        let result = self.bridge.owned_frame_step(1).map_err(archive::protocol)?;
        if result["status"] != "completed" {
            return Err(archive::protocol(format!(
                "NDS frame interrupted: {}",
                result["reason"]
            )));
        }
        Ok(())
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let raw = self.packet("qEmucap,traceFinish")?;
        if raw == "TRACE_LOST" {
            return Err(archive::Error::Loss(
                "native interpreter trace was lost".into(),
            ));
        }
        let (close, total) = Position::parse(&raw, true)?;
        let open = self
            .open
            .ok_or_else(|| archive::protocol("NDS trace has no opening fence"))?;
        if Some(close) != self.position
            || (0..2).any(|c| close.ordinal[c] < open.ordinal[c] || close.tick[c] < open.tick[c])
        {
            return Err(archive::protocol("NDS closing component fences moved"));
        }
        if self.irqs || self.dma {
            let start = self
                .device_open
                .ok_or_else(|| archive::protocol("missing device opening cursor"))?;
            let end = self
                .key_cursor
                .ok_or_else(|| archive::protocol("missing device closing cursor"))?;
            self.device_events = if self.dma {
                self.bridge
                    .archive_dma_frame(start, end, self.dma_lifecycle)?
            } else {
                self.bridge.archive_irq_frame(start, end)?
            };
        } else if let Some(cursor) = self.key_cursor {
            self.bridge.finish_keys(cursor)?;
            if let Some(plan) = &mut self.declared_keys {
                for row in &self.bridge.keys.last {
                    let entry = plan
                        .pop_front()
                        .ok_or_else(|| archive::protocol("extra DS keypad read"))?;
                    if row["replayed"] != true
                        || row["selector"] != entry.selector
                        || row["controller_word"] != entry.controller_word
                    {
                        return Err(archive::protocol("DS key read differs from declared plan"));
                    }
                }
                let remaining = plan.len();
                if self.packet("qEmucap,keysRemaining")?.parse::<usize>().ok() != Some(remaining) {
                    return Err(archive::protocol("native DS key plan cursor differs"));
                }
            }
        }
        self.close = Some(close);
        Ok((close.fence(Self::view()), total))
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        let p = self
            .position
            .ok_or_else(|| archive::protocol("missing NDS fence"))?;
        if p.fence(Self::view()) != f {
            return Err(archive::protocol("NDS fence differs from native position"));
        }
        let mut obj = json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing});
        if INDEX == 2 {
            obj["arm9_ordinal"] = json!(p.ordinal[0]);
            obj["arm9_tick"] = json!(p.tick[0]);
            obj["arm7_ordinal"] = json!(p.ordinal[1]);
            obj["arm7_tick"] = json!(p.tick[1]);
        } else {
            obj["global_ordinal"] = json!(p.global);
        }
        if let Some(entry) = self.entry {
            entry.add_fence_fields(&mut obj);
        }
        Ok(obj)
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let open = self
            .open
            .ok_or_else(|| archive::protocol("missing NDS opening position"))?;
        let close = self
            .close
            .ok_or_else(|| archive::protocol("missing NDS closing position"))?;
        if offset != self.consumed.iter().sum::<u64>() {
            return Err(archive::protocol("invalid NDS sequential page offset"));
        }
        let mut bytes = Vec::with_capacity(count as usize * TAGGED);
        for _ in 0..count {
            for cpu in 0..2 {
                if INDEX == 2 || INDEX == cpu {
                    self.fill(cpu, open, close)?
                }
            }
            let cpu = (0..2)
                .filter_map(|cpu| {
                    self.queued[cpu]
                        .front()
                        .map(|row| (coordinates(row).1, cpu))
                })
                .min()
                .map(|(_, cpu)| cpu)
                .ok_or_else(|| archive::protocol("missing NDS dispatch"))?;
            let row = self.queued[cpu].pop_front().unwrap();
            let (local, global, tick) = coordinates(&row);
            if local != open.ordinal[cpu] + self.consumed[cpu]
                || tick < self.last_tick[cpu]
                || tick > close.tick[cpu]
                || global < open.global
                || global >= close.global
                || self.last_global.is_some_and(|last| global <= last)
                || (INDEX == 2 && global != open.global + self.consumed.iter().sum::<u64>())
            {
                return Err(archive::protocol(
                    "NDS dispatch violates native CPU or scheduler coordinates",
                ));
            }
            self.last_tick[cpu] = tick;
            self.last_global = Some(global);
            self.consumed[cpu] += 1;
            bytes.push(cpu as u8);
            bytes.extend_from_slice(&row);
        }
        Ok(bytes)
    }
    fn decode(tagged: &[u8; TAGGED], epoch: u64, expected: u64) -> archive::Result<(u64, Value)> {
        let row: &Row = tagged[1..].try_into().unwrap();
        let (local, global, tick) = coordinates(row);
        let ordinal = if INDEX == 2 { global } else { local };
        if ordinal != expected {
            return Err(archive::protocol("NDS recording ordinal gap"));
        }
        let mut obj = registers(row)?;
        obj["ordinal"] = json!(ordinal);
        obj["epoch"] = json!(epoch);
        if INDEX == 2 {
            obj["cpu_id"] = json!(tagged[0]);
            obj["local_ordinal"] = json!(local);
            obj["cpu_tick"] = json!(tick);
        } else {
            obj["global_ordinal"] = json!(global);
        }
        Ok((if INDEX == 2 { global } else { tick }, obj))
    }
    fn clear(&mut self) -> archive::Result<()> {
        if self.keys && self.packet("qEmucap,keysClear")? != "OK" {
            return Err(archive::protocol("failed to clear NDK1"));
        }
        if self.packet("qEmucap,traceClear")? != "OK" {
            return Err(archive::protocol("could not clear NDS trace"));
        }
        self.queued = [VecDeque::new(), VecDeque::new()];
        Ok(())
    }
    fn set_deadline(&mut self, deadline: Instant) {
        self.bridge.recording_deadline = Some(deadline);
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.bridge.recording_deadline = None;
        let res = self.clear().and_then(|()| self.frame());
        if res.is_err() {
            self.bridge.control_unverified = true
        }
        res
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
