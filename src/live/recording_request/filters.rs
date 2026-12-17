use super::{EventClassFilter, RecordingCapability, RecordingError};
use crate::bundle::recording_manifest::{EventFilterTerm, MAX_EVENT_FILTER_TERMS};
use crate::live::recording_capability::RecordingEventFilterKind;
use std::collections::BTreeSet;

pub(super) fn validate_event_filters(
    capability: &RecordingCapability,
    selected: &[crate::bundle::recording_manifest::EventClassIdentity],
    requested: &[EventClassFilter],
) -> Result<Vec<EventClassFilter>, RecordingError> {
    let mut classes = BTreeSet::new();
    let mut filters = Vec::with_capacity(requested.len());
    for filter in requested {
        if !classes.insert(filter.event_class.as_str()) {
            return Err(RecordingError::Invalid(format!(
                "duplicate event filter for {}",
                filter.event_class
            )));
        }
        if !selected
            .iter()
            .any(|identity| identity.id == filter.event_class)
        {
            return Err(RecordingError::Invalid(format!(
                "filtered event class {} must be selected",
                filter.event_class
            )));
        }
        if filter.terms.is_empty() || filter.terms.len() > MAX_EVENT_FILTER_TERMS {
            return Err(RecordingError::Invalid(format!(
                "event filter for {} must contain 1..={} terms",
                filter.event_class, MAX_EVENT_FILTER_TERMS
            )));
        }
        let event = capability
            .event_classes
            .iter()
            .find(|event| event.id == filter.event_class)
            .expect("selected event class was resolved from this capability");
        let mut paths = BTreeSet::new();
        let mut terms = filter.terms.clone();
        for term in &terms {
            if !paths.insert(term.path()) {
                return Err(RecordingError::Invalid(format!(
                    "duplicate event filter path {} for {}",
                    term.path(),
                    filter.event_class
                )));
            }
            match term {
                EventFilterTerm::U64Range {
                    path,
                    start,
                    length,
                } => {
                    let field = event
                        .filterable_fields
                        .iter()
                        .find(|field| {
                            field.path == *path && field.kind == RecordingEventFilterKind::U64Range
                        })
                        .ok_or_else(|| {
                            RecordingError::Unavailable(format!(
                                "event class {} does not advertise u64_range filtering for {}",
                                filter.event_class, path
                            ))
                        })?;
                    let end = start.checked_add(*length).ok_or_else(|| {
                        RecordingError::Invalid(format!(
                            "event filter range for {}.{} overflows",
                            filter.event_class, path
                        ))
                    })?;
                    if *length == 0 || *start < field.min || end - 1 > field.max {
                        return Err(RecordingError::Invalid(format!(
                            "event filter range for {}.{} is outside {}..={}",
                            filter.event_class, path, field.min, field.max
                        )));
                    }
                }
            }
        }
        terms.sort_by(|left, right| left.path().cmp(right.path()));
        filters.push(EventClassFilter {
            event_class: filter.event_class.clone(),
            terms,
        });
    }
    filters.sort_by(|left, right| left.event_class.cmp(&right.event_class));
    Ok(filters)
}
