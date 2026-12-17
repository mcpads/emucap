//! Resolve a serviced high work RAM read within a verified Saturn joint window.
use super::{
    event::EventEnvelope,
    instruction_trace::{number, verify_window_with_history},
    publish::verify_published_recording,
    saturn_scu_words as scu, saturn_shared_interval as shared,
};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

// Both CPU and SCU WRAM handlers index the same 1 MiB array with A & 0xfffff.
fn physical(address: u64) -> Result<u64> {
    ensure!(
        matches!(address & !0x01ff_ffff, 0x0600_0000 | 0x2600_0000) && address & 3 == 0,
        "expected an aligned Saturn high work RAM word address"
    );
    Ok(0x0600_0000 | (address & 0x000f_ffff))
}

fn cpu_access(e: &EventEnvelope) -> Value {
    let p = &e.payload;
    json!({"kind":"sh2_uncached_mov_l", "cpu":if p["cpu"] == 0 {"master"} else {"slave"},
        "frame":e.frame,"bus_ordinal":p["ordinal"],"owner_ordinal":p["owner_ordinal"],
        "owner_tick":p["owner_tick"],"pc":p["pc"],"opcode":p["opcode"],"address":p["address"],
        "value":p["value"],"next_dispatch":p["next_dispatch"]})
}

fn dma_write(e: &EventEnvelope) -> Value {
    let p = &e.payload;
    json!({"kind":"scu_b_to_c_word", "frame":e.frame, "service_ordinal":p["ordinal"],
        "source_ordinal":p["source_ordinal"],"source":p["source"],"address":p["destination"],
        "level":p["level"],"value":p["word"],"next_dispatch":p["next_dispatch"],
        "next_shared":p["next_shared"]})
}

pub fn lookup(dir: &Path, digest: &str, ordinal: u64, address: u64) -> Result<Value> {
    let word = physical(address)?;
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let m = &checked.manifest;
    ensure!(
        m.runtime.system == "saturn"
            && m.runtime.adapter_id == "mednafen"
            && m.request.event_classes.iter().any(|c| c.id == shared::BUS),
        "expected a Saturn joint SH-2 shared RAM recording"
    );
    let includes_dma = m.request.event_classes.iter().any(|c| c.id == scu::SERVICE);
    let mut last = None;
    let mut selected = None;
    let proof = verify_window_with_history(
        checked,
        digest,
        &registry,
        None,
        &mut Default::default(),
        |e| {
            if selected.is_some() {
                return Ok(());
            }
            match e.class.as_str() {
                shared::BUS => {
                    let same_word = physical(number(e, "address")?)? == word;
                    if number(e, "ordinal")? == ordinal {
                        ensure!(
                            same_word && e.payload["write"] == false,
                            "selected Saturn access is not a read of the requested word"
                        );
                        selected = Some(cpu_access(e));
                    } else if same_word && e.payload["write"] == true {
                        last = Some(cpu_access(e));
                    }
                }
                scu::SERVICE
                    if e.payload["write"] == true
                        && physical(number(e, "destination")?)? == word =>
                {
                    last = Some(dma_write(e));
                }
                _ => (),
            }
            Ok(())
        },
    )?
    .receipt;
    ensure!(
        proof.producer_coverage.verified() && proof.saturn_shared.is_some(),
        "missing native Saturn shared interval proof"
    );
    let read = selected.context("shared read ordinal outside this Saturn window")?;
    let value_matches = last.as_ref().map(|w| w["value"] == read["value"]);
    Ok(
        json!({"manifest_sha256":proof.manifest_sha256,"physical_address":word,
        "read":read,"latest_observed_write":last,"value_matches":value_matches,
        "includes_direct_scu_b_to_c":includes_dma,"scope":"selected_classes_within_this_window"}),
    )
}
