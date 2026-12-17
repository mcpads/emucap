use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::recording_manifest::{
    EventClassFilter, EventClassIdentity, EventFilterTerm, EventStopCondition, EventStopFacts,
    FrameInterval, ObservationStartFacts, RecordingLimits, MAX_EVENT_FILTER_TERMS,
};
use crate::event_contracts::{
    ClockOrder, EventContract, EventContractError, EventContractRegistry, FrameRelation,
    PayloadKind, PayloadValueType,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventEnvelope {
    pub sequence: u64,
    pub class: String,
    pub contract_sha256: String,
    pub clock: ClockPoint,
    pub frame: u64,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClockPoint {
    pub domain: String,
    pub tick: u64,
}

#[derive(Debug, Clone)]
pub struct EventValidationSpec {
    pub f_start: u64,
    pub f_end: u64,
    pub observation_start: u64,
    pub class_intervals: BTreeMap<String, FrameInterval>,
    pub event_classes: Vec<EventClassIdentity>,
    pub event_filters: Vec<EventClassFilter>,
    pub limits: RecordingLimits,
    pub stop_on: Option<EventStopCondition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamCompleteness {
    Complete,
    Prefix,
    PartialFinalLine,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventStreamReport {
    pub sha256: String,
    pub physical_bytes: u64,
    pub complete_bytes: u64,
    pub records: u64,
    pub first_sequence: Option<u64>,
    pub last_sequence: Option<u64>,
    pub(super) saved_block_rows: u64,
    pub first_save_dispatch: Option<EventEnvelope>,
    pub(super) last_mesen_save_dispatch: Option<(u64, u64)>,
    pub(super) save_fences: Vec<EventEnvelope>,
    pub frame_boundary_records: u64,
    pub frame_completed_records: u64,
    pub class_counts: BTreeMap<String, u64>,
    pub stop_event: Option<EventStopFacts>,
    pub completeness: StreamCompleteness,
}

#[derive(Debug, thiserror::Error)]
pub enum EventValidationError {
    #[error("GameCube SI publication proof failed: {0}")]
    GcSi(String),
    #[error("invalid Xbox XID report stream: {0}")]
    XboxXid(String),
    #[error("invalid OPNA joystick read stream: {0}")]
    OpnaRead(String),
    #[error("invalid EE/SIO2 response interval: {0}")]
    Ps2Sio2(String),
    #[error("invalid Maple publication stream: {0}")]
    DcMaple(String),
    #[error("invalid Wii IOS delivery evidence: {0}")]
    WiiAcl(String),
    #[error("event stream I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("event contract is invalid: {0}")]
    Contract(#[from] EventContractError),
    #[error("event line {line} exceeds limit {limit}")]
    LineLimit { line: u64, limit: u64 },
    #[error("event stream exceeds byte limit {0}")]
    ByteLimit(u64),
    #[error("event stream exceeds event limit {0}")]
    EventLimit(u64),
    #[error("event line {line} is invalid JSON: {source}")]
    Json {
        line: u64,
        source: serde_json::Error,
    },
    #[error("event sequence mismatch: expected {expected}, got {actual}")]
    Sequence { expected: u64, actual: u64 },
    #[error("event counter overflow")]
    CounterOverflow,
    #[error("event class was not selected: {0}")]
    UnselectedClass(String),
    #[error("event contract digest mismatch for {class}")]
    ContractDigest { class: String },
    #[error("event clock domain mismatch for {class}: expected {expected}, got {actual}")]
    ClockDomain {
        class: String,
        expected: String,
        actual: String,
    },
    #[error("event clock regressed in domain {domain}: previous {previous}, got {actual}")]
    ClockRegression {
        domain: String,
        previous: u64,
        actual: u64,
    },
    #[error("event frame {frame} is outside [{f_start},{f_end})")]
    FrameScope {
        frame: u64,
        f_start: u64,
        f_end: u64,
    },
    #[error("event frame/tick relation failed for {class}: frame {frame}, tick {tick}")]
    FrameRelation {
        class: String,
        frame: u64,
        tick: u64,
    },
    #[error("frame_boundary order mismatch: expected frame {expected}, got {actual}")]
    FrameBoundaryOrder { expected: u64, actual: u64 },
    #[error("frame_completed order mismatch: expected frame {expected}, got {actual}")]
    FrameCompletedOrder { expected: u64, actual: u64 },
    #[error("frame event order is invalid for frame {0}")]
    FrameEventOrder(u64),
    #[error("event stream continued after the requested stop event")]
    EventAfterStop,
    #[error("event stop condition is invalid: {0}")]
    StopCondition(String),
    #[error("event payload does not satisfy contract for {0}")]
    Payload(String),
    #[error("event filter for {class} is invalid: {reason}")]
    InvalidFilter { class: String, reason: String },
    #[error("event payload is outside the declared filter for {0}")]
    EventOutsideFilter(String),
    #[error("an observation event preceded the declared event-aligned start")]
    EventBeforeObservationStart,
    #[error("the declared event-aligned start does not match the event stream")]
    ObservationStartMismatch,
}

fn next_u64(value: u64) -> Result<u64, EventValidationError> {
    value
        .checked_add(1)
        .ok_or(EventValidationError::CounterOverflow)
}

fn payload_value<'a>(payload: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(payload, |value, part| value.get(part))
}

fn payload_leaf_paths(value: &Value, prefix: &str, paths: &mut BTreeSet<String>) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    for (name, value) in object {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        if value.is_object() {
            if !payload_leaf_paths(value, &path, paths) {
                return false;
            }
        } else if !paths.insert(path) {
            return false;
        }
    }
    true
}

fn validate_payload(contract: &EventContract, payload: &Value) -> bool {
    match contract.payload_kind {
        PayloadKind::EmptyObject => payload.as_object().is_some_and(|value| value.is_empty()),
        PayloadKind::Object => {
            let mut actual = BTreeSet::new();
            if !payload_leaf_paths(payload, "", &mut actual) {
                return false;
            }
            let expected: BTreeSet<_> = contract
                .payload_fields
                .iter()
                .map(|field| field.path.clone())
                .collect();
            if actual != expected {
                return false;
            }
            contract.payload_fields.iter().all(|field| {
                let Some(value) = payload_value(payload, &field.path) else {
                    return false;
                };
                match field.value_type {
                    PayloadValueType::U64 => value.as_u64().is_some_and(|number| {
                        number >= field.min.unwrap_or(0) && number <= field.max.unwrap_or(u64::MAX)
                    }),
                    PayloadValueType::Bool => value.is_boolean(),
                    PayloadValueType::HexBytes => value.as_str().is_some_and(|s| {
                        let bytes = (s.len() / 2) as u64;
                        s.len().is_multiple_of(2)
                            && bytes >= field.min.unwrap_or(0)
                            && field.max.is_some_and(|max| bytes <= max)
                            && s.bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    }),
                }
            })
        }
    }
}

fn update_total(total: &mut u64, amount: usize, limit: u64) -> Result<(), EventValidationError> {
    *total = total
        .checked_add(u64::try_from(amount).map_err(|_| EventValidationError::CounterOverflow)?)
        .ok_or(EventValidationError::CounterOverflow)?;
    if *total > limit {
        return Err(EventValidationError::ByteLimit(limit));
    }
    Ok(())
}

pub(super) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    line_number: u64,
    max_line_bytes: u64,
    max_bytes: u64,
    physical_bytes: &mut u64,
    hasher: &mut Sha256,
) -> Result<Option<(Vec<u8>, bool)>, EventValidationError> {
    let mut line = Vec::with_capacity(256);
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Ok(Some((line, false)))
            };
        }
        let take = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |position| position + 1);
        let new_line_len = u64::try_from(line.len())
            .ok()
            .and_then(|length| length.checked_add(u64::try_from(take).ok()?))
            .ok_or(EventValidationError::CounterOverflow)?;
        if new_line_len > max_line_bytes {
            return Err(EventValidationError::LineLimit {
                line: line_number,
                limit: max_line_bytes,
            });
        }
        update_total(physical_bytes, take, max_bytes)?;
        hasher.update(&available[..take]);
        line.extend_from_slice(&available[..take]);
        let complete = available[take - 1] == b'\n';
        reader.consume(take);
        if complete {
            return Ok(Some((line, true)));
        }
    }
}

