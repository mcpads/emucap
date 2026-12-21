use serde::Deserialize;
use serde_json::Value;

use super::capture_capsule::{CaptureCapsuleRepository, CaptureState, CaptureTerminalSummary};
use super::recording::{terminal_summary, RecordWindowResult, RecordingError};
use crate::bundle::error::PublishError;
use crate::bundle::publish::{PublishedRecording, RecordingStaging};
use crate::bundle::recording::{ProducerTerminalReport, RecordingValidationInput};
use crate::bundle::recording_manifest::{
    CleanupFacts, CleanupState, EventClassTerminalFacts, EventStopFacts, ExecutionOutcome,
    FinalExecutionState, Integrity, LossFacts, ObservationStartFacts, OperationOutcome,
    PublicationOutcome, RecordingCounters, RecordingOrigin, RecordingRequest,
};

/// A failed sink can leave fewer events than the producer counted. Keep the
/// original failure alongside the validation error without changing either count.
pub(super) fn failed_publication(
    report: &ProducerTerminalReport,
    source: PublishError,
) -> (CaptureTerminalSummary, RecordingError) {
    let (detail, error) = match report.reason.as_deref().map(str::trim) {
        Some(reason)
            if report.operation_outcome != OperationOutcome::Completed && !reason.is_empty() =>
        {
            let error = RecordingError::PublishAfterFailure {
                reason: reason.to_owned(),
                source,
            };
            (error.to_string(), error)
        }
        _ => (source.to_string(), RecordingError::Publish(source)),
    };
    let mut terminal =
        terminal_summary(report, PublicationOutcome::Failed, None, None, Some(detail));
    terminal.integrity = Integrity::Unverifiable;
    (terminal, error)
}

/// A status observation can establish cleanup for an abandoned capture. Class
/// counts and anchors belong to stream validation, so check their wire types
/// without turning them into evidence for a stream we have not verified.
pub(super) fn recovery_summary(
    mut last: serde_json::Map<String, Value>,
) -> serde_json::Result<CaptureTerminalSummary> {
    last.remove("capture_id"); // Already matched to the current capsule.
    if let Some(classes) = last.remove("event_classes") {
        serde_json::from_value::<Vec<EventClassTerminalFacts>>(classes)?;
    }
    if let Some(start) = last.remove("observation_start") {
        serde_json::from_value::<Option<ObservationStartFacts>>(start)?;
    }
    // Only Core can supply a verified destination and publication result.
    last.remove("bundle_path");
    last.remove("manifest_sha256");
    last.insert("publication".into(), serde_json::json!("failed"));
    serde_json::from_value(Value::Object(last))
}

