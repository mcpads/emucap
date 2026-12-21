//! V30MZ scheduler SoundDMA byte service and the native transfer hash chain.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use super::recording_manifest::{RecordingOrigin, RecordingRequest, RuntimeIdentity};
use anyhow::{ensure, Context, Result};
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};

pub(super) const ROW: &str = "wswan_sound_dma_transfer";
pub(super) const FENCE: &str = "wswan_sound_dma_transfer_fence";
const CPU: &str = "wswan_cpu_instruction";
const CPU_FENCE: &str = "wswan_instruction_fence";

pub(crate) fn validate_request(
    runtime: &RuntimeIdentity,
    req: &RecordingRequest,
    origin: RecordingOrigin,
) -> Result<()> {
    let has = |id: &str| req.event_classes.iter().any(|c| c.id == id);
    if has(ROW) || has(FENCE) {
        ensure!(
            runtime.system == "wswan"
                && runtime.adapter_id == "mednafen"
                && matches!(
                    origin,
                    RecordingOrigin::ResetRelease | RecordingOrigin::NextFrameBoundary
                )
                && req.event_classes.len() == 6
                && [
                    ROW,
                    FENCE,
                    CPU,
                    CPU_FENCE,
                    "frame_boundary",
                    "frame_completed"
                ]
                .into_iter()
                .all(has)
                && req.event_arming.is_empty()
                && req.event_filters.is_empty()
                && req.warmup_frames == 0
                && req.initial_state.is_none()
                && req.start_on.is_none()
                && req.stop_on.is_none()
                && req.input_movie.is_none()
                && req.poll_replay.is_none()
                && req.save_start.is_none(),
            "WonderSwan sound DMA requires a complete unfiltered V30MZ cartridge interval"
        );
    }
    Ok(())
}

fn hex_digest<S: Serializer>(
    digest: &[u8; 32],
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&hex::encode(digest))
}

#[derive(Clone, Copy, Debug, Serialize, Eq, PartialEq)]
pub struct Point {
    pub ordinal: u64,
    #[serde(serialize_with = "hex_digest")]
    pub native_sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug, Serialize, Eq, PartialEq)]
pub struct Interval {
    pub start: Point,
    pub end: Point,
}

#[derive(Default)]
pub(super) struct Observed {
    start: Option<Point>,
    current: Option<Point>,
    closing: Option<(u64, u64, u64)>,
    cpu_open_tick: Option<u64>,
    closed: bool,
}

fn validate_row(row: &[u8; 59]) -> Result<()> {
    let word = |i: usize| u32::from_le_bytes(row[i..i + 4].try_into().unwrap());
    let ctl = row[48];
    let source = word(24);
    let remaining = word(28);
    let mut next = source.wrapping_add(if ctl & 64 == 0 { 1 } else { u32::MAX }) & 0xfffff;
    let mut length = remaining.wrapping_sub(1) & 0xfffff;
    let mut control = ctl;
    if length == 0 {
        if ctl & 8 == 0 {
            control &= !128;
        } else {
            next = word(40);
            length = word(44);
        }
    }
    ensure!(
        [24, 28, 32, 36, 40, 44]
            .into_iter()
            .all(|i| word(i) <= 0xfffff)
            && ctl & 0xa0 == 0x80
            && (next, length, control) == (word(32), word(36), row[49])
            && row[50] == [5, 3, 1, 0][usize::from(ctl & 3)]
            && row[52] == if ctl & 16 == 0 { 0x89 } else { 0x95 }
            && row[51] == row[53]
            && row[54] <= 1
            && (row[54] != 0 || row[55..59] == [0; 4]),
        "invalid SoundDMA serviced byte, output or transfer/reload state"
    );
    Ok(())
}

impl Observed {
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        next: u64,
        epoch: Option<u64>,
        origin: RecordingOrigin,
        guest: Option<&mut Sha256>,
    ) -> Result<()> {
        let tick = e.clock.tick;
        match e.class.as_str() {
            CPU_FENCE if e.payload["closing"] == false => self.cpu_open_tick = Some(tick),
            CPU_FENCE => {
                ensure!(
                    self.closing == Some((next, tick, e.sequence)),
                    "SoundDMA closing fence differs from V30MZ"
                );
                self.closed = true;
            }
            CPU => ensure!(
                self.start.is_some() && self.closing.is_none(),
                "V30MZ dispatch outside SoundDMA window"
            ),
            ROW | FENCE => {
                ensure!(
                    epoch == Some(number(e, "epoch")?) && self.closing.is_none(),
                    "SoundDMA epoch or fence mismatch"
                );
                if e.class == FENCE {
                    ensure!(
                        number(e, "next_cpu_ordinal")? == next,
                        "SoundDMA CPU fence count differs"
                    );
                    let mut digest = [0; 32];
                    hex::decode_to_slice(
                        e.payload["native_sha256"]
                            .as_str()
                            .context("missing DMA chain")?,
                        &mut digest,
                    )?;
                    let point = Point {
                        ordinal: number(e, "ordinal")?,
                        native_sha256: digest,
                    };
                    ensure!(
                        point.ordinal != 0 || digest == [0; 32],
                        "invalid empty SoundDMA chain"
                    );
                    if e.payload["closing"]
                        .as_bool()
                        .context("missing native closing flag")?
                    {
                        ensure!(
                            self.current == Some(point),
                            "SoundDMA count or native digest differs"
                        );
                        self.closing = Some((
                            next,
                            tick,
                            e.sequence
                                .checked_add(1)
                                .context("SoundDMA sequence overflow")?,
                        ));
                    } else {
                        ensure!(
                            self.start.is_none()
                                && e.sequence == 2
                                && self.cpu_open_tick == Some(tick)
                                && (origin != RecordingOrigin::ResetRelease || point.ordinal == 0),
                            "invalid SoundDMA opening fence"
                        );
                        self.start = Some(point);
                        self.current = Some(point);
                    }
                } else {
                    let point = self
                        .current
                        .as_mut()
                        .context("SoundDMA row before opening")?;
                    let mut row = [0; 59];
                    hex::decode_to_slice(
                        e.payload["row_le"].as_str().context("missing DMA row")?,
                        &mut row,
                    )?;
                    let u64_at = |i: usize| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
                    ensure!(
                        (u64_at(0), u64_at(8), u64_at(16)) == (point.ordinal, tick, next),
                        "SoundDMA ordinal, clock or CPU association differs"
                    );
                    validate_row(&row)?;
                    let mut h = Sha256::new();
                    h.update(point.native_sha256);
                    h.update(row);
                    point.native_sha256 = h.finalize().into();
                    point.ordinal = point
                        .ordinal
                        .checked_add(1)
                        .context("SoundDMA ordinal overflow")?;
                    if let Some(h) = guest {
                        h.update(b"wswan_sound_dma_transfer\0");
                        h.update(row);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn result(&self) -> Result<Interval> {
        ensure!(self.closed, "missing SoundDMA closing fences");
        Ok(Interval {
            start: self.start.context("missing SoundDMA opening")?,
            end: self.current.context("missing SoundDMA count")?,
        })
    }
}
