//! Host-side continuity observation for emulator links.
//!
//! `ObservedLink` records only facts seen while forwarding real tool calls. It deliberately adds no
//! heartbeat: an idle or frozen emulator is not a failure. The durable `link.json` lets a replacement
//! MCP report the last trustworthy status after the socket has timed out or disconnected.

use std::io;

use serde_json::Value;

use super::link::{
    Capabilities, EmulatorIdentity, EmulatorLink, LinkError, ProgressCallControl, ProgressObserver,
};
use super::runtime::{
    capture_process, control_session_key, process_state, CurrentManifest, LeaseRecord, LeaseState,
    LeaseView, LinkEdit, ProcessIdentity, ProcessState, RuntimeStore, TerminationRecord,
};

#[path = "continuity_observation.rs"]
mod observation;
#[path = "continuity_state.rs"]
mod state;
#[path = "continuity_temporal.rs"]
mod temporal;
pub use state::{
    ContinuitySnapshot, EvidenceContinuity, EvidenceState, ExecutionContinuity, ExecutionState,
    FailureObservation, LinkRecord, RuntimeBinding, RuntimeBindingState, RuntimeDiagnostic,
    TemporalOperation, TemporalState, TransportContinuity, TransportState,
};
use temporal::{quarantined, ResponsePublication, TemporalAdmission};

/// Common wrapper for direct and broker links. All durable writes are scoped to the current launch
/// generation; records from another launch id are read as stale evidence and never merged as active.
pub struct ObservedLink<L> {
    inner: L,
    store: RuntimeStore,
    control_key: Option<String>,
    holder: ProcessIdentity,
    current: Option<CurrentManifest>,
    admitted: Option<TemporalAdmission>,
    record: Option<LinkRecord>,
    live_record: Option<LinkRecord>,
    runtime_binding: RuntimeBinding,
    adapter_failure: Option<Value>,
    termination: Option<TerminationRecord>,
    runtime_diagnostics: Vec<RuntimeDiagnostic>,
    snapshot: ContinuitySnapshot,
}

pub fn observed<L: EmulatorLink>(inner: L) -> std::io::Result<ObservedLink<L>> {
    ObservedLink::new(inner)
}

impl<L: EmulatorLink> ObservedLink<L> {
    pub fn new(inner: L) -> std::io::Result<Self> {
        Ok(Self::with_store(inner, RuntimeStore::discover()?))
    }

    pub fn with_store(inner: L, store: RuntimeStore) -> Self {
        let mut observed = Self {
            inner,
            store,
            control_key: control_session_key(),
            holder: capture_process(std::process::id()),
            current: None,
            admitted: None,
            record: None,
            live_record: None,
            runtime_binding: RuntimeBinding::default(),
            adapter_failure: None,
            termination: None,
            runtime_diagnostics: Vec::new(),
            snapshot: ContinuitySnapshot::default(),
        };
        observed.refresh_runtime();
        observed
    }

    fn current_temporal(&self) -> Option<&TemporalOperation> {
        let current = self.current.as_ref()?;
        let record = self
            .record
            .as_ref()
            .filter(|record| record.launch_id == current.launch_id)?;
        record
            .temporal_operation
            .as_ref()
            .filter(|operation| operation.key.runtime == current.launch_id)
    }

    fn current_location(&self) -> Option<(u16, &str)> {
        if self.runtime_binding.state != RuntimeBindingState::Bound {
            return None;
        }
        let current = self.current.as_ref()?;
        Some((current.port, current.launch_id.as_str()))
    }

