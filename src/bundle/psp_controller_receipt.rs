//! Cross-check PPSSPP's independently counted ring publications and HLE copies.
use super::*;
use crate::bundle::psp_controller::{self, CLOCK, EVENT, FENCE};
use crate::bundle::psp_save_boundary::{self, CPU};
use crate::bundle::recording_manifest::{ControllerPollReplay, PollReplayFormat};

pub(crate) const HASH_DOMAIN: &[u8] = b"emucap-psp-controller-v1\0";
const USER_MASK: u32 = 0x00ff_ffff;
const DIGITAL: u32 = 0xf3f9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Interval {
    pub first_event: u64,
    pub end_event: u64,
    pub copies: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Slot {
    sequence: u64,
    time: u32,
    analog: u32,
    user_buttons: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dispatch {
    ordinal: u64,
    tick: u64,
    pc: u32,
    opcode: u32,
}

pub(in crate::bundle) struct Ring {
    slots: [Option<Slot>; 64],
    inherited_at: [Option<u64>; 64],
    phase: Option<u64>,
    last_cpu: Option<Dispatch>,
}

impl Default for Ring {
    fn default() -> Self {
        Self {
            slots: [None; 64],
            inherited_at: [None; 64],
            phase: None,
            last_cpu: None,
        }
    }
}

impl Ring {
    fn observe_slot(
        &mut self,
        index: usize,
        slot: Slot,
        latest: u64,
        published: bool,
    ) -> Result<()> {
        ensure!(index < self.slots.len(), "invalid PSP controller ring slot");
        if slot.sequence > 0 {
            ensure!(
                slot.sequence <= latest && latest - slot.sequence < 64,
                "expired PSP controller slot source"
            );
            let phase = (index as u64 + 64 - (slot.sequence % 64)) % 64;
            ensure!(
                self.phase.is_none_or(|p| p == phase),
                "PSP sample sequence disagrees with ring slot"
            );
            if self.phase.is_none() {
                for (index, entry) in self.inherited_at.iter().enumerate() {
                    if let Some(entry) = entry {
                        let first = ((index as u64 + 63 - phase) % 64) + 1;
                        // Earlier copies from initialized slots are reconciled as soon as the
                        // first known publication reveals the ring phase.
                        ensure!(first > *entry, "PSP inherited slot contradicts ring phase");
                    }
                }
            }
            self.phase = Some(phase);
        } else {
            ensure!(
                latest < 64
                    && !published
                    && self
                        .phase
                        .is_none_or(|phase| ((index as u64 + 63 - phase) % 64) + 1 > latest),
                "inherited PSP slot already overwritten"
            );
        }
        ensure!(
            published || self.slots[index].is_none_or(|old| old == slot),
            "PSP guest copy differs from its sampled slot"
        );
        if slot.sequence == 0 {
            self.inherited_at[index] = Some(latest);
        }
        self.slots[index] = Some(slot);
        Ok(())
    }
}

#[derive(serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Row {
    epoch: u64,
    sequence: u64,
    kind: u8,
    next_cpu_ordinal: u64,
    sample_sequence: u64,
    slot: u8,
    sample_us_low: u32,
    buttons: u32,
    analog_le: u32,
    native_word: u32,
    guest_address: u32,
    syscall_ordinal: u64,
    syscall_pc: u32,
    syscall_opcode: u32,
    syscall_tick: u64,
    replayed: bool,
    negative: bool,
    has_syscall: bool,
}

impl Row {
    fn verify(
        &self,
        ring: &mut Ring,
        samples: &mut u64,
        replay: Option<&ControllerPollReplay>,
        consumed: &mut usize,
        opening: (u64, u64),
    ) -> Result<()> {
        let published = self.kind < 2;
        let mut buttons = self.buttons;
        if published {
            *samples = samples
                .checked_add(1)
                .context("PSP sample count overflow")?;
            ensure!(
                self.sample_sequence == *samples
                    && self.guest_address == 0
                    && !self.negative
                    && !self.has_syscall
                    && self.replayed == replay.is_some(),
                "invalid PSP publication"
            );
            if let Some(plan) = replay {
                let entry = plan
                    .entries
                    .get(*consumed)
                    .context("unexpected replayed PSP publication")?;
                ensure!(
                    entry.selector == u16::from(self.kind)
                        && self.buttons == (self.native_word & !DIGITAL) | entry.controller_word,
                    "PSP publication differs from replay"
                );
                *consumed += 1;
            } else {
                ensure!(
                    self.native_word == self.buttons,
                    "unplanned PSP controller replacement"
                );
            }
            buttons &= USER_MASK;
        } else {
            ensure!(
                self.kind <= 4
                    && self.guest_address != 0
                    && !self.replayed
                    && self.native_word == 0,
                "invalid PSP guest copy"
            );
            if self.negative {
                buttons = !buttons;
            }
            ensure!(
                buttons & !USER_MASK == 0,
                "invalid guest PSP user mask or inversion"
            );
        }
        if self.has_syscall {
            let d = Dispatch {
                ordinal: self.syscall_ordinal,
                pc: self.syscall_pc,
                opcode: self.syscall_opcode,
                tick: self.syscall_tick,
            };
            ensure!(
                matches!(self.kind, 2 | 3)
                    && d.ordinal.checked_add(1) == Some(self.next_cpu_ordinal)
                    && d.pc & 3 == 0
                    && d.opcode & 0xfc00_003f == 0x0c
                    && match ring.last_cpu {
                        Some(actual) => actual == d,
                        None => self.next_cpu_ordinal == opening.0 && d.tick <= opening.1,
                    },
                "PSP copy owner differs from actual Allegrex syscall"
            );
        } else {
            ensure!(
                self.syscall_ordinal == 0
                    && self.syscall_pc == 0
                    && self.syscall_opcode == 0
                    && self.syscall_tick == 0,
                "ownerless PSP event claims syscall fields"
            );
            if let Some(d) = ring.last_cpu {
                ensure!(
                    !(matches!(self.kind, 2 | 3)
                        && d.ordinal.checked_add(1) == Some(self.next_cpu_ordinal)
                        && d.opcode & 0xfc00_003f == 0x0c),
                    "synchronous PSP copy omitted its dispatched syscall"
                );
            }
        }
        ring.observe_slot(
            usize::from(self.slot),
            Slot {
                sequence: self.sample_sequence,
                time: self.sample_us_low,
                analog: self.analog_le,
                user_buttons: buttons,
            },
            *samples,
            published,
        )
    }
}

pub(in crate::bundle) fn read(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan_path: Option<&Path>,
    mut campaign: Option<&mut Sha256>,
    ring: &mut Ring,
) -> Result<Receipt> {
    let m = &checked.manifest;
    let plan = m.request.poll_replay.as_ref();
    ensure!(
        checked.manifest_sha256 == digest
            && m.runtime.system == "psp"
            && m.runtime.adapter_id == "ppsspp-rust-ws"
            && m.runtime
                .execution_profile
                .as_ref()
                .is_some_and(|p| p.id == crate::launch::ppsspp::REPEATABLE_PROFILE_ID
                    && p.conditions_sha256 == crate::launch::ppsspp::REPEATABLE_CONDITIONS_SHA256)
            && matches!(
                m.scope.origin,
                RecordingOrigin::NextFrameBoundary | RecordingOrigin::ExternalSaveAlignment
            )
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached
            && m.request.input_movie.is_none()
            && m.request.event_arming.is_empty()
            && m.request.event_filters.is_empty()
            && m.request.warmup_frames == 0
            && m.request.start_on.is_none()
            && m.request.stop_on.is_none()
            && psp_controller::selected(&m.request.event_classes)
            && psp_controller::valid_plan(plan),
        "expected complete joint PSP controller profile"
    );
    let cpu_fence = psp_save_boundary::fence_for_manifest(m)?;
    let expected = plan_path
        .map(|p| -> Result<_> {
            let raw = path_safety::read_bounded_regular_file_no_follow(p, 256 * 1024)?;
            let supplied = ControllerPollReplay {
                format: PollReplayFormat::PspControllerV1,
                entries: serde_json::from_slice(&raw)?,
            };
            ensure!(
                supplied.valid() && Some(&supplied) == plan,
                "PSP replay plan differs"
            );
            Ok(hex::encode(Sha256::digest(raw)))
        })
        .transpose()?;
    let member = m
        .members
        .iter()
        .find(|p| p.role == MemberRole::Events)
        .context("missing PSP events")?;
    let mut input = BufReader::new(path_safety::open_regular_member_no_follow(
        &checked.bundle_path,
        &member.path,
    )?);
    let (mut raw_hash, mut stream) = (Sha256::new(), Sha256::new());
    stream.update(HASH_DOMAIN);
    let (mut bytes, mut lines, mut consumed) = (0, 0, 0);
    let mut frame = m.scope.f_start;
    // Outside, opening boundary, inside controller fences, controller close, CPU close.
    let mut phase = 0;
    let (mut cpu, mut first_cpu, mut ep, mut tick) = (None, None, None, None);
    let (mut first, mut next) = (None, None);
    let mut frame_first_event = 0;
    let mut seal_tick = None;
    let mut closed = false;
    while let Some((line, whole)) = read_bounded_line(
        &mut input,
        lines + 1,
        m.request.limits.max_line_bytes,
        member.bytes,
        &mut bytes,
        &mut raw_hash,
    )? {
        let e: EventEnvelope = serde_json::from_slice(&line)?;
        ensure!(
            whole && e.sequence == lines && e.frame == frame && frame < m.scope.f_end,
            "invalid PSP archive sequence"
        );
        lines += 1;
        let num = |name: &str| {
            e.payload[name]
                .as_u64()
                .with_context(|| format!("missing PSP {name}"))
        };
        match e.class.as_str() {
            "frame_boundary" => {
                ensure!(phase == 0 && !closed, "invalid PSP frame opening");
                phase = 1;
            }
            "frame_completed" => {
                ensure!(
                    phase == 3 && closed == (frame + 1 == m.scope.f_end),
                    "invalid PSP frame completion"
                );
                phase = 0;
                frame += 1;
            }
            class if class == cpu_fence => {
                let n = num("ordinal")?;
                let epoch = num("epoch")?;
                ensure!(
                    epoch > 0
                        && ep.is_none_or(|x| x == epoch)
                        && e.clock.domain == psp_save_boundary::CLOCK,
                    "PSP CPU fence clock differs"
                );
                if cpu.is_none() {
                    ensure!(
                        phase == 1 && e.payload["closing"] == false,
                        "missing Allegrex opening"
                    );
                    cpu = Some(n);
                    first_cpu = Some((n, e.clock.tick));
                    ep = Some(epoch);
                    seal_tick = Some(e.clock.tick);
                } else {
                    ensure!(
                        phase == 3
                            && !closed
                            && e.payload["closing"] == true
                            && cpu == Some(n)
                            && seal_tick == Some(e.clock.tick),
                        "invalid Allegrex closing"
                    );
                    closed = true;
                }
            }
            FENCE => {
                let n = (num("sequence")?, num("samples")?);
                ensure!(
                    cpu == Some(num("ordinal")?)
                        && ep == Some(num("epoch")?)
                        && n.0 >= n.1
                        && next.is_none_or(|x| x == n)
                        && e.clock.domain == CLOCK,
                    "PSP fence count or CPU position differs"
                );
                if phase == 1 {
                    ensure!(
                        e.payload["closing"] == false && seal_tick == Some(e.clock.tick),
                        "invalid PSP controller opening"
                    );
                    ensure!(
                        first.is_some()
                            || m.scope.origin != RecordingOrigin::ExternalSaveAlignment
                            || n == (0, 0),
                        "PSP restored controller counters must begin at zero"
                    );
                    frame_first_event = n.0;
                    first.get_or_insert(n);
                    next = Some(n);
                    phase = 2;
                } else {
                    ensure!(
                        phase == 2
                            && e.payload["closing"] == true
                            && n.0 - frame_first_event <= 65536,
                        "invalid PSP controller closing"
                    );
                    seal_tick = Some(e.clock.tick);
                    phase = 3;
                }
                ensure!(
                    tick.is_none_or(|v| e.clock.tick >= v),
                    "PSP controller fence tick regressed"
                );
                tick = Some(e.clock.tick);
            }
            CPU => {
                let ordinal = num("ordinal")?;
                ensure!(
                    phase == 2
                        && cpu == Some(ordinal)
                        && ep == Some(num("epoch")?)
                        && e.clock.domain == psp_save_boundary::CLOCK,
                    "invalid Allegrex dispatch position"
                );
                ring.last_cpu = Some(Dispatch {
                    ordinal,
                    pc: num("pc")?.try_into()?,
                    opcode: num("opcode")?.try_into()?,
                    tick: e.clock.tick,
                });
                cpu = Some(ordinal.checked_add(1).context("PSP CPU overflow")?);
            }
            EVENT => {
                let mut row: Row = serde_json::from_value(e.payload)?;
                let (sequence, samples) =
                    next.as_mut().context("missing PSP controller opening")?;
                ensure!(
                    phase == 2
                        && e.clock.domain == CLOCK
                        && tick.is_some_and(|t| e.clock.tick >= t)
                        && ep == Some(row.epoch)
                        && cpu == Some(row.next_cpu_ordinal)
                        && row.sequence == *sequence,
                    "invalid PSP service coordinate"
                );
                row.verify(
                    ring,
                    samples,
                    plan,
                    &mut consumed,
                    first_cpu.context("missing PSP CPU opening")?,
                )?;
                *sequence = sequence.checked_add(1).context("PSP event overflow")?;
                tick = Some(e.clock.tick);
                // Epoch belongs to the launch. Hash the same guest coordinates across independent launches.
                row.epoch = 0;
                let semantic = serde_json::to_vec(&(frame, e.clock.tick, row))?;
                for dest in std::iter::once(&mut stream).chain(campaign.as_deref_mut()) {
                    dest.update((semantic.len() as u64).to_le_bytes());
                    dest.update(&semantic);
                }
            }
            _ => anyhow::bail!("unexpected PSP controller class"),
        }
    }
    ensure!(
        phase == 0
            && closed
            && frame == m.scope.f_end
            && plan.is_none_or(|p| p.entries.len() == consumed)
            && bytes == member.bytes
            && hex::encode(raw_hash.finalize()) == member.sha256,
        "incomplete PSP controller interval"
    );
    let (first_event, start) = first.context("missing PSP opening counters")?;
    let (end_event, end) = next.context("missing PSP closing counters")?;
    let (ordinal, opening_tick) = first_cpu.context("missing PSP CPU opening")?;
    Ok(Receipt {
        format: "emucap-psp-controller-1",
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: CLOCK,
        clock_epoch: ep.context("missing PSP epoch")?,
        opening_tick,
        closing_tick: seal_tick.context("missing PSP seal")?,
        opening_native_count: start,
        closing_native_count: end,
        polls: end - start,
        replayed: consumed as u64,
        maple_pending: None,
        wii_acl: None,
        gc_si: None,
        psp_controller: Some(Interval {
            first_event,
            end_event,
            copies: (end_event - first_event) - (end - start),
        }),
        expected_replay_sha256: expected,
        declared_poll_replay_sha256: plan
            .map(|p| serde_json::to_vec(p).map(|v| hex::encode(Sha256::digest(v))))
            .transpose()?,
        input_stream_sha256: Some(hex::encode(stream.finalize())),
        first_cpu_ordinal: Some(ordinal),
        end_cpu_ordinal_exclusive: cpu,
        instruction_trace: None,
        latch_stream_sha256: None,
        p1_stream_sha256: None,
        joybus_stream_sha256: None,
        joybus_replay_span: None,
        md_transactions: None,
        nes_port_topology: None,
        pce_controller: None,
        poll_context: None,
    })
}

#[cfg(test)]
#[path = "psp_controller_receipt_tests.rs"]
mod tests;
