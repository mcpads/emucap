//! Place a lane-specific Retro ISA instruction at a verified joint dispatch.
use super::{Candidate, Image, CPU};
use crate::bundle::{event::EventEnvelope, instruction_trace::number};
use anyhow::{ensure, Context, Result};
use arm7tdmi::{AnalysisPoint, Boundary, IndirectTarget, Location, ProcessorMode, Reference};
use serde::Serialize;
use std::fmt::Debug;
use typed_isa_core::{ControlAction, ControlBoundary, ControlTarget, StaticSemantics};

#[derive(Clone, Copy, Serialize)]
struct Row {
    cpu_id: usize,
    global_ordinal: u64,
    local_ordinal: u64,
    cpu_tick: u64,
    pc: u32,
    opcode: u32,
    width: u8,
    cpsr: u32,
    r14: u32,
    r15: u32,
}
impl Row {
    fn read(e: &EventEnvelope) -> Result<Self> {
        let row = Self {
            cpu_id: number(e, "cpu_id")?.try_into()?,
            global_ordinal: number(e, "ordinal")?,
            local_ordinal: number(e, "local_ordinal")?,
            cpu_tick: number(e, "cpu_tick")?,
            pc: number(e, "pc")?.try_into()?,
            opcode: number(e, "opcode")?.try_into()?,
            width: number(e, "width")?.try_into()?,
            cpsr: number(e, "cpsr")?.try_into()?,
            r14: number(e, "r14")?.try_into()?,
            r15: number(e, "r15")?.try_into()?,
        };
        let thumb = row.cpsr & 32 != 0;
        ensure!(
            row.cpu_id < 2
                && row.cpsr & (1 << 24) == 0
                && row.width == if thumb { 2 } else { 4 }
                && row.pc.is_multiple_of(u32::from(row.width))
                && row.r15 == row.pc.wrapping_add(2 * u32::from(row.width))
                && (!thumb || row.opcode <= 0xffff),
            "NDS CPU, CPSR, width, PC or pipeline R15 disagrees"
        );
        Ok(row)
    }
    fn prefix(self) -> bool {
        self.width == 2 && self.opcode >> 11 == 0b11110
    }
}
#[derive(Default)]
pub(super) struct Selection {
    first: Option<Row>,
    suffix: Option<Row>,
    following: Option<Row>,
}
impl Selection {
    pub(super) fn observe(&mut self, e: &EventEnvelope, wanted: u64, address: u32) -> Result<()> {
        if number(e, "ordinal")? == wanted {
            let row = Row::read(e)?;
            ensure!(
                row.pc == address,
                "selected NDS ordinal is at a different address"
            );
            self.first = Some(row);
        } else if let Some(first) = self.first {
            if self.following.is_some() || number(e, "cpu_id")? != first.cpu_id as u64 {
                return Ok(());
            }
            let row = Row::read(e)?;
            let previous = self.suffix.unwrap_or(first);
            ensure!(
                previous.local_ordinal.checked_add(1) == Some(row.local_ordinal)
                    && row.cpu_tick >= previous.cpu_tick,
                "discontinuous NDS CPU-local successor"
            );
            if first.prefix() && self.suffix.is_none() {
                let high = ((first.opcode << 21) as i32 >> 9) as u32;
                ensure!(
                    row.pc == first.pc.wrapping_add(2)
                        && row.width == 2
                        && row.cpsr == first.cpsr
                        && row.r14 == first.pc.wrapping_add(4).wrapping_add(high),
                    "NDS Thumb call suffix lacks the same-lane next PC, mode or intermediate LR"
                );
                self.suffix = Some(row);
            } else {
                self.following = Some(row);
            }
        }
        Ok(())
    }