    fn refresh_runtime(&mut self) {
        self.runtime_diagnostics.clear();
        self.adapter_failure = None;
        self.termination = None;
        let resolved = if let Some(port) = self.inner.endpoint_port() {
            self.store
                .read_current(port)
                .map_err(|error| ("current", self.store.current_path(port), error))
        } else if self.inner.has_exclusive_control() {
            match self.inner.capabilities().identity.launch_id.as_deref() {
                Some(launch_id) => self
                    .store
                    .current_for_launch(launch_id)
                    .map_err(|error| ("runtime_lookup", self.store.root().to_path_buf(), error)),
                None => Ok(None),
            }
        } else {
            Ok(None)
        };
        self.current = match resolved {
            Ok(current) => current,
            Err((artifact, path, error)) => {
                self.runtime_diagnostics
                    .push(runtime_diagnostic(artifact, path, &error));
                None
            }
        };
        let Some(port) = self.current.as_ref().map(|current| current.port) else {
            self.record = None;
            self.runtime_binding = runtime_binding(
                None,
                &self.inner.capabilities().identity,
                !self.inner.capabilities().methods.is_empty(),
            );
            self.rebuild_snapshot();
            return;
        };
        self.runtime_binding = runtime_binding(
            self.current.as_ref(),
            &self.inner.capabilities().identity,
            !self.inner.capabilities().methods.is_empty(),
        );
        let record = match self.current.as_ref() {
            Some(current) => {
                match self
                    .store
                    .read_link_json::<LinkRecord>(port, &current.launch_id)
                {
                    Ok(record) => record.filter(|record| record.launch_id == current.launch_id),
                    Err(error) => {
                        self.runtime_diagnostics.push(runtime_diagnostic(
                            "link",
                            self.store.link_path(port, &current.launch_id),
                            &error,
                        ));
                        None
                    }
                }
            }
            None => None,
        };
        self.refresh_observations(record);
        self.adapter_failure = match self.current.as_ref() {
            Some(current) => match self.store.read_adapter_failure(port, &current.launch_id) {
                Ok(failure) => failure,
                Err(error) => {
                    self.runtime_diagnostics.push(runtime_diagnostic(
                        "adapter_failure",
                        self.store.adapter_failure_path(port, &current.launch_id),
                        &error,
                    ));
                    None
                }
            },
            None => None,
        };
        self.termination = match self.current.as_ref() {
            Some(current) => match self.store.read_termination(port, &current.launch_id) {
                Ok(termination) => termination,
                Err(error) => {
                    self.runtime_diagnostics.push(runtime_diagnostic(
                        "termination",
                        self.store.termination_path(port, &current.launch_id),
                        &error,
                    ));
                    None
                }
            },
            None => None,
        };
        self.rebuild_snapshot();
    }

    fn rebuild_snapshot(&mut self) {
        let current_bound = self.runtime_binding.state == RuntimeBindingState::Bound;
        let active_record = if current_bound {
            self.record.as_ref()
        } else {
            self.live_record.as_ref()
        };
        let adapter_failure = self.adapter_failure.as_ref();
        let adapter_valid =
            self.current
                .as_ref()
                .zip(adapter_failure)
                .is_some_and(|(current, failure)| {
                    current_bound && adapter_failure_is_current(current, failure)
                });
        let adapter_exact = adapter_valid
            && adapter_failure.is_some_and(|failure| {
                failure.get("kind").and_then(Value::as_str) != Some("adapter_internal_error")
            });
        let adapter_active =
            adapter_valid && adapter_failure.is_some_and(adapter_failure_is_active);
        let lease = active_record
            .and_then(|record| record.lease.as_ref())
            .map(|lease| lease_view(lease, &self.holder))
            .unwrap_or_else(LeaseView::unknown);
        let transport = active_record.map_or(
            TransportContinuity {
                state: TransportState::Disconnected,
                last_response_unix_ms: None,
                consecutive_timeouts: 0,
            },
            |record| TransportContinuity {
                state: record.transport_state,
                last_response_unix_ms: record.last_response_unix_ms,
                consecutive_timeouts: record.consecutive_timeouts,
            },
        );
        let process = current_bound
            .then(|| self.current.as_ref().map(CurrentManifest::process_state))
            .flatten();
        let last_status = active_record.and_then(|record| record.last_status.as_ref());
        let execution = if process == Some(ProcessState::Exited) {
            ExecutionContinuity {
                state: ExecutionState::Exited,
                source: "host".into(),
            }
        } else if adapter_active {
            ExecutionContinuity {
                state: adapter_failure
                    .map(adapter_failure_execution)
                    .unwrap_or(ExecutionState::Unknown),
                source: "adapter".into(),
            }
        } else if transport.state == TransportState::Connected {
            status_execution(last_status).unwrap_or(ExecutionContinuity {
                state: ExecutionState::Unknown,
                source: "host".into(),
            })
        } else {
            ExecutionContinuity {
                state: ExecutionState::Unknown,
                source: "host".into(),
            }
        };
        let link_failure_available = active_record
            .and_then(|record| record.last_failure.as_ref())
            .is_some();
        let evidence = if adapter_exact && adapter_active {
            EvidenceContinuity {
                state: EvidenceState::Exact,
                failure_context_available: true,
            }
        } else if adapter_active {
            EvidenceContinuity {
                state: if last_status.is_some() {
                    EvidenceState::LastGood
                } else {
                    EvidenceState::Unavailable
                },
                failure_context_available: true,
            }
        } else if transport.state == TransportState::Connected && last_status.is_some() {
            EvidenceContinuity {
                state: EvidenceState::Live,
                failure_context_available: adapter_valid || link_failure_available,
            }
        } else if last_status.is_some() {
            EvidenceContinuity {
                state: EvidenceState::LastGood,
                failure_context_available: true,
            }
        } else {
            EvidenceContinuity {
                state: EvidenceState::Unavailable,
                failure_context_available: adapter_valid || link_failure_available,
            }
        };
        self.snapshot = ContinuitySnapshot {
            runtime_binding: self.runtime_binding.clone(),
            transport,
            execution,
            evidence,
            last_failure: active_record.and_then(|r| r.last_failure.clone()),
            runtime_diagnostics: self.runtime_diagnostics.clone(),
            termination: current_bound.then(|| self.termination.clone()).flatten(),
            lease,
            lease_record_present: active_record
                .and_then(|record| record.lease.as_ref())
                .is_some(),
        };
        self.snapshot.evidence.failure_context_available |= self.current_temporal().is_some();
    }