pub(super) fn finish_published(
    repository: &CaptureCapsuleRepository,
    capture_id: &str,
    published: PublishedRecording,
    obj_transport: Option<super::snes_obj::ObjTransport>,
) -> Result<RecordWindowResult, RecordingError> {
    let manifest = &published.manifest;
    let terminal = CaptureTerminalSummary {
        operation_outcome: manifest.terminal.operation_outcome,
        execution_outcome: manifest.terminal.execution_outcome,
        integrity: manifest.terminal.integrity,
        publication: PublicationOutcome::Published,
        final_execution_state: manifest.terminal.final_execution_state,
        final_frame: manifest.terminal.final_frame,
        counters: manifest.counters.clone(),
        cleanup: manifest.cleanup.clone(),
        stop_event: manifest.terminal.stop_event.clone(),
        bundle_path: Some(published.bundle_path.display().to_string()),
        manifest_sha256: Some(published.manifest_sha256.clone()),
        reason: manifest.terminal.reason.clone(),
    };
    repository.transition(
        capture_id,
        CaptureState::Finalizing,
        CaptureState::Published,
        Some(terminal),
    )?;
    Ok(RecordWindowResult {
        obj_transport,
        capture_id: capture_id.into(),
        operation_outcome: manifest.terminal.operation_outcome,
        execution_outcome: manifest.terminal.execution_outcome,
        integrity: manifest.terminal.integrity,
        bundle_path: published.bundle_path.display().to_string(),
        manifest_sha256: published.manifest_sha256,
        frames: manifest.counters.frames,
        events: manifest.counters.events,
        bytes: manifest.counters.bytes,
        dropped: manifest.loss.dropped,
        final_execution_state: manifest.terminal.final_execution_state,
        cleanup: manifest.cleanup.clone(),
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireTerminal {
    status: String,
    capture_id: String,
    operation_outcome: OperationOutcome,
    execution_outcome: ExecutionOutcome,
    integrity: Integrity,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    f_origin: Option<u64>,
    f_start: u64,
    f_end: u64,
    final_frame: u64,
    frames: u64,
    events: u64,
    bytes: u64,
    physical_bytes: u64,
    dropped: u64,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    first_sequence_gap: Option<u64>,
    wall_ms: u64,
    final_execution_state: FinalExecutionState,
    cleanup: CleanupFacts,
    #[serde(default)]
    stop_event: Option<EventStopFacts>,
    #[serde(default)]
    event_classes: Vec<EventClassTerminalFacts>,
    #[serde(default)]
    observation_start: Option<ObservationStartFacts>,
}

pub(crate) fn terminal_validation(
    capture_id: &str,
    origin: RecordingOrigin,
    request: &RecordingRequest,
    require_class_accounting: bool,
    value: Value,
) -> Result<RecordingValidationInput, RecordingError> {
    let terminal: WireTerminal = serde_json::from_value(value)
        .map_err(|error| RecordingError::Terminal(error.to_string()))?;
    let f_origin = terminal.f_origin.unwrap_or(terminal.f_start);
    let expected_f_start = f_origin
        .checked_add(request.warmup_frames)
        .ok_or_else(|| RecordingError::Terminal("terminal warmup scope overflow".into()))?;
    let maximum_f_end = terminal
        .f_start
        .checked_add(request.frames)
        .ok_or_else(|| RecordingError::Terminal("terminal frame scope overflow".into()))?;
    let actual_frames = terminal.f_end.saturating_sub(terminal.f_start);
    let scope_matches_outcome = match terminal.execution_outcome {
        ExecutionOutcome::TargetReached => terminal.f_end == maximum_f_end,
        ExecutionOutcome::EventStop => {
            request.stop_on.is_some()
                && actual_frames > 0
                && terminal.f_end <= maximum_f_end
                && terminal.stop_event.is_some()
        }
        _ => terminal.f_end <= maximum_f_end,
    };
    if terminal.capture_id != capture_id
        || !matches!(
            terminal.status.as_str(),
            "completed" | "failed" | "interrupted"
        )
        || terminal.f_end < f_origin
        || terminal.f_start != expected_f_start
        || (request.warmup_frames == 0
            && terminal
                .f_origin
                .is_some_and(|origin| origin != terminal.f_start))
        || (request.warmup_frames > 0 && terminal.f_origin.is_none())
        || terminal.frames != actual_frames
        || !scope_matches_outcome
        || terminal.events > request.limits.max_events
        || terminal.physical_bytes > request.limits.max_bytes
        || terminal.bytes > terminal.physical_bytes
        || terminal.wall_ms > request.limits.max_host_ms
        || (require_class_accounting && terminal.event_classes.is_empty())
        || (terminal.status == "completed")
            != (terminal.operation_outcome == OperationOutcome::Completed)
    {
        return Err(RecordingError::Terminal(
            "terminal identity, scope, counters, or bounds mismatch".into(),
        ));
    }
    Ok(RecordingValidationInput {
        request: request.clone(),
        origin,
        f_start: terminal.f_start,
        f_end: terminal.f_end,
        observation_start: terminal.observation_start,
        terminal: ProducerTerminalReport {
            operation_outcome: terminal.operation_outcome,
            execution_outcome: terminal.execution_outcome,
            claimed_integrity: terminal.integrity,
            final_execution_state: terminal.final_execution_state,
            final_frame: terminal.final_frame,
            f_origin: terminal.f_origin,
            counters: RecordingCounters {
                frames: terminal.frames,
                events: terminal.events,
                bytes: terminal.bytes,
                dropped: terminal.dropped,
            },
            loss: LossFacts {
                dropped: terminal.dropped,
                truncated: terminal.truncated,
                first_sequence_gap: terminal.first_sequence_gap,
            },
            cleanup: terminal.cleanup,
            stop_event: terminal.stop_event,
            reason: terminal.reason,
            event_classes: terminal.event_classes,
        },
    })
}

/// A failed recording never enters readout. Keep the transport or producer
/// failure when quarantining its staging directory.
pub(super) fn terminal_readout_error(
    wire_error: Option<crate::live::link::LinkError>,
    validation: &RecordingValidationInput,
    saw_frame: bool,
) -> Option<RecordingError> {
    if let Some(error) = wire_error {
        return Some(RecordingError::Link(error));
    }
    let terminal = &validation.terminal;
    if validation.f_start < validation.f_end
        && saw_frame
        && terminal.operation_outcome == OperationOutcome::Completed
        && terminal.claimed_integrity == Integrity::Complete
        && terminal.final_execution_state == FinalExecutionState::Frozen
    {
        return None;
    }
    let boundary = "recording did not reach a complete frozen terminal boundary";
    Some(RecordingError::Snapshot(
        match terminal.reason.as_deref().filter(|s| !s.is_empty()) {
            Some(reason) => format!("{boundary}: {reason}"),
            None => boundary.into(),
        },
    ))
}

pub(crate) fn terminalize_setup_failure(
    repository: &CaptureCapsuleRepository,
    capture_id: &str,
    state: CaptureState,
    staging: &mut Option<RecordingStaging>,
    reason: String,
) -> Result<(), RecordingError> {
    let terminal = CaptureTerminalSummary {
        operation_outcome: OperationOutcome::Failed,
        execution_outcome: ExecutionOutcome::AdapterError,
        integrity: Integrity::Unverifiable,
        publication: PublicationOutcome::Failed,
        final_execution_state: FinalExecutionState::Unknown,
        final_frame: 0,
        counters: RecordingCounters {
            frames: 0,
            events: 0,
            bytes: 0,
            dropped: 0,
        },
        cleanup: CleanupFacts {
            hooks: CleanupState::NotAcquired,
            transient_input: CleanupState::NotAcquired,
            sink: CleanupState::NotAcquired,
        },
        stop_event: None,
        bundle_path: None,
        manifest_sha256: None,
        reason: Some(reason),
    };
    repository.transition(
        capture_id,
        state,
        CaptureState::PublicationFailed,
        Some(terminal),
    )?;
    if let Some(staging) = staging.take() {
        let _ = staging.quarantine();
    }
    Ok(())
}
