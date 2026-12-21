//! Decode the main 68000 using the actual IR of one qualified full handler.
use super::{
    event::EventEnvelope,
    instruction_trace::{number, verify_checked_window_observing},
    m68000_decode,
    publish::verify_published_recording,
};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) const WORDS: &str = "neogeo_m68k_consumed_instruction";

pub(crate) const BRANCH: &str = "neogeo_m68k_branch_instruction";

pub(crate) fn valid_branch_word(ir: u64, extension: u64, partial: bool) -> bool {
    let dbcc = ir & 0xf0f8 == 0x50c8;
    let qualified = has_bcc_word(ir) || ir == 0x6100 || dbcc;
    extension <= 65536 && qualified == (extension != 65536) && (!partial || ir == 0x6100)
}

pub(crate) fn has_bcc_word(ir: u64) -> bool {
    ir & 0xf0ff == 0x6000 && ir != 0x6100
}

pub(crate) fn validate_word(row: &EventEnvelope) -> Result<()> {
    let ir = number(row, "opcode")?;
    if row.class == BRANCH {
        ensure!(
            valid_branch_word(
                ir,
                number(row, "branch_extension")?,
                row.payload["partial_operand"]
                    .as_bool()
                    .context("missing branch handler phase")?
            ),
            "MC68000 consumed branch displacement disagrees with native handler class"
        );
        return Ok(());
    }
    let extension = number(row, "bcc_extension")?;
    let used = has_bcc_word(ir);
    ensure!(
        extension <= 0x10000 && used == (extension != 0x10000),
        "MC68000 consumed branch displacement disagrees with native handler class"
    );
    Ok(())
}

fn coordinate(e: &EventEnvelope) -> Value {
    let p = &e.payload;
    json!({"ordinal":p["ordinal"],"epoch":p["epoch"],"pc":p["pc"],"opcode":p["opcode"],"sr":p["sr"],"tick":e.clock.tick})
}

// These are comparisons with the next dispatched instruction; an exception can intervene.
fn branch_boundary(
    row: &EventEnvelope,
    typed: &Value,
    next: Option<&EventEnvelope>,
) -> Result<Option<Value>> {
    if row.class != BRANCH {
        return Ok(None);
    }
    let op = number(row, "opcode")?;
    if op != 0x6100 && op & 0xf0f8 != 0x50c8 {
        return Ok(None);
    }
    let target = &typed["static_control"]["direct_target"]["pc"];
    let (register, before, predicted, expected_pc) = if op == 0x6100 {
        let sp = u32::try_from(number(row, "a7")?)?;
        ("a7", sp, sp.wrapping_sub(4), target)
    } else {
        let condition = &typed["decrement_condition"];
        let reg = condition["register"]
            .as_str()
            .context("missing typed DBcc counter")?;
        let before = u32::try_from(number(row, reg)?)?;
        let holds = condition["holds"]
            .as_bool()
            .context("missing DBcc predicate")?;
        let counter = if holds {
            before
        } else {
            (before & 0xffff0000) | u32::from((before as u16).wrapping_sub(1))
        };
        let dest = if !holds && counter as u16 != 0xffff {
            target
        } else {
            &typed["static_control"]["fallthrough"]["pc"]
        };
        (reg, before, counter, dest)
    };
    let expected_sr = number(row, "sr")?;
    let actual=next.map(|n|json!({"register":n.payload[register],"pc":n.payload["pc"],"sr":n.payload["sr"],
        "matches":n.payload[register]==predicted && n.payload["pc"]==*expected_pc && n.payload["sr"]==expected_sr}));
    Ok(Some(
        json!({"register":register,"before":before,"expected_register":predicted,
        "expected_pc":expected_pc,"expected_sr":expected_sr,"next_dispatch":actual}),
    ))
}

pub fn lookup(dir: &Path, digest: &str, ordinals: &[u64]) -> Result<Value> {
    ensure!(
        !ordinals.is_empty(),
        "select at least one Neo Geo dispatch ordinal"
    );
    let wanted: BTreeSet<_> = ordinals.iter().copied().collect();
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let runtime = checked.manifest.runtime.clone();
    ensure!(
        matches!(
            runtime.system.as_str(),
            "neogeo_mvs" | "neogeo_aes" | "neogeo_cd"
        ) && runtime.adapter_id == "mame-neogeo-rust-gdb"
            && checked
                .manifest
                .request
                .event_classes
                .iter()
                .any(|c| matches!(c.id.as_str(), "neogeo_m68k_instruction" | WORDS | BRANCH)),
        "expected native Neo Geo main 68000 instruction recording"
    );
    let mut selected = BTreeMap::new();
    let proof = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        ensure!(
            matches!(e.class.as_str(), "neogeo_m68k_instruction" | WORDS | BRANCH),
            "unexpected Neo Geo CPU"
        );
        let ordinal = number(e, "ordinal")?;
        if wanted.contains(&ordinal) || ordinal.checked_sub(1).is_some_and(|n| wanted.contains(&n))
        {
            selected.insert(ordinal, e.clone());
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        proof.producer_coverage.verified(),
        "unverified main 68000 interval"
    );
    let mut results = Vec::with_capacity(ordinals.len());
    for n in ordinals {
        let row = selected
            .get(n)
            .context("ordinal outside recorded Neo Geo interval")?;
        let op = u16::try_from(number(row, "opcode")?)?;
        let pc = u32::try_from(number(row, "pc")?)?;
        let sr = u16::try_from(number(row, "sr")?)?;
        let mut bytes = op.to_be_bytes().to_vec();
        let mut source = "mame_full_handler_ir";
        if matches!(row.class.as_str(), WORDS | BRANCH) {
            let word = number(
                row,
                if row.class == BRANCH {
                    "branch_extension"
                } else {
                    "bcc_extension"
                },
            )?;
            if word != 0x10000 {
                bytes.extend_from_slice(&u16::try_from(word)?.to_be_bytes());
                source = if row.payload["partial_operand"] == true {
                    "mame_full_handler_ir_and_resumed_dbin"
                } else {
                    "mame_full_handler_ir_and_consumed_dbin"
                };
            }
        }
        let typed = m68000_decode::decode(&bytes, pc, sr)
            .context("unable to qualify instruction from native IR alone; extension words are absent from this class")?;
        let next = n.checked_add(1).and_then(|n| selected.get(&n));
        let changes = next.map(|after| {
            row.payload
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, before)| {
                    let register = matches!(k.as_str(), "sr" | "usp" | "ssp")
                        || (k.len() == 2
                            && matches!(k.as_bytes()[0], b'a' | b'd')
                            && (b'0'..=b'7').contains(&k.as_bytes()[1]));
                    (register && before != &after.payload[k])
                        .then(|| json!({"register":k,"before":before,"after":after.payload[k]}))
                })
                .collect::<Vec<_>>()
        });
        let branch = branch_boundary(row, &typed, next)?;
        results.push(json!({"branch_boundary":branch,"at":coordinate(row),"bytes_source":source,"typed":typed,"next":next.map(coordinate),"register_changes_to_next_boundary":changes}));
    }
    Ok(
        json!({"manifest_sha256":proof.manifest_sha256,"runtime":runtime,"instruction_records":proof.instruction_records,"dispatches":results}),
    )
}