    fn check_temporal_deadline(&mut self, control: &ProgressCallControl) -> Result<(), LinkError> {
        if control.temporal_stop_ms.is_some()
            && control
                .temporal_deadline
                .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            self.inner.prepare_reconnect();
            return Err(LinkError::Emulator {
                kind: "temporal_unverified".into(),
                message: "temporal deadline expired during runtime ownership admission".into(),
            });
        }
        Ok(())
    }

    fn require_runtime_lookup(&self) -> io::Result<()> {
        if let Some(diagnostic) = self
            .runtime_diagnostics
            .iter()
            .find(|d| d.artifact == "runtime_lookup")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                diagnostic.reason.clone(),
            ));
        }
        Ok(())
    }

    fn claim_lease_for(&mut self, expected_launch_id: Option<&str>) -> io::Result<LeaseView> {
        self.refresh_runtime();
        self.require_runtime_lookup()?;
        if expected_launch_id.is_none() && self.runtime_binding.state != RuntimeBindingState::Bound
        {
            return Ok(LeaseView::unknown());
        }
        let Some(current) = self.current.as_ref() else {
            return Ok(LeaseView::unknown());
        };
        let port = current.port;
        let launch_id = current.launch_id.clone();
        if expected_launch_id.is_some_and(|expected| expected != launch_id) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "runtime current generation changed before lease acquisition",
            ));
        }
        let updated = if expected_launch_id.is_none() {
            self.store
                .edit_current_link_json::<LinkRecord, _>(port, &launch_id, |record| {
                    let record = match record {
                        Some(existing)
                            if self.owns_lease(&existing, &launch_id)
                                && existing.temporal_operation.is_none() =>
                        {
                            return Ok(LinkEdit::Retain(existing))
                        }
                        other => other,
                    };
                    let claimed =
                        claim_record_lease(record, &launch_id, &self.holder, &self.control_key)?;
                    Ok(LinkEdit::Publish(claimed.bounded()))
                })
        } else {
            claim_generation_lease(
                &self.store,
                port,
                &launch_id,
                self.holder.clone(),
                self.control_key.clone(),
                None,
            )
        };
        let updated = match updated {
            Ok(updated) => updated,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                self.refresh_runtime();
                return Ok(self
                    .record
                    .as_ref()
                    .and_then(|record| record.lease.as_ref())
                    .map(|lease| lease_view(lease, &self.holder))
                    .unwrap_or_else(LeaseView::unknown));
            }
            Err(error) => return Err(error),
        };
        let view = updated
            .lease
            .as_ref()
            .map(|lease| lease_view(lease, &self.holder))
            .unwrap_or_else(LeaseView::unknown);
        self.record = Some(updated);
        self.rebuild_snapshot();
        Ok(view)
    }

    fn prepare_request(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<ResponsePublication, LinkError> {
        if !requires_control_lease(method) {
            return Ok(ResponsePublication::Immediate);
        }
        if self.admitted.is_some() || params.get("_temporal_owner").is_some() {
            return self.check_temporal_request(method, params);
        }
        match self
            .claim_lease_for(None)
            .map_err(|e| LinkError::Protocol(format!("lease: {e}")))?
            .state
        {
            LeaseState::Held => {
                let (port, launch_id) = self.current_location().ok_or(LinkError::Busy)?;
                if self
                    .record
                    .as_ref()
                    .is_some_and(|record| record.temporal_operation.is_some())
                {
                    return Err(quarantined());
                }
                self.check_capture(port, launch_id, method, params)?;
            }
            // Before a launch generation exists there is no lease to guard.
            LeaseState::Unknown
                if self.current_location().is_none() && self.inner.has_exclusive_control() => {}
            _ => return Err(LinkError::Busy),
        }
        Ok(ResponsePublication::Immediate)
    }

    fn check_capture(
        &self,
        port: u16,
        launch_id: &str,
        method: &str,
        params: &Value,
    ) -> Result<(), LinkError> {
        let capsule = self
            .store
            .read_capture_json::<super::capture_capsule::CaptureCapsule>(port, launch_id)
            .map_err(|error| {
                LinkError::Protocol(format!(
                    "recording capture safety metadata is invalid: {error}"
                ))
            })?;
        let Some(capsule) = capsule else {
            return Ok(());
        };
        let Some(message) = capsule.generation_mutation_blocker() else {
            return Ok(());
        };
        // Arming admits exactly the capture that owns this transaction.
        if method == "record_window"
            && capsule.state == super::capture_capsule::CaptureState::Arming
            && params.get("capture_id").and_then(Value::as_str) == Some(capsule.capture_id.as_str())
            && capsule.lease.holder == self.holder
            && capsule.lease.control_session_key == self.control_key
        {
            return Ok(());
        }
        Err(LinkError::Emulator {
            kind: "recording_quarantined".into(),
            message,
        })
    }

    fn record_success(
        &mut self,
        method: &str,
        result: &Value,
        publication: ResponsePublication,
        now: u64,
        cancelled: bool,
    ) {
        let mut identity = self.inner.capabilities().identity.clone();
        identity.session_token = None;
        // Compare exactly the identity persisted in link.json. Debugger choices
        // live in capabilities and are skipped by EmulatorIdentity's serializer.
        identity.state_groups.clear();
        identity.cpu_targets.clear();
        let success = SuccessfulResponse {
            identity,
            method: method.into(),
            at: now,
            first_at: now,
            cancelled_step: cancelled
                && method == "step"
                && result["status"] == "interrupted"
                && result["reason"] == "cancelled"
                && result["state"] == "frozen"
                && result["unit"] == "frames",
        };
        let defer = match publication {
            ResponsePublication::Immediate => false,
            ResponsePublication::WithCompletion => true,
            ResponsePublication::CancelledInputRelease => self
                .record
                .as_ref()
                .is_some_and(|previous| success.same_metadata(previous)),
        };
        if defer {
            self.observe_temporal_success(success);
            return;
        }
        self.persist_observation(Some((&success, result)), |record| {
            success.apply(record);
            if method == "status" {
                record.last_status = Some(result.clone());
            }
        });
    }

    fn record_failure(&mut self, method: &str, error: &LinkError) {
        if matches!(
            error,
            LinkError::IdentityMismatch { .. }
                | LinkError::PortBusy { .. }
                | LinkError::Busy
                | LinkError::NoSuchEmulator { .. }
                | LinkError::Ambiguous { .. }
        ) {
            return;
        }
        let connected = !self.inner.capabilities().methods.is_empty();
        let timeout = matches!(error, LinkError::Timeout);
        let now = super::runtime::now_unix_ms();
        self.persist_observation(None, |record| {
            record.transport_state = if timeout && connected {
                TransportState::Stalled
            } else {
                TransportState::Disconnected
            };
            if timeout {
                record.consecutive_timeouts = record.consecutive_timeouts.saturating_add(1);
            }
            record.last_failure = Some(FailureObservation {
                active: true,
                kind: error.kind().into(),
                operation: method.into(),
                observed_at_unix_ms: now,
                recovered_at_unix_ms: None,
            });
            record.updated_at_unix_ms = now;
        });
    }

    fn persist_observation(
        &mut self,
        success: Option<(&SuccessfulResponse, &Value)>,
        apply: impl Fn(&mut LinkRecord),
    ) {
        self.refresh_runtime();
        let (port, launch_id) = if let Some(bound) = self.current_location() {
            bound
        } else {
            let id = self.inner.capabilities().identity.launch_id.clone();
            let record = self
                .live_record
                .get_or_insert_with(|| LinkRecord::new(id.unwrap_or_else(|| "unmanaged".into())));
            apply(record);
            self.rebuild_snapshot();
            // A lost broker can discard both its port and hello. Only an admission
            // that is still the exact current owner may persist that disconnect.
            let Some(active) = self.admitted.as_ref() else {
                return;
            };
            if !self.inner.capabilities().methods.is_empty() {
                return;
            }
            active.location()
        };
        // Revalidate ownership in the same critical section that publishes the
        // observation. A stale reply cannot replace a new controller's evidence.
        let written =
            self.store
                .edit_current_link_json::<LinkRecord, _>(port, launch_id, |record| {
                    let mut record = match (&self.admitted, success, record) {
                        (Some(active), _, record) => active.resume(port, record)?,
                        // A status response (or a failed read) is not a handoff.
                        // Preserve another controller's evidence even if it has exited.
                        (None, _, Some(old))
                            if old.lease.is_some() && !self.owns_lease(&old, launch_id) =>
                        {
                            return Ok(LinkEdit::Retain(old));
                        }
                        (None, Some((reply, value)), Some(mut old))
                            if self.owns_lease(&old, launch_id) && reply.repeats(&old, value) =>
                        {
                            old.last_response_unix_ms = Some(reply.at);
                            return Ok(LinkEdit::Retain(old));
                        }
                        (None, _, record) => {
                            claim_record_lease(record, launch_id, &self.holder, &self.control_key)?
                        }
                    };
                    apply(&mut record);
                    record.updated_at_unix_ms = super::runtime::now_unix_ms();
                    Ok(LinkEdit::Publish(record.bounded()))
                });
        if let Ok(updated) = written {
            if let Some(active) = self.admitted.as_mut() {
                active.pending = None;
            }
            self.record = Some(updated);
            self.rebuild_snapshot();
        } else {
            self.refresh_runtime();
        }
    }

    fn failure_context_value(&self) -> Value {
        let adapter_failure = self
            .current
            .as_ref()
            .zip(self.adapter_failure.as_ref())
            .map(|(current, value)| {
                let mut value = value.clone();
                let stale = value.get("launch_id").and_then(Value::as_str)
                    != Some(current.launch_id.as_str());
                if let Some(object) = value.as_object_mut() {
                    object.insert("stale".into(), Value::Bool(stale));
                }
                value
            });
        let mut value = serde_json::json!({
            "continuity": self.snapshot,
            "link_failure": if self.runtime_binding.state == RuntimeBindingState::Bound {
                self.record.as_ref().map(LinkRecord::public_value)
            } else {
                self.live_record.as_ref().map(LinkRecord::public_value)
            },
            "adapter_failure": adapter_failure,
        });
        if let Some(operation) = self.current_temporal() {
            value["temporal_operation"] = serde_json::json!({
                "launch_id":operation.key.runtime,"operation_id":operation.key.operation_id,"state":operation.state,
            });
        }
        value
    }
}

