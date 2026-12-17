//! Complete ordered SIF FIFO words between adjacent native VSync boundaries.
use super::*;
use crate::launch::pcsx2::Secondary;
use crate::live::dispatch_recording::{self as a, Fence, Profile, Source};

pub(super) const PROFILE: Profile = Profile {
    opcode: "ps2_sif_fifo_word",
    fence: "ps2_sif_fifo_fence",
    clock: "pcsx2.sif_fifo_copy_order",
    page: 128,
    rows: 65536,
};
use crate::bundle::ps2_sif_archive::{CPU, FIFO};
struct Window<'a, T: PineTransport> {
    bridge: &'a mut Pcsx2Bridge<T>,
    open: [u64; 21],
    last: [u64; 21],
    limit: u32,
    joint: bool,
    lanes: Option<[a::CompanionBlocks; 2]>,
}
fn cursor(raw: &[u8]) -> a::Result<[u64; 21]> {
    let values = raw.as_chunks::<8>();
    if values.0.len() != 21 || !values.1.is_empty() {
        return Err(a::protocol("invalid SIF cursor length"));
    }
    Ok(std::array::from_fn(|i| u64::from_le_bytes(values.0[i])))
}
fn fence(w: &[u64; 21]) -> Fence {
    Fence {
        frame: w[0],
        epoch: w[1],
        ordinal: w[2],
        tick: w[2],
    }
}
impl<T: PineTransport> Pcsx2Bridge<T> {
    pub(super) fn sif_window(&mut self, req: &a::Window) -> BridgeResult<Value> {
        let fields = [
            recording::BLOCK_PROFILE.opcode,
            recording::BLOCK_PROFILE.fence,
            recording::IOP.opcode,
            recording::IOP.fence,
        ];
        let joint = fields.iter().any(|id| req.selects(id));
        if joint && (self.host_api < 23 || !fields.iter().all(|id| req.selects(id))) {
            return Err(Pcsx2BridgeError::BadParams(
                "joint SIF requires both complete native CPU lanes".into(),
            ));
        }
        if self.host_api < 22
            || self.secondary != Some(Secondary::Iop)
            || req.origin != crate::bundle::recording_manifest::RecordingOrigin::NextFrameBoundary
            || ![
                PROFILE.opcode,
                PROFILE.fence,
                "frame_boundary",
                "frame_completed",
            ]
            .iter()
            .all(|c| req.selects(c))
            || req
                .profile_index_with_side_events(&[PROFILE], if joint { &fields } else { &[] })
                .is_err()
            || req.poll_replay.is_some()
            || req.content_identity.sha256.as_ref()
                != self
                    .record_identity
                    .as_ref()
                    .map(|i| &i.primary_content_sha256)
        {
            return Err(Pcsx2BridgeError::BadParams(
                "SIF recording requires the managed EE/IOP interpreters and both native fences"
                    .into(),
            ));
        }
        req.validate(
            &PROFILE,
            &self.live_recording_capability()?,
            self.launch_id.as_deref(),
        )
        .map_err(|e| Pcsx2BridgeError::BadParams(e.to_string()))?;
        let progress = self.recording_progress.clone();
        let cancel = self.request_cancellation.clone().unwrap_or_default();
        let mut source = Window {
            bridge: self,
            joint,
            lanes: None,
            open: [0; 21],
            last: [0; 21],
            limit: req.event_limit().min(PROFILE.rows) as u32,
        };
        let result = a::record(&mut source, req, progress, cancel);
        self.io_deadline = None;
        let (last, v) = result.map_err(|e| Pcsx2BridgeError::Emulator(e.to_string()))?;
        self.last_recording = Some(last);
        Ok(v)
    }
}
impl<T: PineTransport> Source<120> for Window<'_, T> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn frame(&mut self) -> a::Result<u64> {
        self.bridge.record_frame().map_err(a::protocol)
    }
    fn position(&mut self) -> a::Result<Option<Fence>> {
        let Some(raw) = self.bridge.record_call(0xc5, &[]).map_err(a::protocol)? else {
            return Ok(None);
        };
        self.last = cursor(&raw)?;
        Ok(Some(fence(&self.last)))
    }
    fn start(&mut self, f: Fence) -> a::Result<Fence> {
        let mut args = [f.frame, f.epoch, f.ordinal]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect::<Vec<_>>();
        args.extend(self.limit.to_le_bytes());
        let raw = self
            .bridge
            .record_call(if self.joint { 0xca } else { 0xc6 }, &args)
            .map_err(a::protocol)?
            .ok_or_else(|| a::protocol("stale SIF/CPU opening cursor"))?;
        self.open = cursor(self.parse_lanes(&raw, false)?)?;
        if self.open != self.last {
            return Err(a::protocol("opening FIFO or CPU anchors changed"));
        }
        Ok(fence(&self.open))
    }
    fn step(&mut self) -> a::Result<()> {
        Source::step(self.bridge)
    }
    fn finish(&mut self) -> a::Result<(Fence, u64)> {
        let raw = self
            .bridge
            .record_call(if self.joint { 0xcb } else { 0xc7 }, &[])
            .map_err(a::protocol)?
            .ok_or_else(|| {
                a::Error::Loss("native SIF window overflowed or lost its VSync fence".into())
            })?;
        let w = cursor(self.parse_lanes(&raw, true)?)?;
        if w != self.last {
            return Err(a::protocol("SIF closing counters moved"));
        }
        Ok((
            fence(&w),
            w[2].checked_sub(self.open[2])
                .ok_or_else(|| a::protocol("reversed SIF order"))?,
        ))
    }
    fn page(&mut self, offset: u64, count: u64) -> a::Result<Vec<u8>> {
        let first = self.open[2]
            .checked_add(offset)
            .ok_or_else(|| a::protocol("SIF page overflow"))?;
        let mut args = [self.open[1], first]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect::<Vec<_>>();
        args.extend((count as u32).to_le_bytes());
        self.bridge
            .record_call(0xc8, &args)
            .map_err(a::protocol)?
            .ok_or_else(|| a::protocol("SIF page outside sealed interval"))
    }
    fn decode(raw: &[u8; 120], epoch: u64, ordinal: u64) -> a::Result<(u64, Value)> {
        let mut p = json!({"epoch":epoch,"ordinal":ordinal});
        for (key, bytes) in [
            "channel",
            "local",
            "role",
            "address",
            "slot",
            "word",
            "source_ticket",
        ]
        .into_iter()
        .chain(CPU)
        .zip(raw.as_chunks::<8>().0)
        {
            p[key] = json!(u64::from_le_bytes(*bytes));
        }
        Ok((ordinal, p))
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> a::Result<Value> {
        let w = if closing { &self.last } else { &self.open };
        if fence(w) != f {
            return Err(a::protocol("SIF fence changed"));
        }
        let mut p = json!({"epoch":f.epoch,"ordinal":f.ordinal,"closing":closing});
        for (key, value) in FIFO.into_iter().chain(CPU).zip(&w[3..]) {
            p[key] = json!(value);
        }
        Ok(p)
    }
    fn fenced_cpu_lanes(&self) -> Option<[a::CompanionBlocks; 2]> {
        self.lanes
    }
    fn read_profile_block(&mut self, p: &Profile, index: u64) -> a::Result<Vec<u8>> {
        let op = if p.opcode == recording::IOP.opcode {
            0xb5
        } else {
            0xa7
        };
        self.bridge
            .record_call(
                op,
                &u32::try_from(index).map_err(a::protocol)?.to_le_bytes(),
            )
            .map_err(a::protocol)?
            .ok_or_else(|| a::protocol("sealed SIF companion block unavailable"))
    }
    fn clear(&mut self) -> a::Result<()> {
        self.bridge
            .record_call(if self.joint { 0xcc } else { 0xc9 }, &[])
            .map_err(a::protocol)?
            .ok_or_else(|| a::protocol("SIF release refused"))?;
        Ok(())
    }
    fn set_deadline(&mut self, t: Instant) {
        self.bridge.io_deadline = Some(t);
    }
    fn cleanup(&mut self) -> a::Result<u64> {
        let t = Instant::now() + owned_frame::STOP_BUDGET;
        self.set_deadline(t);
        let r = (|| {
            self.bridge.verify_owned_pause(t).map_err(a::protocol)?;
            self.clear()?;
            self.frame()
        })();
        if r.is_err() {
            self.bridge.control_unverified = true
        }
        r
    }
}

