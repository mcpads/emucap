//! Compare master SH-2 decoder words with the Saturn disc initial program.
use super::{
    dispatch_samples::Samples,
    instruction_trace::{number, verify_checked_window_observing},
    publish::verify_published_recording,
    saturn_ip,
};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::path::Path;

#[path = "saturn_ip_decode.rs"]
mod decode;

#[derive(Serialize)]
pub struct Receipt {
    manifest_sha256: String,
    disc_graph_sha256: String,
    track: String,
    track_sha256: String,
    index01_sector: u32,
    sector_bytes: u32,

    ram_start: u32,

    ip_bytes: usize,
    pc: u32,
    track_file_offset: Option<u64>,
    expected_halfword: Option<u16>,
    instruction_records: u64,
    matching_dispatches: u64,
    differing_dispatches: u64,
    outside_dispatches: u64,
    matched: Samples,
    differed: Samples,
    outside: Samples,
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_dispatch: Option<decode::Selection>,
}
pub fn lookup(bundle: &Path, digest: &str, cue: &Path, address: u64) -> Result<Receipt> {
    lookup_selected(bundle, digest, cue, address, None)
}
pub fn lookup_selected(
    bundle: &Path,
    digest: &str,
    cue: &Path,
    address: u64,
    ordinal: Option<u64>,
) -> Result<Receipt> {
    let pc: u32 = address.try_into()?;
    ensure!(pc.is_multiple_of(2), "unaligned master SH-2 PC");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(bundle, &registry)?;
    let m = &checked.manifest;
    ensure!(
        m.runtime.system == "saturn"
            && m.runtime.adapter_id == "mednafen"
            && m.request
                .event_classes
                .iter()
                .any(|e| e.id == "saturn_master_instruction"),
        "expected Mednafen master SH-2 trace"
    );
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest),
        "Saturn manifest digest mismatch"
    );
    let sha = m
        .runtime
        .content
        .sha256
        .as_deref()
        .context("missing disc graph digest")?;
    let boot = saturn_ip::load(cue, sha, m.runtime.content.bytes)?;
    let expected = boot.word(pc);
    let mut r = Receipt {
        manifest_sha256: digest.into(),
        disc_graph_sha256: sha.into(),
        track: boot.track.clone(),
        track_sha256: boot.track_sha.clone(),
        index01_sector: 0,
        sector_bytes: boot.stride,

        ram_start: saturn_ip::LOAD,

        ip_bytes: boot.data.len(),
        pc,
        track_file_offset: expected.map(|x| x.0),
        expected_halfword: expected.map(|x| x.1),
        instruction_records: 0,
        matching_dispatches: 0,
        differing_dispatches: 0,
        outside_dispatches: 0,
        matched: Samples::default(),
        differed: Samples::default(),
        outside: Samples::default(),
        typed_dispatch: None,
    };
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let observed = number(e, "pc")?.try_into()?;
        let opcode: u16 = number(e, "opcode")?.try_into()?;
        if let Some(wanted) = ordinal {
            let actual = number(e, "ordinal")?;
            if actual == wanted {
                ensure!(
                    observed == pc,
                    "Saturn selected ordinal has a different virtual PC"
                );
                r.typed_dispatch = Some(decode::Selection::new(e, observed, opcode, expected)?);
            } else if let Some(selection) = &mut r.typed_dispatch {
                selection.observe(e, actual, observed, opcode)?;
            }
        }
        let samples = match boot.word(observed) {
            Some((_, raw)) if raw == opcode => {
                r.matching_dispatches += 1;
                &mut r.matched
            }
            Some(_) => {
                r.differing_dispatches += 1;
                &mut r.differed
            }
            None => {
                r.outside_dispatches += 1;
                &mut r.outside
            }
        };
        if observed == pc {
            samples.record(number(e, "ordinal")?, e.clock.tick, u32::from(opcode));
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified()
            && r.matching_dispatches + r.differing_dispatches + r.outside_dispatches
                == trace.instruction_records,
        "incomplete master SH-2 dispatch count"
    );
    r.instruction_records = trace.instruction_records;
    ensure!(
        ordinal.is_none() || r.typed_dispatch.is_some(),
        "missing selected Saturn dispatch ordinal"
    );
    Ok(r)
}
