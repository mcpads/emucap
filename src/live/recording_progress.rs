use super::link::{LinkError, WorkingProgress, WorkingProgressPhase};
use crate::bundle::recording_manifest::RecordingLimits;

pub(super) struct ProgressState<'a> {
    capture_id: &'a str,
    limits: &'a RecordingLimits,
    next_sequence: u64,
    last_frame: Option<u64>,
    last_completed_frames: Option<u64>,
    last_events: u64,
    last_bytes: u64,
    requested_frames: u64,
    require_explicit_frames: bool,
    last_phase: Option<WorkingProgressPhase>,
    pub(super) saved_frame: Option<u64>,
}

impl<'a> ProgressState<'a> {
    pub(super) fn new(
        capture_id: &'a str,
        limits: &'a RecordingLimits,
        requested_frames: u64,
        require_explicit_frames: bool,
    ) -> Self {
        Self {
            capture_id,
            limits,
            next_sequence: 0,
            last_frame: None,
            last_completed_frames: None,
            last_events: 0,
            last_bytes: 0,
            requested_frames,
            require_explicit_frames,
            last_phase: None,
            saved_frame: None,
        }
    }

    pub(super) fn validate(
        &mut self,
        progress: &WorkingProgress,
    ) -> Result<Option<u64>, LinkError> {
        use WorkingProgressPhase::{Recording, Restoring};
        // A pre-restore heartbeat belongs to the old guest timeline. The first
        // recording heartbeat moves to the exact frame declared in the verified save.
        let restored = self.last_phase == Some(Restoring) && progress.phase == Some(Recording);
        let at_saved_frame = self
            .saved_frame
            .zip(progress.frames)
            .and_then(|(base, completed)| base.checked_add(completed))
            == Some(progress.frame);
        let invalid_preparation = progress.phase == Some(Restoring)
            && (self.saved_frame.is_none()
                || progress.frames != Some(0)
                || progress.events != 0
                || progress.bytes != 0);
        let invalid_recording_frame =
            self.saved_frame.is_some() && progress.phase == Some(Recording) && !at_saved_frame;
        if progress.capture_id != self.capture_id
            || progress.sequence != self.next_sequence
            || invalid_preparation
            || invalid_recording_frame
            || !restored
                && self
                    .last_frame
                    .is_some_and(|previous| progress.frame < previous)
            || self.require_explicit_frames && progress.frames.is_none()
            || self.last_completed_frames.is_some() && progress.frames.is_none()
            || progress
                .frames
                .is_some_and(|frames| frames > self.requested_frames)
            || matches!(
                (self.last_completed_frames, progress.frames),
                (Some(previous), Some(current)) if current < previous
            )
            || progress.events < self.last_events
            || progress.bytes < self.last_bytes
            || progress.events > self.limits.max_events
            || progress.bytes > self.limits.max_bytes
            || !phase_transition_is_valid(self.last_phase, progress.phase)
        {
            return Err(LinkError::Protocol(
                "recording progress identity, sequence, or bounds mismatch".into(),
            ));
        }
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.last_frame = Some(progress.frame);
        if progress.frames.is_some() {
            self.last_completed_frames = progress.frames;
        }
        self.last_events = progress.events;
        self.last_bytes = progress.bytes;
        self.last_phase = progress.phase;
        Ok(if restored { self.saved_frame } else { None })
    }
}

fn phase_transition_is_valid(
    previous: Option<WorkingProgressPhase>,
    current: Option<WorkingProgressPhase>,
) -> bool {
    use WorkingProgressPhase::{Aligning, Recording, Restoring, Warming};
    matches!(
        (previous, current),
        (None, _)
            | (Some(Restoring), Some(Restoring | Recording))
            | (Some(Warming), Some(Warming | Aligning | Recording))
            | (Some(Aligning), Some(Aligning | Recording))
            | (Some(Recording), Some(Recording))
    )
}
