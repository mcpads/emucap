//! Shared documented Z80 control projection at a verified instruction address.
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use typed_isa_core::{ControlAction, ControlBoundary, ControlTarget, StaticSemantics};
pub(super) fn placed(pc: u16, bytes: &[u8]) -> Result<Value> {
    let decoded = z80::decode_bytes(bytes)
        .map_err(|e| anyhow::anyhow!("unsupported or incomplete serviced Z80 encoding: {e}"))?;
    let instruction = decoded.instruction();
    ensure!(
        decoded.length() == bytes.len() && z80::encode_bytes(instruction)? == bytes,
        "Z80 serviced encoding does not round trip"
    );
    let flow = z80::Z80::semantics(instruction, &pc)?.control_flow;
    let target = |t| match t {
        ControlTarget::Direct(p) => json!({"direct_pc":p}),
        ControlTarget::Indirect(i) => json!({"indirect":format!("{i:?}")}),
    };
    let control = match flow.action {
        ControlAction::Continue => json!({"action":"continue"}),
        ControlAction::Transfer { target: t } => json!({"action":"transfer","target":target(t)}),
        ControlAction::LinkedTransfer {
            target: t,
            return_site,
        } => json!({"action":"linked_transfer","target":target(t),"return_site":return_site}),
        ControlAction::Return { target: t } => {
            json!({"action":"return","indirect":format!("{t:?}")})
        }
        ControlAction::ExceptionReturn { target: t } => {
            json!({"action":"exception_return","indirect":format!("{t:?}")})
        }
        ControlAction::Boundary(ControlBoundary::Wait { kind, resume }) => {
            json!({"action":"wait","kind":format!("{kind:?}"),"resume":resume})
        }
        _ => anyhow::bail!("unhandled documented Z80 control action"),
    };
    Ok(
        json!({"pc":pc,"encoding":hex::encode(bytes),"instruction":instruction.to_string(),"control":control,"fallthrough_pc":flow.fallthrough}),
    )
}
