//! Place the actual SH-2 decoder word and retain up to two following native dispatches.
use super::super::{event::EventEnvelope, instruction_trace::number};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use typed_isa_core::{
    AccessKind, AccessOccurrence, ControlAction, ControlTarget, DelaySlotExecution, StaticSemantics,
};

#[derive(Serialize)]
struct Point {
    ordinal: u64,
    tick: u64,
    pc: u32,
    opcode: u16,
    delay_slot: bool,
}

impl Point {
    fn new(e: &EventEnvelope, ordinal: u64, pc: u32, opcode: u16) -> Result<Self> {
        Ok(Self {
            ordinal,
            tick: e.clock.tick,
            pc,
            opcode,
            delay_slot: e.payload["delay_slot"]
                .as_bool()
                .context("missing SH-2 delay-slot marker")?,
        })
    }
}

#[derive(Serialize)]
struct Access {
    location: String,
    kind: &'static str,
    conditional: bool,
}

#[derive(Serialize)]
pub(super) struct Selection {
    profile: &'static str,
    epoch: u64,
    selected: Point,
    sr: u32,
    pr: u32,
    bytes_be: [u8; 2],
    compared_file_offset: Option<u64>,
    media_relation: &'static str,
    instruction: String,
    form: String,
    control_action: &'static str,
    direct_target_pc: Option<u32>,
    indirect_target: Option<String>,
    fallthrough_pc: Option<u32>,
    return_site_pc: Option<u32>,
    delay_slot_pc: Option<u32>,
    delay_slot_execution: Option<&'static str>,
    static_accesses: Vec<Access>,
    following: Vec<Point>,
}

impl Selection {
    pub(super) fn new(
        e: &EventEnvelope,
        pc: u32,
        opcode: u16,
        expected: Option<(u64, u16)>,
    ) -> Result<Self> {
        let selected = Point::new(e, number(e, "ordinal")?, pc, opcode)?;
        ensure!(
            !selected.delay_slot,
            "SH-2 delay-slot control depends on the owning branch; select its native ordinal"
        );
        let i = sh2::decode_word(opcode).context("selected decoder word outside SH-2 profile")?;
        ensure!(
            sh2::encode_word(&i)? == opcode,
            "SH-2 typed encoding differs from native word"
        );
        let semantics = sh2::Sh2::semantics(&i, &pc)?;
        let flow = semantics.control_flow;
        let (action, target, ret) = match flow.action {
            ControlAction::Continue => ("continue", None, None),
            ControlAction::Transfer { target } => ("transfer", Some(target), None),
            ControlAction::LinkedTransfer {
                target,
                return_site,
            } => ("linked_transfer", Some(target), Some(return_site)),
            ControlAction::Return { target } => {
                ("return", Some(ControlTarget::Indirect(target)), None)
            }
            ControlAction::ExceptionReturn { target } => (
                "exception_return",
                Some(ControlTarget::Indirect(target)),
                None,
            ),
            ControlAction::Boundary(_) => ("boundary", None, None),
        };
        let (direct, indirect) = match target {
            Some(ControlTarget::Direct(p)) => (Some(p), None),
            Some(ControlTarget::Indirect(k)) => (None, Some(format!("{k:?}"))),
            None => (None, None),
        };
        let (slot, rule) = flow
            .delay_slot
            .map(|s| {
                (
                    Some(s.point),
                    Some(match s.execution {
                        DelaySlotExecution::Always => "always",
                        DelaySlotExecution::WhenTransferOccurs => "when_transfer_occurs",
                        DelaySlotExecution::WhenFallthroughOccurs => "when_fallthrough_occurs",
                    }),
                )
            })
            .unwrap_or_default();
        let accesses = semantics
            .location_accesses
            .into_iter()
            .map(|a| Access {
                location: format!("{:?}", a.location),
                kind: match a.kind {
                    AccessKind::Read => "read",
                    AccessKind::Write => "write",
                },
                conditional: a.occurrence == AccessOccurrence::Conditional,
            })
            .collect();
        Ok(Self {
            profile: sh2::PROFILE_ID,
            epoch: number(e, "epoch")?,
            selected,
            sr: number(e, "sr")?.try_into()?,
            pr: number(e, "pr")?.try_into()?,
            bytes_be: opcode.to_be_bytes(),
            compared_file_offset: expected.map(|v| v.0),
            media_relation: match expected {
                Some((_, w)) if w == opcode => "matches_ip",
                Some(_) => "differs_from_ip",
                None => "outside_ip",
            },
            instruction: i.to_string(),
            form: format!("{:?}", i.form()),
            control_action: action,
            direct_target_pc: direct,
            indirect_target: indirect,
            fallthrough_pc: flow.fallthrough,
            return_site_pc: ret,
            delay_slot_pc: slot,
            delay_slot_execution: rule,
            static_accesses: accesses,
            following: Vec::new(),
        })
    }
    pub(super) fn observe(
        &mut self,
        e: &EventEnvelope,
        ordinal: u64,
        pc: u32,
        opcode: u16,
    ) -> Result<()> {
        if self.following.len() < 2 {
            ensure!(
                self.selected
                    .ordinal
                    .checked_add(self.following.len() as u64 + 1)
                    == Some(ordinal)
                    && number(e, "epoch")? == self.epoch,
                "discontinuous SH-2 successor"
            );
            self.following.push(Point::new(e, ordinal, pc, opcode)?);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "saturn_ip_decode_tests.rs"]
mod tests;
