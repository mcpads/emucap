//! Opt-in cxd4 IMEM dispatch intervals sampled while the R4300 is parked.
use super::*;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::recording_capability::RecordingCapability;
use sha2::Sha256;

pub(super) const STEM: &str = "mupen64plus-rsp-cxd4";
#[path = "n64_adapter_rsp_tasks.rs"]
mod tasks;
const WORDS: usize = 178;
const STRIDE: usize = 8 + 4 * WORDS;
const PROFILE: Profile = Profile {
    opcode: "n64_rsp_instruction",
    fence: "n64_rsp_instruction_fence",
    clock: "mupen64plus.cxd4_dispatch_order",
    rows: 4096,
    page: 64,
};
const PACKED: Profile = Profile {
    opcode: "n64_rsp_instruction_block",
    rows: 32_000_000,
    ..PARENT
};
const VI_PACKED: Profile = Profile {
    fence: crate::bundle::n64_rsp_clock::VI_FENCE,
    ..PACKED
};
const LAUNCH: Profile = Profile {
    fence: "n64_rsp_launch_fence",
    ..PROFILE
};
const PARENT: Profile = Profile {
    fence: crate::bundle::n64_rsp_clock::FENCE,
    ..PROFILE
};
#[derive(Clone, Copy)]
pub(super) struct Api {
    tasks: Option<tasks::Api>,
    blocks: Option<Blocks>,

    position: unsafe extern "C" fn(*mut u64, u32) -> c_int,
    start: unsafe extern "C" fn(u32, *mut u64, u32) -> c_int,
    finish: unsafe extern "C" fn(*mut u64, u32) -> c_int,
    read: unsafe extern "C" fn(u32, *mut u32, u32) -> c_int,
    clear: unsafe extern "C" fn(),
}
#[derive(Clone, Copy)]
struct Blocks {
    start: unsafe extern "C" fn(u32, *mut u64, u32) -> c_int,
    part: unsafe extern "C" fn(u32, *mut u8, u32) -> c_int,
}
impl Api {
    fn read_position(self) -> Option<[u64; 5]> {
        let mut fields = [0; 5];
        let available = unsafe { (self.position)(fields.as_mut_ptr(), fields.len() as u32) };
        (available == 1).then_some(fields)
    }

    pub(super) fn frozen_position(self) -> Option<Value> {
        let [epoch, next_ordinal, tasks, gfx_bypassed, audio_bypassed] = self.read_position()?;
        Some(json!({
            "clock_domain": PROFILE.clock,
            "epoch": epoch,
            "next_ordinal": next_ordinal,
            "lle_tasks": tasks,
            "gfx_tasks_bypassed": gfx_bypassed,
            "audio_tasks_bypassed": audio_bypassed,
        }))
    }