struct SuccessfulResponse {
    identity: EmulatorIdentity,
    method: String,
    at: u64,
    first_at: u64,
    cancelled_step: bool,
}

impl SuccessfulResponse {
    fn apply(&self, record: &mut LinkRecord) {
        record.last_identity = Some(self.identity.clone());
        record.last_response_unix_ms = Some(self.at);
        record.last_method = Some(self.method.clone());
        record.transport_state = TransportState::Connected;
        record.consecutive_timeouts = 0;
        if let Some(failure) = record.last_failure.as_mut() {
            if failure.active {
                failure.active = false;
                failure.recovered_at_unix_ms = Some(self.first_at);
            }
        }
        record.updated_at_unix_ms = self.at;
    }
}

pub(crate) fn claim_generation_lease(
    store: &RuntimeStore,
    port: u16,
    launch_id: &str,
    holder: ProcessIdentity,
    control_key: Option<String>,
    compatibility_token: Option<String>,
) -> io::Result<LinkRecord> {
    store.update_current_link_json::<LinkRecord, _>(port, launch_id, |record| {
        let record = claim_record_lease(record, launch_id, &holder, &control_key)?;
        if let Some(token) = compatibility_token.as_deref() {
            store.write_compatibility_token(port, token)?;
        }
        Ok(record.bounded())
    })
}

