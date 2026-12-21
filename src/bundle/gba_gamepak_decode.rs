//! ARM7 static control at a digest-checked, byte-matched Game Pak dispatch.
use arm7tdmi::{
    decode_arm_bytes, decode_thumb_bytes, encode_arm_bytes, encode_thumb_bytes, AnalysisPoint,
    Arm7TdmiArm, Arm7TdmiThumb, ProcessorMode,
};
use serde::Serialize;
use typed_isa_core::{ControlAction, ControlTarget, StaticSemantics};

#[derive(Default, Serialize)]
pub(super) struct Contexts(Vec<Context>);

#[derive(Serialize)]
struct Context {
    cpsr_mode_and_t: u32,
    count: u64,
    first_ordinal: u64,
    first_tick: u64,
    bytes_le: String,
    interpretation: Interpretation,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Interpretation {
    Decoded {
        instruction: String,
        control_action: &'static str,
        direct_target_pc: Option<u32>,
        indirect_target: Option<String>,
        fallthrough_pc: Option<u32>,
        return_site_pc: Option<u32>,
    },
    UnsupportedMode,
    RequiresFollowingHalfword,
    UnsupportedEncoding,
    DoesNotRoundTrip,
    UnsupportedSemantics,
}

impl Contexts {
    pub(super) fn observe(&mut self, pc: u32, cpsr: u32, opcode: u32, ordinal: u64, tick: u64) {
        // For a fixed PC, width and matching immutable image, the bytes are fixed.
        // Flags can change dynamic outcomes; static semantics use only mode and T.
        let mode = cpsr & 0x3f;
        if let Some(existing) = self.0.iter_mut().find(|c| c.cpsr_mode_and_t == mode) {
            existing.count += 1;
            return;
        }
        let raw = opcode.to_le_bytes();
        let bytes = if mode & 32 != 0 { &raw[..2] } else { &raw[..] };
        self.0.push(Context {
            cpsr_mode_and_t: mode,
            count: 1,
            first_ordinal: ordinal,
            first_tick: tick,
            bytes_le: hex::encode(bytes),
            interpretation: interpret(pc, mode, bytes),
        });
    }
}

fn interpret(pc: u32, mode: u32, bytes: &[u8]) -> Interpretation {
    use Interpretation::*;
    let processor = match mode & 31 {
        0x10 => ProcessorMode::User,
        0x11 => ProcessorMode::Fiq,
        0x12 => ProcessorMode::Irq,
        0x13 => ProcessorMode::Supervisor,
        0x17 => ProcessorMode::Abort,
        0x1b => ProcessorMode::Undefined,
        0x1f => ProcessorMode::System,
        _ => return UnsupportedMode,
    };
    let (instruction, semantics) = if mode & 32 != 0 {
        if bytes[1] >> 3 == 0b11110 {
            return RequiresFollowingHalfword;
        }
        let Ok(i) = decode_thumb_bytes(bytes) else {
            return UnsupportedEncoding;
        };
        if encode_thumb_bytes(&i).ok().as_deref() != Some(bytes) {
            return DoesNotRoundTrip;
        }
        (
            format!("{i:?}"),
            Arm7TdmiThumb::semantics(&i, &AnalysisPoint::thumb(pc, processor)),
        )
    } else {
        let Ok(i) = decode_arm_bytes(bytes) else {
            return UnsupportedEncoding;
        };
        if !encode_arm_bytes(&i).is_ok_and(|encoded| encoded == bytes) {
            return DoesNotRoundTrip;
        }
        (
            format!("{i:?}"),
            Arm7TdmiArm::semantics(&i, &AnalysisPoint::arm(pc, processor)),
        )
    };
    let Ok(s) = semantics else {
        return UnsupportedSemantics;
    };
    let (action, target, return_site) = match s.control_flow.action {
        ControlAction::Continue => ("continue", None, None),
        ControlAction::Transfer { target } => ("transfer", Some(target), None),
        ControlAction::LinkedTransfer {
            target,
            return_site,
        } => ("linked_transfer", Some(target), Some(return_site)),
        ControlAction::Return { target } => ("return", Some(ControlTarget::Indirect(target)), None),
        ControlAction::ExceptionReturn { target } => (
            "exception_return",
            Some(ControlTarget::Indirect(target)),
            None,
        ),
        ControlAction::Boundary(_) => ("boundary", None, None),
    };
    let (direct, indirect) = match target {
        Some(ControlTarget::Direct(point)) => (Some(point.location), None),
        Some(ControlTarget::Indirect(kind)) => (None, Some(format!("{kind:?}"))),
        None => (None, None),
    };
    Decoded {
        instruction,
        control_action: action,
        direct_target_pc: direct,
        indirect_target: indirect,
        fallthrough_pc: s.control_flow.fallthrough.map(|p| p.location),
        return_site_pc: return_site.map(|p| p.location),
    }
}
