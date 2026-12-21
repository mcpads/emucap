//! Correlate a queued Neo Geo sound byte with its actual scheduler application and device read.
use super::event::EventEnvelope;
use super::instruction_trace::number;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::collections::VecDeque;

pub(super) const CLASS: &str = "neogeo_sound_transfer";
pub(super) const PATCH: &str = "65961f3f4b6a6df8222c57f1995c0e8de851a2d67daa00c211afeb170ab38293";
const UNKNOWN: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Dispatch {
    global_ordinal: u64,
    local_ordinal: u64,
    cpu_tick: u64,
    pc: u64,
    opcode: u64,
}
#[derive(Clone, Copy)]
struct Issue {
    seq: u64,
    actor: u64,
    value: u64,
    dispatch: Option<Dispatch>,
}
#[derive(Clone, Copy)]
struct Applied {
    sequence: u64,
    issue: u64,
    observed: Option<Issue>,
    value: u64,
    consumed: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Delivery {
    value: u64,
    submit_sequence: u64,
    apply_sequence: u64,
    read_sequence: u64,
    sender_last_dispatch: Dispatch,
    receiver_last_dispatch: Dispatch,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize)]
pub struct Summary {
    /// Channel indices are command (0) and reply (1). Device/UI reads with no guest actor are excluded.
    pub guest_reads: [u64; 2],
    pub linked_guest_reads: [u64; 2],
    pub cleared_or_inherited_reads: [u64; 2],
    pub unread_submissions_replaced: [u64; 2],
    pub first_delivery: [Option<Delivery>; 2],
}

#[derive(Default)]
pub(super) struct Ledger {
    start: Option<(u64, u64)>,
    lanes: [Option<Dispatch>; 2],
    pending: [VecDeque<Issue>; 2],
    applied: [Option<Applied>; 2],
    saw_application: [bool; 2],
    summary: Summary,
}
impl Ledger {
    pub fn summary(&self) -> Summary {
        self.summary
    }

    pub fn observe(&mut self, e: &EventEnvelope) -> Result<()> {
        match e.class.as_str() {
            "neogeo_scheduler_instruction_fence" if e.payload["closing"] == false => {
                self.start
                    .get_or_insert((number(e, "ordinal")?, number(e, "latch_count")?));
            }
            super::neogeo_scheduler::CLASS => {
                let lane = self
                    .lanes
                    .get_mut(number(e, "cpu_id")? as usize)
                    .context("invalid sound transfer CPU")?;
                *lane = Some(Dispatch {
                    global_ordinal: number(e, "ordinal")?,
                    local_ordinal: number(e, "local_ordinal")?,
                    cpu_tick: number(e, "cpu_tick")?,
                    pc: number(e, "pc")?,
                    opcode: number(e, "opcode")?,
                });
            }
            CLASS => self.transfer(e)?,
            _ => {}
        }
        Ok(())
    }

    fn transfer(&mut self, e: &EventEnvelope) -> Result<()> {
        let (first_dispatch, first_latch) =
            self.start.context("transfer outside native joint fences")?;
        let sequence = number(e, "sequence")?;
        let channel = number(e, "channel")? as usize;
        ensure!(channel < 2, "invalid Neo Geo latch channel");
        let actor = number(e, "actor")?;
        let value = number(e, "value")?;
        let issue = number(e, "submit_sequence")?;
        let apply = number(e, "apply_sequence")?;
        let active = number(e, "actor_dispatch")?;
        let owner = match actor {
            1 | 2 => {
                let lane = self.lanes[(actor - 1) as usize];
                ensure!(
                    lane.map_or(active == UNKNOWN || active < first_dispatch, |d| active
                        == d.global_ordinal),
                    "sound transfer names a different active CPU dispatch"
                );
                lane
            }
            _ => {
                ensure!(active == UNKNOWN, "non-CPU sound event claims a dispatch");
                None
            }
        };
        let sender = 1 + channel as u64;
        let receiver = 2 - channel as u64;
        let operation = number(e, "operation")?;
        if matches!(actor, 1 | 2) && matches!(operation, 0 | 2) {
            ensure!(
                actor == if operation == 0 { sender } else { receiver },
                "sound latch operation belongs to the other CPU"
            );
        }
        let pending = &mut self.pending[channel];
        let current = &mut self.applied[channel];
        match operation {
            0 => {
                ensure!(
                    issue == sequence && apply == UNKNOWN && pending.len() < 131072,
                    "sound submission token or live queue is invalid"
                );
                pending.push_back(Issue {
                    seq: sequence,
                    actor,
                    value,
                    dispatch: owner,
                });
            }
            1 => {
                ensure!(
                    actor == 0 && apply == sequence && (issue == UNKNOWN || issue < sequence),
                    "invalid native sound scheduler application"
                );
                let observed = if issue != UNKNOWN && issue >= first_latch {
                    let write = pending
                        .pop_front()
                        .context("sound application lacks its submission")?;
                    ensure!(
                        write.seq == issue && write.value == value,
                        "sound application differs from queued native submission"
                    );
                    self.saw_application[channel] = true;
                    Some(write)
                } else {
                    ensure!(
                        !self.saw_application[channel],
                        "inherited sound callback after a captured submission applied"
                    );
                    None
                };
                if current
                    .is_some_and(|v| !v.consumed && v.observed.is_some_and(|w| w.actor == sender))
                {
                    self.summary.unread_submissions_replaced[channel] += 1;
                }
                *current = Some(Applied {
                    sequence,
                    issue,
                    observed,
                    value,
                    consumed: false,
                });
            }
            2 => {
                ensure!(
                    (issue == UNKNOWN || apply != UNKNOWN && issue < apply)
                        && (apply == UNKNOWN || apply < sequence),
                    "invalid Neo Geo sound read ancestry"
                );
                if let Some(prior) = current {
                    ensure!(
                        prior.value == value && prior.issue == issue && prior.sequence == apply,
                        "sound read differs from last native application or clear"
                    );
                } else {
                    ensure!(
                        apply == UNKNOWN || apply < first_latch,
                        "sound read cites an absent captured application"
                    );
                }
                if actor == receiver {
                    self.summary.guest_reads[channel] += 1;
                    if let Some((write, from, to)) = current
                        .and_then(|v| v.observed)
                        .filter(|w| w.actor == sender)
                        .and_then(|w| Some((w, w.dispatch?, owner?)))
                    {
                        self.summary.linked_guest_reads[channel] += 1;
                        self.summary.first_delivery[channel].get_or_insert(Delivery {
                            value,
                            submit_sequence: write.seq,
                            apply_sequence: apply,
                            read_sequence: sequence,
                            sender_last_dispatch: from,
                            receiver_last_dispatch: to,
                        });
                    } else {
                        self.summary.cleared_or_inherited_reads[channel] += 1;
                    }
                    if let Some(v) = current {
                        v.consumed = true;
                    }
                }
            }
            3 | 4 => {
                ensure!(
                    issue == UNKNOWN && apply == sequence,
                    "sound direct mutation cites a submitted timer"
                );
                *current = Some(Applied {
                    sequence,
                    issue,
                    observed: None,
                    value,
                    consumed: false,
                });
            }
            _ => anyhow::bail!("invalid sound transfer operation"),
        }
        Ok(())
    }
}