impl<T: PineTransport> Window<'_, T> {
    fn parse_lanes<'a>(&mut self, raw: &'a [u8], closing: bool) -> a::Result<&'a [u8]> {
        if !self.joint {
            return Ok(raw);
        }
        let (sif, tail) = raw
            .split_at_checked(168)
            .ok_or_else(|| a::protocol("short joint SIF cursor"))?;
        let pack = cursor(sif)?;
        let native = tail.as_chunks::<56>();
        if !native.1.is_empty() || native.0.len() != 2 {
            return Err(a::protocol("invalid joint CPU fence pair"));
        }
        let mut v = Vec::new();
        for (i, packet) in native.0.iter().enumerate() {
            let f = recording::fence(&packet[..32])?;
            let rows = recording::read_word(&packet[32..40])?;
            let loss = recording::read_word(&packet[40..48])?;
            let blocks = recording::read_word(&packet[48..])?;
            if loss != 0 {
                return Err(a::Error::Loss(
                    "joined EE or IOP instruction lane lost rows".into(),
                ));
            }
            if f.frame != pack[0] || f.ordinal != pack[13 + i * 4] {
                return Err(a::protocol(
                    "native processor counter differs from SIF processor anchor",
                ));
            }
            let p = if i == 0 {
                &recording::BLOCK_PROFILE
            } else {
                &recording::IOP
            };
            let opening = if closing {
                self.lanes
                    .as_ref()
                    .ok_or_else(|| a::protocol("missing CPU opening fence"))?[i]
                    .opening
            } else {
                f
            };
            if opening.ordinal.checked_add(rows) != Some(f.ordinal)
                || rows > p.rows
                || blocks > rows
            {
                return Err(a::protocol("CPU opening, closing or block count differs"));
            }
            v.push(a::CompanionBlocks {
                profile: p,
                opening,
                closing: f,
                blocks,
            });
        }
        self.lanes = Some(
            v.try_into()
                .map_err(|_| a::protocol("missing processor lane"))?,
        );
        Ok(sif)
    }
}
