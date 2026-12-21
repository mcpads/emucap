//! Keep at most two endpoint samples while checking the entire ordered campaign.
use super::{deltas, measure, Measurement, Source};
use crate::bundle::instruction_campaign::verify_stream_observing;
use crate::bundle::instruction_trace::InstructionTraceReceipt;
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;

fn dispatches(trace: &InstructionTraceReceipt, cpu: Option<&str>) -> Result<u64> {
    if let Some(count) = trace.joint_r4300_instructions {
        return match cpu {
            Some("r4300") => Ok(count),
            Some("rsp") => Ok(trace.instruction_records),
            _ => bail!("joint recording requires --cpu r4300 or rsp"),
        };
    }
    if let Some(s) = trace.saturn_shared {
        let (start, end) = match cpu {
            Some("sh2_master") => (s.start.master_ordinal, s.end.master_ordinal),
            Some("sh2_slave") => (s.start.slave_ordinal, s.end.slave_ordinal),
            _ => bail!("joint recording requires --cpu sh2_master or sh2_slave"),
        };
        return end
            .checked_sub(start)
            .context("SH-2 dispatch ordinal regressed");
    }
    if let Some(s) = trace.snes_joint {
        return Ok(match cpu {
            Some("65816") => s.end.cpu - s.start.cpu,
            Some("spc700") => s.end.spc - s.start.spc,
            _ => bail!("joint recording requires --cpu 65816 or spc700"),
        });
    }
    let (begin, end) = if let Some(s) = trace.neo_scheduler {
        match cpu {
            Some("m68000") => (s.start.m68k, s.end.m68k),
            Some("z80") => (s.start.z80, s.end.z80),
            _ => bail!("joint recording requires --cpu m68000 or z80"),
        }
    } else if let Some(s) = trace.md_scheduler {
        match cpu {
            Some("m68000") => (s.start.m68k, s.end.m68k),
            Some("z80") => (s.start.z80, s.end.z80),
            _ => bail!("joint recording requires --cpu m68000 or z80"),
        }
    } else if trace.event_class == "nds_scheduler_instruction" {
        let s = trace.scheduler.context("missing NDS scheduler fences")?;
        let pair = match cpu {
            Some("arm9") => s.start.arm9.zip(s.end.arm9),
            Some("arm7") => s.start.arm7.zip(s.end.arm7),
            _ => bail!("joint recording requires --cpu arm9 or arm7"),
        };
        pair.context("missing selected CPU fences")?
    } else {
        return Ok(trace.instruction_records);
    };
    end.ordinal
        .checked_sub(begin.ordinal)
        .context("CPU ordinal regressed")
}

pub fn measure_campaign(
    index: &Path,
    chain: &str,
    start: u64,
    end: u64,
    cpu: Option<&str>,
) -> Result<Measurement> {
    ensure!(start <= end, "ending instruction precedes start");
    ensure!(
        crate::bundle::publish::valid_hex_digest(chain, 32),
        "expected a SHA-256 campaign chain"
    );
    let mut rows = 0u64;
    let mut result = None;
    let mut first_digest = None;
    let mut last_digest = None;
    let verified = verify_stream_observing(
        index,
        None,
        |_| Ok(()),
        |path, window| {
            let trace = &window.receipt;
            let base = rows;
            rows = base
                .checked_add(dispatches(trace, cpu)?)
                .context("campaign CPU count overflow")?;
            let has_start = (base..rows).contains(&start);
            let has_end = (base..rows).contains(&end);
            if has_start || has_end {
                // Reopen only an endpoint window. Its manifest hash pins the exact bytes
                // used above and the window reader checks the entire event member again.
                let a = if has_start { start } else { end };
                let b = if has_end { end } else { start };
                let sample = measure(path, &trace.manifest_sha256, a - base, b - base, cpu)?;
                if has_start {
                    result = Some(sample);
                    first_digest = Some(trace.manifest_sha256.clone());
                } else {
                    let prior: &mut Measurement =
                        result.as_mut().context("missing campaign start")?;
                    ensure!(
                        prior.cpu == sample.cpu
                            && prior.clock_domain == sample.clock_domain
                            && prior.clock_epoch == sample.clock_epoch
                            && prior.contract_sha256 == sample.contract_sha256,
                        "processor clock or instruction contract changed at the endpoints"
                    );
                    prior.end = sample.end;
                }
                if has_end {
                    last_digest = Some(trace.manifest_sha256.clone());
                }
            }
            Ok(())
        },
    )?;
    ensure!(
        verified.chain_sha256.eq_ignore_ascii_case(chain),
        "campaign chain digest mismatch"
    );
    let mut r = result.context("starting index outside selected CPU campaign")?;
    r.source = Source::Campaign {
        campaign_chain_sha256: verified.chain_sha256,
        windows: verified.windows,
        start_manifest_sha256: first_digest.context("missing start manifest")?,
        end_manifest_sha256: last_digest.context("ending index outside selected CPU campaign")?,
    };
    r.start.index = start;
    r.end.index = end;
    r.dispatch_delta = end - start;
    let begin = r
        .start
        .native_ordinal
        .context("missing native starting ordinal")?;
    let finish = r
        .end
        .native_ordinal
        .context("missing native ending ordinal")?;
    ensure!(
        finish.checked_sub(begin) == Some(r.dispatch_delta),
        "selected CPU native ordinals disagree across campaign endpoints"
    );
    (r.tick_delta, r.cpu_cycle_delta) = deltas(&r.start, &r.end, r.event_class, r.cpu)?;
    Ok(r)
}
