//! Compare native 68000 instructions with the initial Neo Geo CD IPL.TXT declarations.
use super::{
    dispatch_samples::Samples,
    instruction_trace::{number, verify_checked_window_observing},
    neogeo_cd_ipl::{self, Candidate, Image},
    publish::verify_published_recording,
};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};
#[derive(Serialize)]
struct Group {
    declared_bytes_equal: Option<bool>,
    samples: Samples,
}
#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    disc_graph_sha256: String,
    initial_ipl: Image,
    pc: u32,
    switched_vectors: bool,
    byte_candidates: [Vec<Candidate>; 2],
    declared_opcode: Option<u16>,
    hits: u64,
    instruction_records: u64,
    observations: Vec<Group>,
    native_last_writer_observed: bool,
}
pub fn lookup(bundle: &Path, digest: &str, cue: &Path, address: u64) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    ensure!(
        pc <= 0xff_ffff && pc.is_multiple_of(2),
        "expected even 24-bit 68000 address"
    );
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest),
        "manifest digest mismatch"
    );
    let m = &checked.manifest;
    ensure!(
        m.runtime.system == "neogeo_cd"
            && m.runtime.adapter_id == "mame-neogeo-rust-gdb"
            && m.request
                .event_classes
                .iter()
                .any(|c| c.id == "neogeo_m68k_instruction"),
        "expected Neo Geo CD native 68000 interval"
    );
    let disc_graph_sha256 = m
        .runtime
        .content
        .sha256
        .clone()
        .context("missing CUE graph identity")?;
    let image = Image::load(cue, &disc_graph_sha256, m.runtime.content.bytes)?;
    let candidates = [image.candidates(pc), image.candidates(pc + 1)];
    let expected = neogeo_cd_ipl::word(pc, &candidates);
    let mut groups = BTreeMap::new();
    let mut records = 0;
    let mut hits = 0;
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        ensure!(
            e.class == "neogeo_m68k_instruction",
            "unexpected instruction class"
        );
        records += 1;
        if number(e, "pc")? == u64::from(pc) {
            hits += 1;
            let opcode = u16::try_from(number(e, "opcode")?)?;
            let equal = expected.map(|v| v == opcode);
            groups
                .entry(equal)
                .or_insert_with(|| Group {
                    declared_bytes_equal: equal,
                    samples: Samples::default(),
                })
                .samples
                .record(number(e, "ordinal")?, e.clock.tick, u32::from(opcode));
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified() && records == trace.instruction_records,
        "incomplete native 68000 coverage"
    );
    Ok(Receipt {
        manifest_sha256: trace.manifest_sha256,
        disc_graph_sha256,
        initial_ipl: image,
        pc,
        switched_vectors: pc < 0x80,
        byte_candidates: candidates,
        declared_opcode: expected,
        hits,
        instruction_records: records,
        observations: groups.into_values().collect(),
        native_last_writer_observed: false,
    })
}