fn claim_record_lease(
    record: Option<LinkRecord>,
    launch_id: &str,
    holder: &ProcessIdentity,
    control_key: &Option<String>,
) -> io::Result<LinkRecord> {
    if record.as_ref().is_some_and(|r| {
        r.temporal_operation
            .as_ref()
            .is_some_and(|op| r.launch_id != launch_id || op.key.runtime != launch_id)
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "temporal marker belongs to a mismatched runtime record",
        ));
    }
    let mut record = record
        .filter(|record| record.launch_id == launch_id)
        .unwrap_or_else(|| LinkRecord::new(launch_id.to_owned()));
    let now = super::runtime::now_unix_ms();
    match record.lease.as_mut() {
        Some(lease) if &lease.holder == holder && &lease.control_session_key != control_key => {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "runtime lease belongs to a different control session in this process",
            ));
        }
        Some(lease) if &lease.holder == holder => {
            lease.refreshed_at_unix_ms = now;
        }
        Some(lease) => match process_state(&lease.holder) {
            ProcessState::Alive => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "runtime lease is held by a live controller",
                ));
            }
            ProcessState::Exited => {
                *lease = LeaseRecord {
                    control_session_key: control_key.clone(),
                    holder: holder.clone(),
                    acquired_at_unix_ms: now,
                    refreshed_at_unix_ms: now,
                };
            }
            ProcessState::Unknown => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "runtime lease cannot be reclaimed safely",
                ));
            }
        },
        None => {
            record.lease = Some(LeaseRecord {
                control_session_key: control_key.clone(),
                holder: holder.clone(),
                acquired_at_unix_ms: now,
                refreshed_at_unix_ms: now,
            });
        }
    }
    record.updated_at_unix_ms = now;
    Ok(record)
}

