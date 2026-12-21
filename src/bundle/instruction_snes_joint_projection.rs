//! Project the two instruction lanes only after their enclosing native mailbox stream is validated.
use super::*;
use crate::bundle::{publish::VerifiedPublishedRecording, snes_joint_bus};
use serde_json::json;

pub(super) const PROFILE: InstructionProfile = InstructionProfile {
    cpu: "65816+spc700",
    class: snes_joint_bus::BLOCK,
    fence: Some(snes_joint_bus::FENCE),
};

pub(super) fn read(
    verified: &VerifiedPublishedRecording,
    mut guest_stream: Option<&mut Sha256>,
    mut observe: impl FnMut(&EventEnvelope) -> Result<()>,
) -> Result<(Vec<TraceChunk>, DispatchInterval)> {
    let mut writer = ChunkWriter::new();
    let report = snes_joint_bus::read(verified, &verified.manifest_sha256, |block, r| {
        // Independent-launch comparisons include port events, even when neither endpoint is on that lane.
        if let Some(hash) = guest_stream.as_deref_mut() {
            hash.update(&r[16..]);
        }
        let kind = r[46];
        if kind > 1 {
            return Ok(());
        }
        let wide = |i: usize| u64::from_le_bytes(r[i..i + 8].try_into().unwrap());
        let reg = |i: usize| u16::from_le_bytes(r[i..i + 2].try_into().unwrap());
        let order = wide(0);
        let master = wide(16);
        let cycle = wide(24);
        let pc = u32::from_le_bytes(r[32..36].try_into()?);
        writer.push_parts(block, order, pc.into(), r, &[]);
        let mut payload = json!({"pc":pc,"opcode":r[47],"cpu_id":kind,"local_ordinal":wide(8),"bus_ordinal":order,"master_clock":master,
            "cpu_tick":if kind==0 {master} else {cycle},"a":reg(36),"x":reg(38),"y":reg(40),"sp":reg(42)});
        if kind == 0 {
            payload["cpu_cycle"] = cycle.into();
            payload["d"] = reg(44).into();
            payload["dbr"] = r[48].into();
            payload["k"] = (pc >> 16).into();
            payload["ps"] = r[49].into();
            payload["emulation"] = (r[50] != 0).into();
        } else {
            payload["psw"] = r[49].into();
        }
        // Block event_sequence is shared by every projected instruction in that block.
        let row = EventEnvelope {
            sequence: block.sequence,
            frame: block.frame,
            class: block.class.clone(),
            contract_sha256: block.contract_sha256.clone(),
            clock: super::super::event::ClockPoint {
                domain: block.clock.domain.clone(),
                tick: order,
            },
            payload,
        };
        observe(&row)
    })?;
    writer.finish_chunk();
    let start = report
        .frames
        .first()
        .context("missing SNES opening frame")?
        .opening;
    let end = report
        .frames
        .last()
        .context("missing SNES closing frame")?
        .closing;
    let position = |p: snes_joint_bus::Position| DispatchPosition {
        ordinal: p.cpu + p.spc,
        tick: p.cpu + p.spc + p.ports,
    };
    let opening = position(start);
    let closing = position(end);
    Ok((
        writer.chunks,
        DispatchInterval {
            epoch: Some(start.epoch),
            first: opening.ordinal,
            next: closing.ordinal,
            closed: true,
            start_position: Some(opening),
            end_position: Some(closing),
            snes_joint: Some(snes_joint_bus::Interval { start, end }),
            ..Default::default()
        },
    ))
}