    pub(super) unsafe fn load(
        h: *mut c_void,
        core: *mut c_void,
        pinned_tasks: bool,
        pinned_blocks: bool,
    ) -> N64Result<Self> {
        let blocks = if pinned_blocks {
            Some(Blocks {
                start: symbol(h, b"DebugEmucapRspStartBlocks\0")?,
                part: symbol(h, b"DebugEmucapRspBlockPart\0")?,
            })
        } else {
            None
        };
        Ok(Self {
            blocks,
            tasks: if pinned_tasks {
                tasks::Api::load(h, core)
            } else {
                None
            },
            position: symbol(h, b"DebugEmucapRspPosition\0")?,
            start: symbol(h, b"DebugEmucapRspStart\0")?,
            finish: symbol(h, b"DebugEmucapRspFinish\0")?,
            read: symbol(h, b"DebugEmucapRspRead\0")?,
            clear: symbol(h, b"DebugEmucapRspClear\0")?,
        })
    }
}
pub(super) fn plugin(
    root: &Path,
    home: &Path,
    host: &mut Value,
    repeatable: bool,
    trace_on_vi: bool,
) -> N64Result<PathBuf> {
    let dir = root.join("rsp-cxd4");
    let meta: Value = serde_json::from_slice(&std::fs::read(dir.join("emucap-rsp-cxd4.json"))?)
        .map_err(std::io::Error::other)?;
    let lock = include_str!("../adapters/mupen64plus/rsp-cxd4/upstream.lock");
    if repeatable || meta.get("power_on_patch_sha256").is_some() {
        let pin = lock
            .lines()
            .find_map(|line| line.strip_prefix("RSP_POWER_ON_PATCH_SHA256="));
        if pin.is_none() || meta["power_on_patch_sha256"].as_str() != pin {
            return Err(N64Error::BadState(
                "cxd4 repeatable power-on patch is missing or unrecognized".into(),
            ));
        }
    }
    if meta["plugin"] != STEM
        || [
            ("RSP_COMMIT", "commit"),
            ("RSP_ARCHIVE_SHA256", "archive_sha256"),
            ("RSP_PATCH_SHA256", "patch_sha256"),
        ]
        .iter()
        .any(|(k, v)| {
            let val = meta[*v].as_str();
            val.is_none()
                || !lock
                    .lines()
                    .any(|line| line.split_once('=') == Some((*k, val.unwrap_or(""))))
        })
    {
        return Err(N64Error::BadState("unexpected cxd4 plugin revision".into()));
    }
    let src = platform_library(&dir, STEM)?;
    let dest = home.join(
        src.file_name()
            .ok_or_else(|| N64Error::BadState("missing cxd4 library".into()))?,
    );
    crate::path_safety::atomic_copy_file(&src, &dest)?;
    let digest = crate::content_identity::hash_regular_file(&dest, u64::MAX)?.1;
    if meta["binary_sha256"] != digest {
        return Err(N64Error::BadState("cxd4 plugin digest mismatch".into()));
    }
    let components = &mut host["runtime_components"];
    let plugins = components["plugins"]
        .as_object_mut()
        .ok_or_else(|| N64Error::BadState("missing plugin inventory".into()))?;
    plugins.remove("mupen64plus-rsp-hle");
    plugins.insert(STEM.into(), json!(digest));
    components["rsp_lle"] = meta;
    if repeatable {
        components["randomize_pi_si_interrupt"] = json!(false);
    }
    if trace_on_vi {
        components["r4300_trace_boundary"] = json!("vertical_interrupt");
    }
    host["runtime_components_sha256"] = json!(hex::encode(Sha256::digest(
        serde_json::to_vec(components).map_err(std::io::Error::other)?
    )));
    Ok(dest)
}
pub(super) fn capability(cold: bool, api: Api, compact: bool) -> N64Result<RecordingCapability> {
    let profiles = [
        PROFILE,
        LAUNCH,
        PARENT,
        Profile {
            opcode: tasks::ROW,
            fence: tasks::BOUNDARY,
            ..PROFILE
        },
        Profile {
            opcode: recording::BLOCK_PROFILE.opcode,
            ..PARENT
        },
        PACKED,
    ];
    let packed = cold && api.tasks.is_some() && compact && api.blocks.is_some();
    let mut cap = archive::profiles_capability(
        &profiles[..if packed {
            6
        } else if cold && api.tasks.is_some() {
            if compact {
                5
            } else {
                4
            }
        } else if cold {
            3
        } else {
            1
        }],
        if packed { 500_004 } else { 65540 },
        if packed {
            1024 * 1024 * 1024
        } else {
            64 * 1024 * 1024
        },
        120000,
    )
    .map_err(recording::map_archive)?;
    if cold {
        if api.tasks.is_some() && compact {
            // The two native lanes seal at the same park. Their task links carry
            // causal order, while the packed R4300 lane is drained separately.
            cap.event_order = None;
        }
        cap.origins.push(
            crate::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction,
        );
        cap.revision = cap
            .computed_revision()
            .map_err(|e| N64Error::BadState(e.to_string()))?;
        cap.validate(
            &crate::event_contracts::EventContractRegistry::builtin()
                .map_err(|e| N64Error::BadState(e.to_string()))?,
        )
        .map_err(|e| N64Error::BadState(e.to_string()))?;
    }
    Ok(cap)
}
pub(super) fn vi_capability(api: Api) -> N64Result<RecordingCapability> {
    use crate::live::recording_capability::{RecordingCapabilityOrigin, RecordingCapabilityUnit};
    if api.blocks.is_none() || api.tasks.is_none() {
        return Err(N64Error::BadState(
            "joint VI recording needs cxd4 task and block exports".into(),
        ));
    }
    let profiles = [
        VI_PACKED,
        Profile {
            opcode: tasks::ROW,
            fence: crate::bundle::n64_rsp_tasks::VI_BOUNDARY,
            ..PROFILE
        },
        Profile {
            opcode: recording::BLOCK_PROFILE.opcode,
            ..VI_PACKED
        },
    ];
    let mut cap = archive::profiles_capability_at(
        &profiles,
        500_004,
        1024 * 1024 * 1024,
        120000,
        RecordingCapabilityOrigin::NextVerticalInterrupt,
        RecordingCapabilityUnit::VerticalInterrupts,
    )
    .map_err(recording::map_archive)?;
    cap.event_order = None;
    cap.revision = cap
        .computed_revision()
        .map_err(|e| N64Error::BadState(e.to_string()))?;
    cap.validate(
        &crate::event_contracts::EventContractRegistry::builtin()
            .map_err(|e| N64Error::BadState(e.to_string()))?,
    )
    .map_err(|e| N64Error::BadState(e.to_string()))?;
    Ok(cap)
}
pub(super) fn record(host: &mut Mupen64PlusHost, p: &Value) -> N64Result<Value> {
    use crate::bundle::recording_manifest::RecordingOrigin;
    let req: archive::Window =
        serde_json::from_value(p.clone()).map_err(|e| N64Error::BadParams(e.to_string()))?;
    let packed = req.selects(PACKED.opcode);
    let task_boundary = if host.trace_on_vi {
        crate::bundle::n64_rsp_tasks::VI_BOUNDARY
    } else {
        tasks::BOUNDARY
    };
    let parent_fence = if host.trace_on_vi {
        VI_PACKED.fence
    } else {
        PARENT.fence
    };
    if packed
        && !(req.selects(recording::BLOCK_PROFILE.opcode)
            && req.selects(tasks::ROW)
            && req.selects(task_boundary)
            && req.selects(parent_fence))
    {
        return Err(N64Error::BadParams(
            "packed RSP requires simultaneous R4300 blocks and task spans".into(),
        ));
    }
    let profile = match req.origin {
        RecordingOrigin::NextVerticalInterrupt if host.trace_on_vi && packed => &VI_PACKED,
        RecordingOrigin::NextFrameBoundary | RecordingOrigin::LaunchFirstInstruction if packed => {
            &PACKED
        }
        RecordingOrigin::NextFrameBoundary | RecordingOrigin::LaunchFirstInstruction
            if req.selects(parent_fence) =>
        {
            &PARENT
        }
        RecordingOrigin::NextFrameBoundary => &PROFILE,
        RecordingOrigin::LaunchFirstInstruction => &LAUNCH,
        _ => {
            return Err(N64Error::BadParams(
                "unsupported RSP recording origin".into(),
            ))
        }
    };
    req.validate(
        profile,
        host.recording.as_ref().unwrap(),
        host.launch_id.as_deref(),
    )
    .map_err(recording::map_archive)?;
    let frame_tasks = req.selects(tasks::ROW) || req.selects(task_boundary);
    let joint = req.selects(recording::BLOCK_PROFILE.opcode);
    let side = if frame_tasks {
        if profile.fence != parent_fence || !req.selects(tasks::ROW) || !req.selects(task_boundary)
        {
            return Err(N64Error::BadParams(
                "RSP task spans require both task classes and the R4300 fence".into(),
            ));
        }
        if joint {
            &[tasks::ROW, task_boundary, recording::BLOCK_PROFILE.opcode][..]
        } else {
            &[tasks::ROW, task_boundary][..]
        }
    } else {
        &[]
    };
    req.profile_index_with_side_events(std::slice::from_ref(profile), side)
        .map_err(recording::map_archive)?;
    if ![
        profile.opcode,
        profile.fence,
        "frame_boundary",
        "frame_completed",
    ]
    .iter()
    .all(|id| req.selects(id))
    {
        return Err(N64Error::BadParams(
            "select four RSP classes with the fence for the requested origin".into(),
        ));
    }
    let content = &host.recording_identity.as_ref().unwrap().content;
    if (
        req.content_identity.sha1.as_ref(),
        req.content_identity.sha256.as_ref(),
        req.content_identity.bytes,
    ) != (
        content.sha1.as_ref(),
        content.sha256.as_ref(),
        content.bytes,
    ) {
        return Err(N64Error::BadState("RSP cartridge identity differs".into()));
    }
    host.require_frozen("RSP record_window")?;
    host.drain_debug_update()?;
    if !host.debug_events.is_empty() {
        return Err(N64Error::BadState(
            "drain pending R4300 debug events before RSP recording".into(),
        ));
    }
    let progress = host.recording_progress.clone();
    let cancel = host.request_cancellation.clone();
    let api = host.rsp_profile.unwrap();
    if joint {
        host.compact_trace = Some(recording::CompactFrame {
            budget: req.byte_limit().clamp(1, 256 * 1024 * 1024) as u32,
            count: 0,
        });
    }
    let mut source = WindowSource {
        host,
        api,
        profile,
        tasks: frame_tasks,
        block_budget: req.byte_limit().clamp(1, 256 * 1024 * 1024) as u32,
        blocks: None,
        companion: None,
        open_parent: None,
        parent: None,
        pos: [0; 5],
        begin: 0,
    };
    let result = archive::record(&mut source, &req, progress, cancel);
    source.host.compact_trace = None;
    source.host.launch_trace = None;
    let (last, terminal) = result.map_err(recording::map_archive)?;
    source.host.last_recording = Some(last);
    Ok(terminal)
}
struct WindowSource<'a> {
    host: &'a mut Mupen64PlusHost,
    api: Api,
    profile: &'static Profile,
    tasks: bool,
    block_budget: u32,
    blocks: Option<u64>,
    companion: Option<(Fence, Fence, u64)>,
    open_parent: Option<crate::bundle::n64_rsp_clock::Position>,
    parent: Option<crate::bundle::n64_rsp_clock::Position>,
    pos: [u64; 5],
    begin: u64,
}
impl WindowSource<'_> {
    fn coords(&self, frame: u64) -> archive::Result<Fence> {
        if self.pos[0] == 0 || self.pos[3] != 0 || self.pos[4] != 0 {
            return Err(archive::protocol(
                "cxd4 epoch or HLE bypass counters disagree with LLE profile",
            ));
        }
        Ok(Fence {
            frame,
            epoch: self.pos[0],
            ordinal: self.pos[1],
            tick: self.pos[1],
        })
    }
}
impl Source<STRIDE> for WindowSource<'_> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn selected_profile(&self) -> &'static Profile {
        self.profile
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        let entry = self
            .host
            .cold_entry(0)
            .ok_or_else(|| archive::protocol("R4300 IPL3 cold entry has been consumed"))?;
        self.pos = self
            .api
            .read_position()
            .ok_or_else(|| archive::protocol("cxd4 position unavailable"))?;
        if self.pos[1..] != [0, 0, 0, 0] || self.frame()? != 0 {
            return Err(archive::protocol(
                "RSP has already serviced a task or dispatch",
            ));
        }
        if self.profile.fence == PARENT.fence || self.profile.fence == VI_PACKED.fence {
            self.parent = Some(crate::bundle::n64_rsp_clock::Position {
                epoch: entry[1],
                next_ordinal: entry[2],
                count_tick: entry[3],
                dispatch_tick: 0,
                pc: 0xa4000040,
                opcode: entry[4],
                lle_tasks: self.pos[2],
            });
        }
        if self.host.compact_trace.is_some() {
            self.host.launch_trace = Some((entry[4], 0));
        }
        self.coords(0)
    }
    fn frame(&mut self) -> archive::Result<u64> {
        <Mupen64PlusHost as Source<700>>::frame(self.host)
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let Some(f) = <Mupen64PlusHost as Source<700>>::position(self.host)? else {
            return Ok(None);
        };
        self.pos = self
            .api
            .read_position()
            .ok_or_else(|| archive::protocol("cxd4 position unavailable"))?;
        if self.profile.fence == PARENT.fence || self.profile.fence == VI_PACKED.fence {
            let mut last = [0; 8];
            if unsafe { (self.host.api.debug_last_dispatch)(last.as_mut_ptr(), 8) } != 1
                || last[0] != f.epoch
                || last[1].checked_add(1) != Some(f.ordinal)
                || last[2] > f.tick
            {
                return Err(archive::protocol(
                    "R4300 decoder and rendered RSP park disagree",
                ));
            }
            self.parent = Some(crate::bundle::n64_rsp_clock::Position {
                epoch: f.epoch,
                next_ordinal: f.ordinal,
                count_tick: f.tick,
                dispatch_tick: last[2],
                pc: last[3],
                opcode: last[5],
                lle_tasks: self.pos[2],
            });
        }
        self.coords(f.frame).map(Some)
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let packed = self.profile.opcode == PACKED.opcode;
        let limit = if packed {
            self.block_budget
        } else {
            PROFILE.rows as u32
        };
        let arm = if packed {
            self.api
                .blocks
                .ok_or_else(|| archive::protocol("missing RSP block ABI"))?
                .start
        } else if self.tasks {
            self.api
                .tasks
                .ok_or_else(|| archive::protocol("RSP task probe unavailable"))?
                .start
        } else {
            self.api.start
        };
        self.open_parent = self.parent;
        if unsafe { arm(limit, self.pos.as_mut_ptr(), 5) } != 1 {
            return Err(archive::protocol("cxd4 trace arm refused"));
        }
        if self.host.compact_trace.is_some() {
            let parent = self
                .parent
                .ok_or_else(|| archive::protocol("missing R4300 opening park"))?;
            let expected = Fence {
                frame: open.frame,
                epoch: parent.epoch,
                ordinal: parent.next_ordinal,
                tick: parent.count_tick,
            };
            let armed = <Mupen64PlusHost as Source<700>>::start(self.host, expected)?;
            if armed != expected {
                return Err(archive::protocol("R4300 and RSP opening parks differ"));
            }
            self.companion = Some((armed, armed, 0));
        }
        self.begin = self.pos[1];
        self.coords(open.frame)
    }
    fn step(&mut self) -> archive::Result<()> {
        <Mupen64PlusHost as Source<700>>::step(self.host)
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        match unsafe { (self.api.finish)(self.pos.as_mut_ptr(), 5) } {
            1 => {
                let frame = self.frame()?;
                if self.profile.opcode == PACKED.opcode {
                    let n = unsafe { (self.api.blocks.unwrap().part)(0, std::ptr::null_mut(), 0) };
                    self.blocks = Some(
                        u64::try_from(n)
                            .map_err(|_| archive::protocol("RSP block seal missing"))?,
                    );
                }
                if let Some((opening, _, _)) = self.companion {
                    let (end, count) = <Mupen64PlusHost as Source<700>>::finish(self.host)?;
                    let p = self
                        .parent
                        .ok_or_else(|| archive::protocol("missing R4300 closing park"))?;
                    if end.frame != frame
                        || end.epoch != p.epoch
                        || end.tick != p.count_tick
                        || end.ordinal != p.next_ordinal
                        || opening.ordinal.checked_add(count) != Some(end.ordinal)
                    {
                        return Err(archive::protocol("R4300 and RSP closing parks differ"));
                    }
                    self.companion = Some((
                        opening,
                        end,
                        self.host.compact_trace.as_ref().unwrap().count,
                    ));
                }
                Ok((
                    self.coords(frame)?,
                    self.pos[1]
                        .checked_sub(self.begin)
                        .ok_or_else(|| archive::protocol("RSP ordinal regression"))?,
                ))
            }
            -2 => Err(archive::Error::Loss(
                "cxd4 dispatch capacity exceeded".into(),
            )),
            _ => Err(archive::protocol("cxd4 seal unavailable")),
        }
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        let mut payload = json!({"ordinal":f.ordinal,"epoch":f.epoch,"closing":closing,"lle_tasks":self.pos[2],"gfx_bypasses":self.pos[3],"audio_bypasses":self.pos[4]});
        if self.profile.fence == PARENT.fence || self.profile.fence == VI_PACKED.fence {
            let parent = self
                .parent
                .ok_or_else(|| archive::protocol("RSP interval has no R4300 coordinate"))?;
            if parent.lle_tasks != self.pos[2] {
                return Err(archive::protocol(
                    "RSP task counter moved while the R4300 was parked",
                ));
            }
            parent.write(&mut payload);
        }
        Ok(payload)
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(count as usize * STRIDE);
        let mut words = [0; WORDS];
        for i in offset..offset + count {
            if unsafe { (self.api.read)(i as u32, words.as_mut_ptr(), WORDS as u32) } != 1 {
                return Err(archive::protocol("cxd4 row missing"));
            }
            out.extend((self.begin + i).to_le_bytes());
            for word in words {
                out.extend(word.to_le_bytes());
            }
        }
        Ok(out)
    }
    fn decode(row: &[u8; STRIDE], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        let cell = |i: usize| u32::from_le_bytes(row[8 + i * 4..12 + i * 4].try_into().unwrap());
        if u64::from_le_bytes(row[..8].try_into().unwrap()) != ordinal
            || cell(2) > 1
            || !(0x04001000..=0x04001ffc).contains(&cell(0))
            || cell(0) % 4 != 0
        {
            return Err(archive::protocol("invalid RSP IMEM observation"));
        }
        Ok((
            ordinal,
            json!({"ordinal":ordinal,"epoch":epoch,"pc":cell(0),"opcode":cell(1),"delay_slot":cell(2)!=0,"gpr_le":hex::encode(&row[20..148]),"vectors_le":hex::encode(&row[148..660]),"accumulator_le":hex::encode(&row[660..708]),"vco":cell(175),"vcc":cell(176),"vce":cell(177)}),
        ))
    }
    fn companion_blocks(&self) -> Option<archive::CompanionBlocks> {
        self.companion
            .map(|(opening, closing, blocks)| archive::CompanionBlocks {
                profile: &recording::BLOCK_PROFILE,
                opening,
                closing,
                blocks,
            })
    }
    fn block_count(&self) -> Option<u64> {
        self.blocks
    }
    fn read_profile_block(&mut self, profile: &Profile, index: u64) -> archive::Result<Vec<u8>> {
        if profile.opcode == PACKED.opcode {
            let mut data = vec![0; crate::bundle::instruction_block::MAX_BYTES];
            let size = unsafe {
                (self.api.blocks.unwrap().part)(index as u32, data.as_mut_ptr(), data.len() as u32)
            };
            if !(736..=24576).contains(&size) {
                return Err(archive::protocol("RSP block unavailable"));
            }
            data.truncate(size as usize);
            return Ok(data);
        }
        <Mupen64PlusHost as Source<700>>::block(self.host, index)
    }
    fn clear(&mut self) -> archive::Result<()> {
        self.frame()?;
        unsafe { (self.api.clear)() };
        if self.host.compact_trace.is_some() {
            <Mupen64PlusHost as Source<700>>::clear(self.host)?;
        }
        self.companion = None;
        self.blocks = None;
        Ok(())
    }
    fn response_cursor(&self) -> Option<archive::ResponsePosition> {
        self.tasks.then_some(archive::ResponsePosition {
            count: self.pos[2],
            tick: self.pos[1],
            epoch: self.pos[0],
        })
    }
    fn response_events(
        &mut self,
        opening: Fence,
        closing: Fence,
        first: archive::ResponsePosition,
        last: archive::ResponsePosition,
    ) -> archive::Result<std::collections::VecDeque<archive::DispatchSideEvent>> {
        tasks::events(self, opening, closing, first, last)
    }
    fn set_deadline(&mut self, d: Instant) {
        self.host.recording_deadline = Some(d);
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.host.recording_deadline = None;
        if let Err(e) = self.clear() {
            return Err(archive::protocol(
                self.host.stop_generation_with_unresolved_effect(
                    "RSP recording cleanup",
                    &N64Error::BadState(e.to_string()),
                ),
            ));
        }
        self.frame()
    }
}