fn runtime_binding(
    current: Option<&CurrentManifest>,
    identity: &EmulatorIdentity,
    live_identity_observed: bool,
) -> RuntimeBinding {
    let current_launch_id = current.map(|manifest| manifest.launch_id.clone());
    let live_launch_id = identity.launch_id.clone();
    if !live_identity_observed {
        return RuntimeBinding {
            state: RuntimeBindingState::Unobserved,
            current_launch_id,
            live_launch_id,
            reason: "no live adapter identity has been observed".into(),
        };
    }
    let Some(current) = current else {
        return RuntimeBinding {
            state: RuntimeBindingState::Unmanaged,
            current_launch_id: None,
            live_launch_id,
            reason: "the live adapter has no current runtime capsule".into(),
        };
    };
    if let Some(live) = identity.launch_id.as_deref() {
        let bound = live == current.launch_id;
        return RuntimeBinding {
            state: if bound {
                RuntimeBindingState::Bound
            } else {
                RuntimeBindingState::Mismatched
            },
            current_launch_id: Some(current.launch_id.clone()),
            live_launch_id: Some(live.to_string()),
            reason: if bound {
                "live adapter launch_id matches the current runtime capsule".into()
            } else {
                "live adapter launch_id does not match the current runtime capsule".into()
            },
        };
    }

    let identity_disagrees = [
        (identity.system.as_deref(), Some(current.system.as_str())),
        (identity.adapter.as_deref(), Some(current.adapter.as_str())),
    ]
    .into_iter()
    .any(|(live, capsule)| {
        live.zip(capsule)
            .is_some_and(|(live, capsule)| live != capsule)
    }) || identity.content.as_deref().is_some_and(|content| {
        !crate::content_identity::same_content_path(&current.content, content)
    });
    RuntimeBinding {
        state: if identity_disagrees {
            RuntimeBindingState::Mismatched
        } else {
            RuntimeBindingState::Unmanaged
        },
        current_launch_id: Some(current.launch_id.clone()),
        live_launch_id: None,
        reason: if identity_disagrees {
            "live adapter identity disagrees with the current runtime capsule".into()
        } else {
            "live adapter did not advertise a launch_id, so capsule ownership is unproven".into()
        },
    }
}

