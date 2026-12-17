use super::{GdbTransport, NdsBridge, NdsBridgeError, NdsResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IrqCursor {
    generation: String,
    clock_epoch: u64,
    next_sequence: u64,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadIrqTransitions {
    /// Omit for the oldest currently retained entry.
    pub cursor: Option<IrqCursor>,
    /// At most 32 transitions per page.
    pub limit: Option<u64>,
}

fn invalid_native() -> NdsBridgeError {
    NdsBridgeError::Emulator("invalid native IRQ history".into())
}

pub(super) fn values(reply: &str) -> NdsResult<Vec<u64>> {
    if reply == "OFF_FENCE" {
        return Err(NdsBridgeError::BadState(
            "IRQ history requires the same parked scheduler epoch and retained range".into(),
        ));
    }
    reply
        .split_ascii_whitespace()
        .map(|s| s.parse().map_err(|_| invalid_native()))
        .collect()
}

pub(super) fn transition(row: &[u64], sequence: u64) -> NdsResult<Value> {
    let &[seq, cpu, kind, global, local, tick, pc, destination, opcode, before, after, spsr, lr, pending, enabled, ime] =
        row
    else {
        return Err(invalid_native());
    };
    if seq != sequence || cpu > 1 || kind > 1 || row[6..].iter().any(|&v| v > u32::MAX.into()) {
        return Err(invalid_native());
    }
    let mut event = json!({
        "sequence":seq, "cpu":if cpu == 0 {"arm9"} else {"arm7"},
        "kind":if kind == 0 {"irq_accepted"} else {"irq_return"},
        "clock":{"domain":"desmume.scheduler","tick":tick,"boundary":if kind == 0 {"irq_acceptance_cpu_timer"} else {"return_instruction_dispatch_start"}},
        "pc":pc,"destination_pc":destination,"cpsr_before":before,"cpsr_after":after,
        "spsr_irq":spsr,"lr_irq":lr
    });
    if kind == 0 {
        if pending & enabled == 0
            || ime == 0
            || before & 128 != 0
            || after & 0xbf != 0x92
            || before != spsr
        {
            return Err(invalid_native());
        }
        event["next_global_ordinal"] = json!(global);
        event["next_cpu_ordinal"] = json!(local);
        event["vector_opcode"] = json!(opcode);
        event["interrupt_registers"] = json!({"if":pending,"ie":enabled,"ime":ime});
    } else {
        if before & 31 != 18 || after != spsr {
            return Err(invalid_native());
        }
        event["global_ordinal"] = json!(global);
        event["cpu_ordinal"] = json!(local);
        event["opcode"] = json!(opcode);
    }
    Ok(event)
}

impl<G: GdbTransport> NdsBridge<G> {
    pub(super) fn irq_cursor(&mut self) -> NdsResult<[u64; 3]> {
        let reply = self.owned_exchange("qEmucap,irqCursor")?;
        let cursor: [u64; 3] = values(&reply)?.try_into().map_err(|_| invalid_native())?;
        if cursor[1] != cursor[2].saturating_sub(1024) {
            return Err(invalid_native());
        }
        Ok(cursor)
    }
    pub(super) fn irq_page(
        &mut self,
        epoch: u64,
        start: u64,
        count: u64,
        archived: bool,
    ) -> NdsResult<Vec<u64>> {
        let command = if archived {
            "irqArchiveRead"
        } else {
            "irqRead"
        };
        let reply = self.owned_exchange(&format!("qEmucap,{command}:{epoch},{start},{count}"))?;
        let fields = values(&reply)?;
        if fields.len() != 16 * count as usize {
            return Err(invalid_native());
        }
        Ok(fields)
    }
    pub(super) fn read_irq_transitions(&mut self, params: &Value) -> NdsResult<Value> {
        let args: ReadIrqTransitions = serde_json::from_value(params.clone())
            .map_err(|e| NdsBridgeError::BadParams(e.to_string()))?;
        let limit = args.limit.unwrap_or(32);
        if !(1..=32).contains(&limit) {
            return Err(NdsBridgeError::BadParams(
                "IRQ page limit must be 1..32".into(),
            ));
        }
        let generation = self
            .env
            .launch_id
            .clone()
            .ok_or_else(|| NdsBridgeError::BadState("missing launch identity".into()))?;
        let [epoch, first, end] = self.irq_cursor()?;
        let start = if let Some(c) = args.cursor {
            if c.generation != generation
                || c.clock_epoch != epoch
                || !(first..=end).contains(&c.next_sequence)
            {
                return Err(NdsBridgeError::BadState(format!("IRQ cursor outside current generation, epoch or retained range [{first},{end})")));
            }
            c.next_sequence
        } else {
            first
        };
        let count = limit.min(end - start);
        let mut entries = Vec::with_capacity(count as usize);
        if count != 0 {
            let fields = self.irq_page(epoch, start, count, false)?;
            for (i, row) in fields.as_chunks::<16>().0.iter().enumerate() {
                entries.push(transition(row, start + i as u64)?);
            }
        }
        Ok(
            json!({"generation":generation,"clock_epoch":epoch,"first_retained":first,"end_sequence":end,
            "next_cursor":IrqCursor{generation,clock_epoch:epoch,next_sequence:start+count},"entries":entries}),
        )
    }
}
