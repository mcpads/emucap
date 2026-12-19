use super::event::EventEnvelope;
use super::instruction_receipt::number;
use super::recording_manifest::{RecordingManifest, RecordingOrigin};
use anyhow::{ensure, Context, Result};

// Accept archived fixed-clock captures after a rebuild of the shared transport.
// Other recording hosts (including the first DMA profile) lack the fixed clock.
pub(crate) fn fixed_clock_build(pin: &str) -> bool {
    include_str!("../../adapters/flycast/upstream.lock")
        .lines()
        .filter_map(|line| line.split_once('='))
        .any(|(key, value)| {
            matches!(
                key,
                "FLYCAST_RECORDING_PATCHSET_SHA256"
                    | "FLYCAST_RECORDING_BLOCKING_SEND_PATCHSET_SHA256"
                    | "FLYCAST_RECORDING_AICA_FIXED_PATCHSET_SHA256"
            ) && value == pin
        })
}

pub(crate) const ROW: &str = "dreamcast_aica_arm7_instruction";
pub(crate) const FENCE: &str = "dreamcast_aica_arm7_instruction_fence";
pub(crate) const UPLOAD: &str = "dreamcast_aica_sh4_upload";
pub(crate) const UPLOAD_FENCE: &str = "dreamcast_aica_upload_fence";
pub(crate) const CLOCK: &str = "flycast.aica_arm7_interpreter";

pub(super) fn validate_profile(m: &RecordingManifest) -> Result<&'static str> {
    let joint = m.request.event_classes.iter().any(|c| c.id == UPLOAD);
    let dma = m
        .request
        .event_classes
        .iter()
        .any(|c| c.id == super::dc_aica_dma::ROW);
    let fence = if dma {
        super::dc_aica_dma::FENCE
    } else if joint {
        UPLOAD_FENCE
    } else {
        FENCE
    };
    let fixed = fixed_clock_build(&m.runtime.emulator_patchset_sha256);
    ensure!(
        m.runtime.adapter_id == "flycast-native"
            && (fixed
                || m.runtime.emulator_patchset_sha256 == super::dc_aica_dma::PIN
                || (!dma
                    && m.runtime.emulator_patchset_sha256
                        == "a520a26e7dcd4bcc8e358d3abd5fae832c4d3c0224a37b297648ed2e247ff9da"))
            && m.runtime
                .execution_profile
                .as_ref()
                .is_none_or(|p| fixed && p == &crate::launch::flycast::aica_repeatable_profile())
            && (!dma || joint)
            && m.runtime.firmware_manifest_sha256.is_some()
            && m.scope.origin == RecordingOrigin::NextFrameBoundary
            && m.request.event_classes.len()
                == if dma {
                    6
                } else if joint {
                    5
                } else {
                    4
                }
            && [ROW, fence, "frame_boundary", "frame_completed"]
                .iter()
                .all(|id| m.request.event_classes.iter().any(|c| c.id == *id))
            && m.request.poll_replay.is_none()
            && m.request.event_filters.is_empty(),
        "unexpected AICA interpreter producer or scope"
    );
    Ok(fence)
}