fn runtime_diagnostic(
    artifact: &str,
    path: std::path::PathBuf,
    error: &io::Error,
) -> RuntimeDiagnostic {
    let reason = error.to_string();
    let kind = match error.kind() {
        io::ErrorKind::FileTooLarge => "oversized",
        io::ErrorKind::InvalidData => "invalid",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::NotFound => "missing",
        _ => "io_error",
    };
    RuntimeDiagnostic {
        artifact: artifact.into(),
        path: path.display().to_string(),
        kind: kind.into(),
        reason,
        // adapter-failure.json is bounded failure evidence, not an ownership capsule. Losing it
        // degrades crash proof but must not strand an otherwise verifiable exited generation.
        // Unknown future artifacts remain blocking by default.
        blocks_generation_transition: artifact != "adapter_failure",
    }
}

impl<L: EmulatorLink> EmulatorLink for ObservedLink<L> {
    fn capabilities(&self) -> &Capabilities {
        self.inner.capabilities()
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, LinkError> {
        let publication = self.prepare_request(method, &params)?;
        let result = self.inner.call(method, params);
        match &result {
            Ok(value) => self.record_success(
                method,
                value,
                publication,
                super::runtime::now_unix_ms(),
                false,
            ),
            Err(error) => self.record_failure(method, error),
        }
        result
    }

    fn call_with_progress(
        &mut self,
        method: &str,
        params: Value,
        observer: &mut ProgressObserver<'_>,
        control: &ProgressCallControl,
    ) -> Result<Value, LinkError> {
        self.check_temporal_deadline(control)?;
        let publication = self.prepare_request(method, &params)?;
        self.check_temporal_deadline(control)?;
        let result = self
            .inner
            .call_with_progress(method, params, observer, control);
        match &result {
            Ok(value) => self.record_success(
                method,
                value,
                publication,
                super::runtime::now_unix_ms(),
                control.cancellation.is_cancelled(),
            ),
            Err(error) => self.record_failure(method, error),
        }
        result
    }

    fn begin_temporal_control(
        &mut self,
        key: &super::reconnect::cancellation::OperationKey,
    ) -> Result<(), LinkError> {
        self.admit_temporal(key)
    }

    fn finish_temporal_control(
        &mut self,
        key: &super::reconnect::cancellation::OperationKey,
        verified: bool,
    ) -> Result<(), LinkError> {
        self.complete_temporal(key, verified)
    }

    fn attachment_id(&self) -> Option<&str> {
        self.inner.attachment_id()
    }

    fn supports_session_reconnect(&self) -> bool {
        self.inner.supports_session_reconnect()
    }

    fn prepare_reconnect(&mut self) {
        self.inner.prepare_reconnect();
    }

    fn reattach_runtime(&mut self, expected_launch_id: &str) -> Result<Value, LinkError> {
        let result = self.inner.reattach_runtime(expected_launch_id);
        self.refresh_runtime();
        result
    }

    fn has_exclusive_control(&self) -> bool {
        self.inner.has_exclusive_control()
    }

    fn base_port(&self) -> Option<u16> {
        self.inner.base_port()
    }

    fn endpoint_port(&self) -> Option<u16> {
        self.inner.endpoint_port()
    }

    fn session_token(&self) -> Option<&str> {
        self.inner.session_token()
    }

    fn stage_broker_launch(
        &mut self,
        id: &str,
    ) -> Result<Option<super::broker_link::BrokerBinding>, LinkError> {
        self.inner.stage_broker_launch(id)
    }

    fn finish_broker_launch(&mut self, committed: bool) {
        self.inner.finish_broker_launch(committed);
        self.refresh_runtime();
    }

    fn stage_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        self.inner.stage_reclaim_token(token)
    }

    fn commit_staged_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        self.inner.commit_staged_reclaim_token(token)
    }

    fn abort_staged_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        self.inner.abort_staged_reclaim_token(token)
    }

    fn replace_reclaim_token(&mut self, token: &str) -> Result<bool, LinkError> {
        self.inner.replace_reclaim_token(token)
    }

    fn acquire_control_lease(&mut self, expected_launch_id: &str) -> Result<LeaseView, LinkError> {
        self.claim_lease_for(Some(expected_launch_id))
            .map_err(|error| LinkError::Protocol(format!("lease: {error}")))
    }

    fn continuity(&self) -> ContinuitySnapshot {
        self.snapshot.clone()
    }

    fn failure_context(&mut self) -> Value {
        self.refresh_runtime();
        self.failure_context_value()
    }

    fn runtime_candidates(&self) -> Vec<Value> {
        self.inner.runtime_candidates()
    }

    fn runtime_reservations(&self) -> Vec<Value> {
        self.inner.runtime_reservations()
    }
}

