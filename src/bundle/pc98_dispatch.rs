//! Placed i386 semantics and adjacent native decoder observations on both PC-98 backends.
use super::ia32_control::{branch_predicate, control};
use super::{
    event::EventEnvelope,
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
};
use crate::event_contracts::EventContractRegistry;
use anyhow::{anyhow, ensure, Context, Result};
use i386::{
    AddressSize, AnalysisPoint, CodeLocation, CodeMode, I386Code16, I386Code32, InterruptState,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use typed_isa_core::StaticSemantics;

fn meaning(row: &EventEnvelope) -> Result<Value> {
    let bytes = hex::decode(
        row.payload["instruction_bytes"]
            .as_str()
            .context("missing PC-98 instruction bytes")?,
    )?;
    ensure!(
        (1..=15).contains(&bytes.len()) && number(row, "fetched_mask")? == (1 << bytes.len()) - 1,
        "incomplete or overlength native i386 instruction bytes"
    );
    let width = number(row, "default_operand_width")?;
    ensure!(
        width == number(row, "default_address_width")?,
        "inconsistent native code segment defaults"
    );
    let (mode, profile) = match width {
        16 => (CodeMode::Code16, i386::CODE16_PROFILE_ID),
        32 => (CodeMode::Code32, i386::CODE32_PROFILE_ID),
        _ => anyhow::bail!("unsupported native code segment size"),
    };
    let decoded = i386::decode_bytes(&bytes, mode)
        .map_err(|e| anyhow!("unsupported i386 encoding: {e:?}"))?;
    let ins = decoded.instruction();
    let encoded =
        i386::encode_bytes(ins).map_err(|e| anyhow!("unsupported i386 encoding: {e:?}"))?;
    ensure!(
        decoded.source_bytes() == bytes && encoded == bytes,
        "i386 encoding differs from the native decoder span"
    );
    let prefixes = ins.prefixes();
    let addr_width = match prefixes.effective_address_size(mode) {
        AddressSize::Bits16 => 16,
        AddressSize::Bits32 => 32,
    };
    ensure!(
        prefixes.as_slice().len() as u64 == number(row, "prefix_count")?
            && (prefixes.effective_operand_size(mode).byte_len() * 8) as u64
                == number(row, "operand_width")?
            && addr_width == number(row, "address_width")?,
        "i386 prefixes differ from native decode widths"
    );

    let ip = CodeLocation::new(
        number(row, "cs")?.try_into()?,
        number(row, "eip")?.try_into()?,
    );
    // Neither producer captures the interrupt shadow or the SS descriptor's B bit.
    let placed = |stack| {
        let at = AnalysisPoint::new(ip, InterruptState::Unknown, stack);
        match mode {
            CodeMode::Code16 => I386Code16::semantics(ins, &at),
            CodeMode::Code32 => I386Code32::semantics(ins, &at),
        }
        .map_err(|e| anyhow!("unsupported i386 semantics: {e:?}"))
    };
    let narrow = placed(AddressSize::Bits16)?;
    let wide = placed(AddressSize::Bits32)?;
    let flow = control(narrow.control_flow);
    ensure!(
        flow == control(wide.control_flow),
        "control depends on the unobserved stack-address size"
    );
    let accesses = |items: &[typed_isa_core::LocationAccess<i386::Location>]| -> Vec<_> {
        items
            .iter()
            .map(|a| {
                json!({"location":format!("{:?}",a.location), "kind":format!("{:?}",a.kind),
            "occurrence":format!("{:?}",a.occurrence)})
            })
            .collect()
    };
    let condition = branch_predicate(
        ins,
        number(row, "eflags")?.try_into()?,
        number(row, "ecx")?.try_into()?,
    );
    let conditional_successor = condition.map(|(predicate, taken)| {
        json!({
            "taken":taken,"predicate":predicate, "cs_eip": flow[if taken { "direct_target" } else { "fallthrough" }],
            "eflags":row.payload["eflags"], "ecx":row.payload["ecx"]
        })
    });
    let storage = if narrow.location_accesses == wide.location_accesses {
        json!({"common":accesses(&narrow.location_accesses)})
    } else {
        json!({"if_ss_b_clear":accesses(&narrow.location_accesses),"if_ss_b_set":accesses(&wide.location_accesses)})
    };
    Ok(
        json!({"profile":profile, "instruction":i386::format_instruction(ins), "form":format!("{:?}",ins.form()),
        "encoded_hex":hex::encode(encoded), "static_control":flow, "conditional_successor":conditional_successor, "static_accesses":storage}),
    )
}

fn coordinate(row: &EventEnvelope) -> Value {
    let p = &row.payload;
    json!({"ordinal":p["ordinal"],"epoch":p["epoch"],"tick":row.clock.tick,
        "cs":p["cs"],"eip":p["eip"],"cs_base":p["cs_base"],"pc":p["pc"]})
}

pub fn lookup(dir: &Path, digest: &str, ordinal: u64) -> Result<Value> {
    lookup_many(dir, digest, &[ordinal])
}

pub fn lookup_many(dir: &Path, digest: &str, ordinals: &[u64]) -> Result<Value> {
    ensure!(!ordinals.is_empty(), "select at least one PC-98 ordinal");
    let wanted: BTreeSet<_> = ordinals.iter().copied().collect();
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let runtime = &checked.manifest.runtime;
    ensure!(
        runtime.system == "pc98"
            && matches!(
                runtime.adapter_id.as_str(),
                "np2kai-libretro" | "mame-pc98-rust-gdb"
            ),
        "expected a native PC-98 decoder interval"
    );
    let adapter = runtime.adapter_id.clone();
    let mut rows = BTreeMap::new();
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |row| {
        let n = number(row, "ordinal")?;
        if wanted.contains(&n)
            || n.checked_sub(1)
                .is_some_and(|previous| wanted.contains(&previous))
        {
            rows.insert(n, row.clone());
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified(),
        "unverified PC-98 native ordinals"
    );
    let mut batch = Vec::with_capacity(ordinals.len());
    for &ordinal in ordinals {
        let row = rows
            .get(&ordinal)
            .context("ordinal outside the recorded PC-98 decoder interval")?;
        let next = ordinal.checked_add(1).and_then(|n| rows.get(&n));
        let mut receipt = dispatch(row, next)?;
        if ordinals.len() == 1 {
            receipt["manifest_sha256"] = json!(trace.manifest_sha256);
            receipt["adapter"] = json!(adapter);
            receipt["instruction_records"] = json!(trace.instruction_records);
            return Ok(receipt);
        }
        batch.push(receipt);
    }
    Ok(
        json!({"manifest_sha256":trace.manifest_sha256,"adapter":adapter,
        "instruction_records":trace.instruction_records,"dispatches":batch}),
    )
}

fn dispatch(row: &EventEnvelope, next: Option<&EventEnvelope>) -> Result<Value> {
    let changes = next.map(|after| {
        [
            "eax", "ebx", "ecx", "edx", "esi", "edi", "ebp", "esp", "eflags",
        ]
        .iter()
        .filter(|&&k| row.payload[k] != after.payload[k])
        .map(|&k| json!({"register":k,"before":row.payload[k],"after":after.payload[k]}))
        .collect::<Vec<_>>()
    });
    Ok(
        json!({"clock_domain":row.clock.domain, "at":coordinate(row),"typed":meaning(row)?,
        "outcome":row.payload["outcome"],"exception_vector":(number(row,"outcome")? == 2).then_some(&row.payload["exception_vector"]),
        "rep_iterations":row.payload["rep_iterations"],
        "rep_resume":row.payload["rep_resume"],"next":next.map(coordinate),
        "register_changes_to_next_boundary":changes}),
    )
}