    pub(super) fn finish(self, image: &Image) -> Result<Decoded> {
        let row = self
            .first
            .context("NDS typed ordinal outside the sealed interval")?;
        let mut bytes = row.opcode.to_le_bytes()[..row.width as usize].to_vec();
        if row.prefix() {
            let second = self
                .suffix
                .context("NDS Thumb call suffix outside the sealed interval")?;
            bytes.extend_from_slice(&(second.opcode as u16).to_le_bytes());
        }
        let mode = match row.cpsr & 31 {
            0x10 => ProcessorMode::User,
            0x11 => ProcessorMode::Fiq,
            0x12 => ProcessorMode::Irq,
            0x13 => ProcessorMode::Supervisor,
            0x17 => ProcessorMode::Abort,
            0x1b => ProcessorMode::Undefined,
            0x1f => ProcessorMode::System,
            _ => anyhow::bail!("unsupported NDS CPSR processor mode"),
        };
        let (profile, meaning) = match (row.cpu_id, row.width) {
            (0, 4) => placed::<arm946e_s::Arm946EsArm>(&bytes, AnalysisPoint::arm(row.pc, mode))?,
            (0, 2) => {
                placed::<arm946e_s::Arm946EsThumb>(&bytes, AnalysisPoint::thumb(row.pc, mode))?
            }
            (1, 4) => placed::<arm7tdmi::Arm7TdmiArm>(&bytes, AnalysisPoint::arm(row.pc, mode))?,
            (1, 2) => {
                placed::<arm7tdmi::Arm7TdmiThumb>(&bytes, AnalysisPoint::thumb(row.pc, mode))?
            }
            _ => anyhow::bail!("unknown NDS processor or width"),
        };
        let size = bytes.len() as u8;
        let nominal = image.group(row.cpu_id, row.pc, size).header_candidates;
        Ok(Decoded {
            cpu: CPU[row.cpu_id],
            profile,
            first: row,
            suffix: self.suffix,
            next_cpu_dispatch: self.following,
            bytes_le: hex::encode(bytes),
            nominal_header_candidates: nominal,
            meaning,
        })
    }
}
#[derive(Serialize)]
pub(super) struct Decoded {
    cpu: &'static str,
    profile: &'static str,
    first: Row,
    suffix: Option<Row>,
    next_cpu_dispatch: Option<Row>,
    bytes_le: String,
    nominal_header_candidates: Vec<Candidate>,
    meaning: Meaning,
}
#[derive(Serialize)]
struct Meaning {
    instruction: String,
    action: &'static str,
    direct_target: Option<Point>,
    indirect_target: Option<String>,
    fallthrough: Option<Point>,
    return_site: Option<Point>,
    resume: Option<Point>,
}
#[derive(Serialize)]
struct Point {
    pc: u32,
    state: String,
    mode: String,
}
impl From<AnalysisPoint> for Point {
    fn from(p: AnalysisPoint) -> Self {
        Self {
            pc: p.location,
            state: format!("{:?}", p.state),
            mode: format!("{:?}", p.mode),
        }
    }
}
fn placed<P>(bytes: &[u8], point: AnalysisPoint) -> Result<(&'static str, Meaning)>
where
    P: StaticSemantics<
        CodeLocation = u32,
        AnalysisPoint = AnalysisPoint,
        Boundary = Boundary,
        IndirectTarget = IndirectTarget,
        Location = Location,
        Reference = Reference,
    >,
    P::Instruction: Debug,
    P::DecodeError: Debug,
    P::EncodeError: Debug,
    P::SemanticError: Debug,
{
    let decoded = P::decode_one(bytes, &point.location)
        .map_err(|e| anyhow::anyhow!("unsupported {} instruction: {e:?}", P::PROFILE_ID))?;
    let i = decoded.instruction();
    let encoded = P::encode_one(i, &point.location)
        .map_err(|e| anyhow::anyhow!("NDS encode failed: {e:?}"))?;
    ensure!(
        decoded.source().as_slice() == bytes && encoded.as_slice() == bytes,
        "NDS instruction does not round trip"
    );
    let flow = P::semantics(i, &point)
        .map_err(|e| anyhow::anyhow!("unsupported NDS semantics: {e:?}"))?
        .control_flow;
    let (action, target, link, resume) = match flow.action {
        ControlAction::Continue => ("continue", None, None, None),
        ControlAction::Transfer { target } => ("transfer", Some(target), None, None),
        ControlAction::LinkedTransfer {
            target,
            return_site,
        } => ("linked_transfer", Some(target), Some(return_site), None),
        ControlAction::Return { target } => {
            ("return", Some(ControlTarget::Indirect(target)), None, None)
        }
        ControlAction::ExceptionReturn { target } => (
            "exception_return",
            Some(ControlTarget::Indirect(target)),
            None,
            None,
        ),
        ControlAction::Boundary(ControlBoundary::Trap { target, resume, .. }) => {
            ("trap", target, None, resume)
        }
        ControlAction::Boundary(ControlBoundary::Wait { resume, .. }) => {
            ("wait", None, None, Some(resume))
        }
        ControlAction::Boundary(_) => anyhow::bail!("unsupported NDS control boundary"),
    };
    let (direct_target, indirect_target) = match target {
        Some(ControlTarget::Direct(p)) => (Some(p.into()), None),
        Some(ControlTarget::Indirect(t)) => (None, Some(format!("{t:?}"))),
        None => (None, None),
    };
    Ok((
        P::PROFILE_ID,
        Meaning {
            instruction: format!("{i:?}"),
            action,
            direct_target,
            indirect_target,
            fallthrough: flow.fallthrough.map(Into::into),
            return_site: link.map(Into::into),
            resume: resume.map(Into::into),
        },
    ))
}

#[cfg(test)]
#[path = "nds_typed_dispatch_tests.rs"]
mod tests;