// Event polling leaves guest execution unchanged but consumes shared evidence.
// Keep temporal observation classification separate from lease ownership.
fn requires_control_lease(method: &str) -> bool {
    method == "poll_events" || !is_read_only(method)
}

pub(crate) fn is_read_only(method: &str) -> bool {
    matches!(
        method,
        "hello"
            | "read_irq_transitions"
            | "read_input_polls"
            | "status"
            | "get_state"
            | "read_memory"
            | "read_memory_batch"
            | "screenshot"
            | "get_trace"
            | "call_stack"
            | "disassemble"
            | "find_pattern"
            | "get_rom_info"
            | "poll_events"
            | "get_video_state"
            | "resolve_tile"
    )
}

fn status_execution(status: Option<&Value>) -> Option<ExecutionContinuity> {
    let status = status?;
    let state = status.get("state").and_then(Value::as_str)?;
    Some(ExecutionContinuity {
        state: match state {
            "running" => ExecutionState::Running,
            "crashed" | "fatal" => ExecutionState::Crashed,
            "frozen" | "paused" | "stopped" => ExecutionState::Frozen,
            _ => ExecutionState::Unknown,
        },
        source: "adapter".into(),
    })
}

fn adapter_failure_is_current(current: &CurrentManifest, failure: &Value) -> bool {
    let base_valid = failure.get("schema_version").and_then(Value::as_u64) == Some(1)
        && failure.get("launch_id").and_then(Value::as_str) == Some(current.launch_id.as_str())
        && failure
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| !kind.is_empty())
        && failure
            .get("observed_at_unix_ms")
            .and_then(Value::as_u64)
            .is_some()
        && failure.get("frame").and_then(Value::as_u64).is_some();
    if !base_valid {
        return false;
    }
    if failure.get("kind").and_then(Value::as_str) == Some("adapter_internal_error") {
        return failure
            .get("adapter")
            .and_then(Value::as_str)
            .is_some_and(|adapter| !adapter.is_empty())
            && failure
                .get("operation")
                .and_then(Value::as_str)
                .is_some_and(|operation| !operation.is_empty())
            && failure.get("reason").and_then(Value::as_str).is_some()
            && failure.get("active").and_then(Value::as_bool).is_some()
            && failure
                .get("execution_state")
                .and_then(Value::as_str)
                .is_some_and(|state| {
                    matches!(state, "running" | "frozen" | "crashed" | "unknown")
                });
    }
    failure.get("epc").and_then(Value::as_u64).is_some()
        && failure
            .get("incoming_event")
            .and_then(Value::as_u64)
            .is_some()
        && failure
            .get("registers")
            .and_then(Value::as_object)
            .is_some()
        && failure.get("pc_ring").and_then(Value::as_array).is_some()
}

fn adapter_failure_is_active(failure: &Value) -> bool {
    failure
        .get("active")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

fn adapter_failure_execution(failure: &Value) -> ExecutionState {
    match failure.get("execution_state").and_then(Value::as_str) {
        Some("running") => ExecutionState::Running,
        Some("frozen") => ExecutionState::Frozen,
        Some("crashed") => ExecutionState::Crashed,
        Some("unknown") => ExecutionState::Unknown,
        _ => ExecutionState::Crashed,
    }
}

pub(super) fn lease_view(lease: &LeaseRecord, holder: &ProcessIdentity) -> LeaseView {
    let state = if &lease.holder == holder {
        LeaseState::Held
    } else {
        match process_state(&lease.holder) {
            ProcessState::Alive => LeaseState::Occupied,
            ProcessState::Exited => LeaseState::Available,
            ProcessState::Unknown => LeaseState::Unknown,
        }
    };
    LeaseView {
        state,
        holder_pid: Some(lease.holder.pid),
    }
}

#[cfg(test)]
#[path = "continuity_tests.rs"]
mod tests;