pub fn validate_event_stream(
    path: &Path,
    registry: &EventContractRegistry,
    spec: &EventValidationSpec,
) -> Result<EventStreamReport, EventValidationError> {
    validate_event_stream_at_start(
        crate::path_safety::open_regular_file_no_follow(path)?,
        registry,
        spec,
        None,
        &BTreeSet::new(),
        |_| Ok(()),
    )
}

pub(crate) fn validate_event_stream_at_start(
    events: impl std::io::Read,
    registry: &EventContractRegistry,
    spec: &EventValidationSpec,
    observation_anchor: Option<&ObservationStartFacts>,
    observation_classes: &BTreeSet<String>,
    mut observe: impl FnMut(&EventEnvelope) -> Result<(), EventValidationError>,
) -> Result<EventStreamReport, EventValidationError> {
    let selected: BTreeMap<_, _> = spec
        .event_classes
        .iter()
        .map(|identity| {
            registry
                .validate_identity(identity)
                .map(|contract| (identity.id.clone(), contract))
        })
        .collect::<Result<_, _>>()?;
    let selected_ids: BTreeSet<_> = selected.keys().cloned().collect();
    if selected_ids.is_empty() {
        return Err(EventValidationError::UnselectedClass("<none>".into()));
    }

    let mut filters = BTreeMap::new();
    for filter in &spec.event_filters {
        let contract = selected.get(&filter.event_class).ok_or_else(|| {
            EventValidationError::InvalidFilter {
                class: filter.event_class.clone(),
                reason: "event class is not selected".into(),
            }
        })?;
        if filter.terms.is_empty() || filter.terms.len() > MAX_EVENT_FILTER_TERMS {
            return Err(EventValidationError::InvalidFilter {
                class: filter.event_class.clone(),
                reason: format!("terms must contain 1..={MAX_EVENT_FILTER_TERMS} entries"),
            });
        }
        let mut paths = BTreeSet::new();
        for term in &filter.terms {
            if !paths.insert(term.path()) {
                return Err(EventValidationError::InvalidFilter {
                    class: filter.event_class.clone(),
                    reason: format!("duplicate field path {}", term.path()),
                });
            }
            match term {
                EventFilterTerm::U64Range {
                    path,
                    start,
                    length,
                } => {
                    let field = contract
                        .payload_fields
                        .iter()
                        .find(|field| field.path == *path);
                    let end = start.checked_add(*length);
                    let valid = field.is_some_and(|field| {
                        field.value_type == PayloadValueType::U64
                            && *length > 0
                            && *start >= field.min.unwrap_or(0)
                            && end.is_some_and(|end| end - 1 <= field.max.unwrap_or(u64::MAX))
                    });
                    if !valid {
                        return Err(EventValidationError::InvalidFilter {
                            class: filter.event_class.clone(),
                            reason: format!("u64_range for {path} is outside its payload contract"),
                        });
                    }
                }
            }
        }
        if filters
            .insert(filter.event_class.as_str(), filter)
            .is_some()
        {
            return Err(EventValidationError::InvalidFilter {
                class: filter.event_class.clone(),
                reason: "duplicate class filter".into(),
            });
        }
    }

    if let Some(stop_on) = &spec.stop_on {
        if stop_on.occurrence == 0 || !selected_ids.contains(&stop_on.event_class) {
            return Err(EventValidationError::StopCondition(
                "class must be selected and occurrence must be positive".into(),
            ));
        }
    }

    let mut reader = BufReader::with_capacity(8192, events);
    let mut hasher = Sha256::new();
    let mut physical_bytes = 0_u64;
    let mut complete_bytes = 0_u64;
    let mut records = 0_u64;
    let mut expected_sequence = 0_u64;
    let mut first_sequence = None;
    let mut last_sequence = None;
    let mut clocks = BTreeMap::<String, u64>::new();
    let mut class_clocks = BTreeMap::<String, u64>::new();
    let mut first_save_dispatch = None;
    let track_nes_save = selected_ids.contains(super::nes_save_boundary::FENCE);
    let track_sms_save = selected_ids.contains(super::sms_save_boundary::FENCE);
    let mut last_mesen_save_dispatch = None;
    let mut save_fences = Vec::new();
    let track_dolphin_save = spec
        .event_classes
        .iter()
        .any(|c| c.id == super::dolphin_save_boundary::FENCE);
    let track_ee_save = selected_ids.contains(super::ps2_save_boundary::FENCE);
    let track_xbox_save = selected_ids.contains(super::xbox_save_boundary::FENCE);
    let mut saved_block_rows = 0u64;
    let mut class_counts = BTreeMap::<String, u64>::new();
    let mut observation_class_counts = BTreeMap::<String, u64>::new();
    let frame_boundary_interval = spec.class_intervals.get("frame_boundary");
    let frame_completed_interval = spec.class_intervals.get("frame_completed");
    let mut next_frame_boundary =
        frame_boundary_interval.map_or(spec.f_start, |scope| scope.f_start);
    let mut next_frame_completed =
        frame_completed_interval.map_or(spec.f_start, |scope| scope.f_start);
    let mut frame_boundary_records = 0_u64;
    let mut frame_completed_records = 0_u64;
    let mut stop_event = None;
    let mut observation_start_matched = observation_anchor.is_none();
    let mut completeness = StreamCompleteness::Prefix;
    let mut line_number = 1_u64;

    while let Some((line, newline)) = read_bounded_line(
        &mut reader,
        line_number,
        spec.limits.max_line_bytes,
        spec.limits.max_bytes,
        &mut physical_bytes,
        &mut hasher,
    )? {
        if stop_event.is_some() {
            return Err(EventValidationError::EventAfterStop);
        }
        if !newline {
            completeness = StreamCompleteness::PartialFinalLine;
            break;
        }
        let event: EventEnvelope =
            serde_json::from_slice(&line).map_err(|source| EventValidationError::Json {
                line: line_number,
                source,
            })?;
        if let Some(start) = observation_anchor {
            if event.sequence < start.sequence && observation_classes.contains(&event.class) {
                return Err(EventValidationError::EventBeforeObservationStart);
            }
            if event.sequence == start.sequence {
                if event.class != start.event_class
                    || event.contract_sha256 != start.contract_sha256
                    || event.frame != start.frame
                    || event.clock.domain != start.clock_domain
                    || event.clock.tick != start.clock_tick
                    || !observation_classes.contains(&event.class)
                {
                    return Err(EventValidationError::ObservationStartMismatch);
                }
                observation_start_matched = true;
            } else if event.sequence > start.sequence && !observation_start_matched {
                return Err(EventValidationError::ObservationStartMismatch);
            }
        }
        if event.sequence != expected_sequence {
            return Err(EventValidationError::Sequence {
                expected: expected_sequence,
                actual: event.sequence,
            });
        }
        expected_sequence = next_u64(expected_sequence)?;
        records = next_u64(records)?;
        if records > spec.limits.max_events {
            return Err(EventValidationError::EventLimit(spec.limits.max_events));
        }
        complete_bytes = complete_bytes
            .checked_add(
                u64::try_from(line.len()).map_err(|_| EventValidationError::CounterOverflow)?,
            )
            .ok_or(EventValidationError::CounterOverflow)?;
        first_sequence.get_or_insert(event.sequence);
        last_sequence = Some(event.sequence);

        let contract = selected
            .get(&event.class)
            .ok_or_else(|| EventValidationError::UnselectedClass(event.class.clone()))?;
        if event.contract_sha256 != contract.contract_sha256 {
            return Err(EventValidationError::ContractDigest { class: event.class });
        }
        if event.clock.domain != contract.clock_domain {
            return Err(EventValidationError::ClockDomain {
                class: event.class,
                expected: contract.clock_domain.clone(),
                actual: event.clock.domain,
            });
        }
        let interval = spec.class_intervals.get(&event.class);
        let class_f_start = interval.map_or(spec.f_start, |scope| scope.f_start);
        let class_f_end = interval.map_or(spec.f_end, |scope| scope.f_end);
        if event.frame < class_f_start || event.frame >= class_f_end {
            return Err(EventValidationError::FrameScope {
                frame: event.frame,
                f_start: class_f_start,
                f_end: class_f_end,
            });
        }
        let relation_valid = match contract.frame_relation {
            FrameRelation::Tick => event.frame == event.clock.tick,
            FrameRelation::PreviousTick => event
                .frame
                .checked_add(1)
                .is_some_and(|tick| tick == event.clock.tick),
            FrameRelation::Independent => true,
        };
        if !relation_valid {
            return Err(EventValidationError::FrameRelation {
                class: event.class,
                frame: event.frame,
                tick: event.clock.tick,
            });
        }
        if let Some(previous) = clocks.insert(event.clock.domain.clone(), event.clock.tick) {
            if event.clock.tick < previous {
                return Err(EventValidationError::ClockRegression {
                    domain: event.clock.domain,
                    previous,
                    actual: event.clock.tick,
                });
            }
        }
        if let Some(previous) = class_clocks.insert(event.class.clone(), event.clock.tick) {
            let valid = match contract.clock_order {
                ClockOrder::Strict => event.clock.tick > previous,
                ClockOrder::Nondecreasing => event.clock.tick >= previous,
            };
            if !valid {
                return Err(EventValidationError::ClockRegression {
                    domain: format!("{}:{}", event.clock.domain, event.class),
                    previous,
                    actual: event.clock.tick,
                });
            }
        }
        if !validate_payload(contract, &event.payload) {
            return Err(EventValidationError::Payload(event.class));
        }
        if filters.get(event.class.as_str()).is_some_and(|filter| {
            !filter.terms.iter().all(|term| match term {
                EventFilterTerm::U64Range {
                    path,
                    start,
                    length,
                } => {
                    let end = start
                        .checked_add(*length)
                        .expect("event filters were validated before stream traversal");
                    payload_value(&event.payload, path)
                        .and_then(Value::as_u64)
                        .is_some_and(|value| value >= *start && value < end)
                }
            })
        }) {
            return Err(EventValidationError::EventOutsideFilter(event.class));
        }
        if contract.id == "frame_boundary" {
            if event.frame != next_frame_boundary {
                return Err(EventValidationError::FrameBoundaryOrder {
                    expected: next_frame_boundary,
                    actual: event.frame,
                });
            }
            if selected_ids.contains("frame_completed")
                && event.frame > class_f_start
                && next_frame_completed < event.frame
            {
                return Err(EventValidationError::FrameEventOrder(event.frame));
            }
            next_frame_boundary = next_u64(next_frame_boundary)?;
            frame_boundary_records = next_u64(frame_boundary_records)?;
        } else if contract.id == "frame_completed" {
            if event.frame != next_frame_completed {
                return Err(EventValidationError::FrameCompletedOrder {
                    expected: next_frame_completed,
                    actual: event.frame,
                });
            }
            if next_frame_boundary <= event.frame {
                return Err(EventValidationError::FrameEventOrder(event.frame));
            }
            next_frame_completed = next_u64(next_frame_completed)?;
            frame_completed_records = next_u64(frame_completed_records)?;
        }
        if matches!(
            event.class.as_str(),
            super::md_save_boundary::FENCE
                | super::gba_save_boundary::FENCE
                | super::gb_save_boundary::FENCE
                | super::sms_save_boundary::FENCE
                | super::nes_save_boundary::FENCE
                | super::np2kai_save_boundary::NATIVE_PROFILE_FENCE
                | super::flycast_save_boundary::FENCE
                | super::ps2_save_boundary::FENCE
                | super::xbox_save_boundary::FENCE
                | super::dolphin_save_boundary::FENCE
                | super::neogeo_save_boundary::FENCE
                | super::psp_save_boundary::FENCE
                | super::saturn_save_boundary::FENCE
                | super::pcfx_save_boundary::FENCE
                | super::psx_save_boundary::FENCE
                | super::ngp_saved_state::FENCE
                | super::wswan_save_boundary::FENCE
                | super::pce_save_boundary::FENCE
                | super::nds_save_boundary::FENCE
                | super::msx_save_boundary::FENCE
        ) && save_fences.len() < 2
        {
            save_fences.push(event.clone());
        }
        if matches!(
            event.class.as_str(),
            "snes_cpu_dispatch"
                | "n64_r4300_instruction"
                | super::md_save_boundary::INSTRUCTION
                | super::gba_save_boundary::INSTRUCTION
                | super::gb_save_boundary::INSTRUCTION
                | super::sms_save_boundary::OP
                | super::nes_save_boundary::INSTRUCTION
                | super::np2kai_save_boundary::CPU
                | super::flycast_save_boundary::CPU
                | super::saturn_save_boundary::CPU
                | super::pcfx_save_boundary::CPU
                | super::neogeo_save_boundary::CPU
                | super::psp_save_boundary::CPU
                | "psx_cpu_instruction"
                | "ngp_cpu_instruction"
                | super::mednafen_fetch::WS_CLASS
                | super::pce_save_boundary::INSTRUCTION
                | super::nds_save_boundary::OP
                | super::msx_save_boundary::INSTRUCTION
        ) && first_save_dispatch.is_none()
        {
            first_save_dispatch = Some(event.clone());
        }
        if (track_nes_save && event.class == super::nes_save_boundary::INSTRUCTION)
            || (track_sms_save && event.class == super::sms_save_boundary::OP)
        {
            last_mesen_save_dispatch = event.payload["pc"]
                .as_u64()
                .map(|pc| (pc, event.clock.tick));
        }
        if (track_dolphin_save && event.class == super::dolphin_save_boundary::CPU)
            || (track_ee_save && event.class == super::ps2_save_boundary::CPU)
            || (track_xbox_save && event.class == super::xbox_save_boundary::CPU)
        {
            if first_save_dispatch.is_none() {
                first_save_dispatch = Some(event.clone());
            }
            saved_block_rows = saved_block_rows
                .checked_add(event.payload["rows"].as_u64().unwrap_or_default())
                .ok_or(EventValidationError::CounterOverflow)?;
        }
        observe(&event)?;
        let occurrence = class_counts.entry(event.class.clone()).or_insert(0);
        *occurrence = next_u64(*occurrence)?;
        let observation_started = observation_anchor
            .map_or(event.frame >= spec.observation_start, |start| {
                event.sequence >= start.sequence
            });
        let stop_occurrence = if observation_started {
            let count = observation_class_counts
                .entry(event.class.clone())
                .or_insert(0);
            *count = next_u64(*count)?;
            Some(*count)
        } else {
            None
        };
        if stop_occurrence.is_some_and(|occurrence| {
            spec.stop_on.as_ref().is_some_and(|condition| {
                condition.event_class == event.class && condition.occurrence == occurrence
            })
        }) {
            let occurrence = stop_occurrence.expect("matched observation occurrence");
            stop_event = Some(EventStopFacts {
                sequence: event.sequence,
                event_class: event.class,
                clock_domain: event.clock.domain,
                clock_tick: event.clock.tick,
                frame: event.frame,
                occurrence,
            });
        }
        line_number = next_u64(line_number)?;
    }

    if !observation_start_matched {
        return Err(EventValidationError::ObservationStartMismatch);
    }

    let boundary_end = frame_boundary_interval.map_or(spec.f_end, |scope| scope.f_end);
    let completed_end = frame_completed_interval.map_or(spec.f_end, |scope| scope.f_end);
    let completed_frame_coverage = !selected_ids.contains("frame_completed")
        || next_frame_completed == completed_end
        || stop_event.as_ref().is_some_and(|event| {
            event.frame.checked_add(1) == Some(completed_end) && next_frame_completed == event.frame
        });
    if completeness != StreamCompleteness::PartialFinalLine
        && selected_ids.contains("frame_boundary")
        && next_frame_boundary == boundary_end
        && completed_frame_coverage
    {
        completeness = StreamCompleteness::Complete;
    }

    Ok(EventStreamReport {
        saved_block_rows,
        first_save_dispatch,
        last_mesen_save_dispatch,
        save_fences,
        sha256: hex::encode(hasher.finalize()),
        physical_bytes,
        complete_bytes,
        records,
        first_sequence,
        last_sequence,
        frame_boundary_records,
        frame_completed_records,
        class_counts,
        stop_event,
        completeness,
    })
}
