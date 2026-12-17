//! A diagnostic snapshot of selected NV2A and CPU producer hooks.
use super::*;

const CAPACITY: u64 = 256;
type NativeSnapshot = (u64, u64, u64, u64, Vec<[u64; 14]>);

pub(super) fn capability(pic: bool) -> Value {
    let mut cap = json!({
        "version":1, "capacity":CAPACITY, "read_with":"get_trace", "reset":"execution_epoch",
        "ordering":"native_observer_mutex_sequence", "consumption":"snapshot",
        "cpu_domain":"qemu.tcg_icount", "gpu_clock":"unavailable",
        "cpu_delivery_phase":"do_interrupt_all_entry_before_gate_validation",
        "stages":["dma_put_kick","fifo_pull_attempt","nv097_method","pgraph_pending",
                  "pgraph_pci_irq_update","cpu_hardware_interrupt"]
    });
    if pic {
        cap["version"] = json!(2);
        cap["stages"].as_array_mut().unwrap().extend(
            [
                "nv2a_pci_assert",
                "lpc_irq3_route",
                "pic3_input",
                "pic3_ack",
            ]
            .map(|s| json!(s)),
        );
        cap["pic_ownership"] = json!("master_irq3_single_observed_edge_latch");
    }
    cap
}

fn invalid() -> XemuBridgeError {
    XemuBridgeError::Emulator("invalid native Xbox device observation snapshot".into())
}

pub(super) fn snapshot(text: &str, expected_epoch: u64) -> XemuResult<Value> {
    let (epoch, begin, first, next, rows): NativeSnapshot = serde_json::from_str(text)?;
    if epoch != expected_epoch
        || begin == 0
        || first < begin
        || next < first
        || next - first != (next - begin).min(CAPACITY)
        || next - first != rows.len() as u64
    {
        return Err(invalid());
    }
    let mut events = Vec::with_capacity(rows.len());
    for (index, row) in rows.into_iter().enumerate() {
        let [seq, kind, parent, frame, next_cpu, sampled, tick, pc, a, b, c, d, e, f] = row;
        if seq != first + index as u64
            || parent >= seq
            || (parent != 0 && parent < begin)
            || sampled > 1
            || (sampled == 1 && (next_cpu == 0 || pc > u32::MAX.into()))
        {
            return Err(invalid());
        }
        let (stage, relation, parent_role, detail) = match kind {
            0 if a < 32 && f <= 1 => (
                "dma_put_kick",
                if f == 1 && sampled == 1 {
                    "executing_cpu_dispatch"
                } else {
                    "latest_cpu_sample"
                },
                None,
                json!({"channel":a,"dma_put":b,"dma_get":c,"user_offset":d,"access_bytes":e,"vcpu_thread":f==1}),
            ),
            1 if a < 32 && b < 8 && c == 0x100 && d > 0 => (
                "fifo_pull_attempt",
                "latest_cpu_sample",
                Some("latest_channel_put"),
                json!({"channel":a,"subchannel":b,"method":c,"parameter":d,"dma_get":e,"dma_put":f}),
            ),
            2 if a < 32 && b < 8 && c == 0x100 && d > 0 && e == 0x97 => (
                "nv097_method",
                "latest_cpu_sample",
                Some("pull_attempt"),
                json!({"channel":a,"subchannel":b,"method":c,"parameter":d,"class":e}),
            ),
            3 if a & 0x100000 != 0 && c == 1 && d > 0 && e == 0x100 => (
                "pgraph_pending",
                "latest_cpu_sample",
                Some("consumed_method"),
                json!({"pgraph_pending":a,"pgraph_enabled":b,"notification_source":c,"parameter":d,"method":e}),
            ),
            4 if c < 16 && d < 16 && e < 4 => (
                "pgraph_pci_irq_update",
                "latest_cpu_sample",
                Some("pending_notification"),
                json!({"pmc_pending":a,"pmc_enabled":b,"pins_before":c,"pins_after":d,"pci_pin":e,"pci_irq_disabled":f!=0,
                       "assertion_edge":c & (1<<e)==0 && d & (1<<e)!=0}),
            ),
            5 if a <= 255 && d == next_cpu => (
                "cpu_hardware_interrupt",
                "before_next_cpu_dispatch",
                (parent != 0).then_some("acknowledged_pic_request"),
                json!({"vector":a,"interrupted_pc":b,"interrupt_count":c,"next_dispatch_ordinal":d,
                       "icount":e,"virtual_ns":f}),
            ),
            6 if c < 4 => (
                "nv2a_pci_assert",
                "latest_cpu_sample",
                Some("notification_pending"),
                json!({"pmc_pending":a,"enabled_pgraph_pending":b,"intx_pin":c}),
            ),
            7 if a == 3 && b <= 1 && c <= 13 => (
                "lpc_irq3_route",
                "latest_cpu_sample",
                Some("synchronous_pci_assert"),
                json!({"irq":a,"level":b,"route":c}),
            ),
            8 if a == 3 && b <= 1 && c <= 255 && d <= 255 && e <= 255 && f <= 3 => (
                "pic3_input",
                "latest_cpu_sample",
                Some("synchronous_lpc_route"),
                json!({"irq":a,"level":b,"irr_before":c,"irr_after":d,"last_irr_before":e,
                       "masked":f&1!=0,"level_triggered":f&2!=0}),
            ),
            9 if a == 3
                && b <= 255
                && c <= 255
                && d & 8 != 0
                && e <= 255
                && f <= 6
                && f & 3 != 3
                && (f & 3 == 1) == (parent != 0) =>
            {
                (
                    "pic3_ack",
                    if f & 4 != 0 {
                        "before_next_cpu_dispatch"
                    } else {
                        "latest_cpu_sample"
                    },
                    (parent != 0).then_some("single_observed_input"),
                    json!({"irq":a,"vector":b,"imr_before":c,"irr_before":d,"isr_before":e,
                       "cpu_pic_vector_read": f&4!=0, "ownership":(["unknown","single_input","overlapping_inputs"][(f&3) as usize])}),
                )
            }
            _ => return Err(invalid()),
        };
        if parent != 0 && parent_role.is_none() {
            return Err(invalid());
        }
        events.push(json!({"sequence":seq,"stage":stage,"frame_sample":frame,"cpu_relation":relation,
            "last_cpu_dispatch":(sampled==1).then(|| json!({"ordinal":next_cpu-1,"tick":tick,"pc":pc})),
            "parent_sequence":(parent!=0).then_some(parent),"parent_role":parent_role,"detail":detail}));
    }
    Ok(
        json!({"epoch":epoch,"epoch_begin_sequence":begin,"first_sequence":first,"next_sequence":next,
              "overwritten":first-begin,"capacity":CAPACITY,"events":events}),
    )
}