fn condition(code: u32, psr: u32) -> bool {
    let n = psr >> 31 != 0;
    let z = psr & (1 << 30) != 0;
    let c = psr & (1 << 29) != 0;
    let v = psr & (1 << 28) != 0;
    let positive = match code >> 1 {
        0 => z,
        1 => c,
        2 => n,
        3 => v,
        4 => c && !z,
        5 => n == v,
        6 => !z && n == v,
        7 => true,
        _ => false,
    };
    positive ^ (code & 1 != 0)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UploadProof {
    pub opening_count: u64,
    pub closing_count: u64,
    pub first_fetch_equal: u64,
    pub first_fetch_different: u64,
}
#[derive(Default)]
pub(super) struct Observed {
    pub dma: super::dc_aica_dma::Observed,
    last: Option<(u64, bool, u64)>,
    opening: Option<u64>,
    pub(super) upload_span: Option<(u64, u64)>,
    upload_tick: Option<u64>,
    sh4: Option<(u64, u64)>,
    pub(super) pending: std::collections::BTreeMap<u32, u32>,
    equal: u64,
    different: u64,
}

impl Observed {
    pub(super) fn proof(&self) -> Option<UploadProof> {
        self.upload_span
            .map(|(opening_count, closing_count)| UploadProof {
                opening_count,
                closing_count,
                first_fetch_equal: self.equal,
                first_fetch_different: self.different,
            })
    }
    pub(super) fn upload(
        &mut self,
        e: &EventEnvelope,
        ordinal: u64,
        epoch: Option<u64>,
    ) -> Result<()> {
        let (_, next) = self
            .upload_span
            .as_mut()
            .context("missing SH4 upload opening fence")?;
        let index = number(e, "index")?;
        let arm = number(e, "next_arm_ordinal")?;
        let address = number(e, "address")?;
        let source = (number(e, "sh4_ordinal")?, number(e, "sh4_tick")?);
        ensure!(
            e.clock.domain == CLOCK
                && Some(number(e, "epoch")?) == epoch
                && arm == ordinal
                && index == *next,
            "SH4 upload index, epoch or ARM7 frontier differs"
        );
        ensure!(
            address & 0xffe00003 == 0xa0800000
                && number(e, "offset")? == address & 0x1fffff
                && number(e, "sh4_opcode")? & 0xf00f == 0x2002
                && number(e, "sh4_pc")? & 1 == 0
                && number(e, "data")? == number(e, "stored")?,
            "SH4 direct MOV.L transfer differs from wave RAM"
        );
        ensure!(
            self.sh4
                .is_none_or(|previous| previous.0 < source.0 && previous.1 <= source.1)
                && self.upload_tick.is_none_or(|t| t == e.clock.tick),
            "SH4 upload clock or dispatch regressed"
        );
        *next = index.checked_add(1).context("SH4 upload count overflow")?;
        self.pending
            .insert(number(e, "offset")? as u32, number(e, "stored")? as u32);
        self.dma.store((address & 0x1fffff) as u32);
        self.sh4 = Some(source);
        self.upload_tick = Some(e.clock.tick);
        Ok(())
    }
    pub(super) fn dma_row(
        &mut self,
        e: &EventEnvelope,
        arm: u64,
        epoch: Option<u64>,
    ) -> Result<()> {
        ensure!(
            e.clock.domain == CLOCK
                && number(e, "next_arm_ordinal")? == arm
                && Some(number(e, "epoch")?) == epoch
                && self.upload_tick.is_none_or(|t| t == e.clock.tick),
            "G2 DMA ARM frontier differs"
        );
        self.upload_tick = Some(e.clock.tick);
        self.dma.row(e, &mut self.pending)
    }
    pub(super) fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        let tick = e.clock.tick;
        ensure!(
            self.upload_tick.take().is_none_or(|t| t == tick),
            "ARM7 fetch or fence differs from SH4 upload frontier"
        );
        if e.class == super::dc_aica_dma::FENCE {
            self.dma.fence(e)?;
        }
        if e.class == UPLOAD_FENCE || e.class == super::dc_aica_dma::FENCE {
            let count = number(e, "uploads")?;
            if e.payload["closing"] == true {
                ensure!(
                    self.upload_span.is_some_and(|(_, next)| next == count),
                    "SH4 upload closing count differs"
                );
            } else {
                self.upload_span = Some((count, count));
            }
        }
        ensure!(
            e.clock.domain == CLOCK && number(e, "epoch")? > 0,
            "invalid AICA work clock"
        );
        if let Some((previous, executed, _)) = self.last {
            let delta = tick
                .checked_sub(previous)
                .context("AICA work clock regressed")?;
            ensure!(
                delta >= 6 && (executed || delta == 6),
                "invalid charged ARM7 work interval"
            );
        } else if let Some(opening) = self.opening {
            ensure!(tick == opening, "AICA charged work without an opcode");
        }
        if e.class == FENCE || e.class == UPLOAD_FENCE || e.class == super::dc_aica_dma::FENCE {
            if e.payload["closing"] == false {
                self.opening = Some(tick);
            }
            return Ok(());
        }
        let pc = number(e, "pc")? as u32;
        let op = number(e, "opcode")? as u32;
        self.dma.fetch(pc & 0x1fffff, op);
        if let Some(stored) = self.pending.remove(&(pc & 0x1fffff)) {
            if stored == op {
                self.equal += 1;
            } else {
                self.different += 1;
            }
        }
        let psr = number(e, "cpsr")? as u32;
        let bank = e.payload["gpr_le"]
            .as_str()
            .context("missing ARM registers")?;
        let pc_bytes = bank.get(120..128).context("missing R15")?;
        ensure!(
            pc_bytes == hex::encode(pc.wrapping_add(8).to_le_bytes()),
            "AICA pipeline PC differs from fetched PC"
        );
        let passed = condition(op >> 28, psr);
        let valid = !matches!(psr & 31, 16 | 31);
        ensure!(
            e.payload["condition_passed"] == passed
                && e.payload["spsr_valid"] == valid
                && (valid || number(e, "spsr")? == 0),
            "AICA condition or status bank differs from decoded state"
        );
        let reset = number(e, "reset_count")?;
        ensure!(
            self.last.is_none_or(|(_, _, r)| r <= reset),
            "AICA reset count regressed"
        );
        self.last = Some((tick, passed, reset));
        Ok(())
    }
}
