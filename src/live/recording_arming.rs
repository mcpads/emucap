use super::*;

pub(super) fn resolve_event_arming(
    capability: &RecordingCapability,
    selected: &[crate::bundle::recording_manifest::EventClassIdentity],
    request: &RecordWindowRequest,
) -> Result<Vec<EventClassArming>, RecordingError> {
    if request.warmup_frames == 0 && request.start_on.is_none() {
        if !request.event_arming_overrides.is_empty() {
            return Err(RecordingError::Invalid(
                "event_arming_overrides require warmup_frames".into(),
            ));
        }
        return Ok(Vec::new());
    }
    if request.start_on.is_some() && !request.event_arming_overrides.is_empty() {
        return Err(RecordingError::Invalid(
            "event_arming_overrides cannot be combined with start_on".into(),
        ));
    }
    let warmup = capability.warmup.as_ref().ok_or_else(|| {
        RecordingError::Unavailable(
            "the current runtime does not advertise recording warmup".into(),
        )
    })?;
    let selected_ids = selected
        .iter()
        .map(|identity| identity.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut overrides = std::collections::BTreeMap::new();
    for requested in &request.event_arming_overrides {
        if !selected_ids.contains(requested.id.as_str()) {
            return Err(RecordingError::Invalid(format!(
                "event arming override {} must select a recorded class",
                requested.id
            )));
        }
        if overrides
            .insert(requested.id.as_str(), requested.scope)
            .is_some()
        {
            return Err(RecordingError::Invalid(format!(
                "duplicate event arming override {}",
                requested.id
            )));
        }
        let advertised = warmup
            .selectable_event_scopes
            .iter()
            .find(|entry| entry.id == requested.id)
            .ok_or_else(|| {
                RecordingError::Unavailable(format!(
                    "event class {} does not advertise selectable warmup scopes",
                    requested.id
                ))
            })?;
        if !advertised.scopes.contains(&requested.scope) {
            return Err(RecordingError::Unavailable(format!(
                "event class {} does not advertise scope {:?}",
                requested.id, requested.scope
            )));
        }
    }
    Ok(selected
        .iter()
        .map(|identity| EventClassArming {
            id: identity.id.clone(),
            scope: overrides
                .get(identity.id.as_str())
                .copied()
                .unwrap_or_else(|| {
                    if warmup.transaction_event_classes.contains(&identity.id) {
                        EventArmingScope::Transaction
                    } else {
                        EventArmingScope::Observation
                    }
                }),
        })
        .collect())
}

pub(super) fn validate_start_request(
    capability: &RecordingCapability,
    event_classes: &[crate::bundle::recording_manifest::EventClassIdentity],
    request: &RecordWindowRequest,
) -> Result<(), RecordingError> {
    let Some(start) = &request.start_on else {
        if !request.initial_snapshots.is_empty() {
            return Err(RecordingError::Invalid(
                "initial snapshots require an event-aligned start_on condition".into(),
            ));
        }
        return Ok(());
    };
    if capability.event_order
        != Some(super::super::recording_capability::RecordingEventOrder::GuestEmission)
    {
        return Err(RecordingError::Unavailable(
            "event-aligned start requires guest_emission order".into(),
        ));
    }
    let event = capability
        .event_classes
        .iter()
        .find(|event| event.id == start.event_class)
        .ok_or_else(|| {
            RecordingError::Unavailable(format!(
                "start event class {} is not advertised",
                start.event_class
            ))
        })?;
    if !event.exact
        || !event.startable
        || !event_classes
            .iter()
            .any(|identity| identity.id == start.event_class)
    {
        return Err(RecordingError::Invalid(
            "start event class must be selected, exact, and startable".into(),
        ));
    }
    Ok(())
}
