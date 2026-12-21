//! Durable boundaries for a single controller's temporal operation.
//!
//! Publish Active before the first producer call. A process lost between calls
//! leaves that marker and the last committed status for its replacement.

use super::super::reconnect::cancellation::OperationKey;
use super::super::runtime::now_unix_ms;
use super::{
    claim_record_lease, EmulatorLink, LinkError, LinkRecord, ObservedLink, SuccessfulResponse,
    TemporalOperation, TemporalState,
};
use serde_json::Value;
use std::io;

pub(super) enum ResponsePublication {
    Immediate,
    WithCompletion,
    CancelledInputRelease,
}

pub(super) struct TemporalAdmission {
    port: u16,
    operation: TemporalOperation,
    pub(super) pending: Option<SuccessfulResponse>,
}

pub(super) fn quarantined() -> LinkError {
    LinkError::Emulator {
        kind: "temporal_quarantined".into(),
        message: "this runtime has a temporal operation without verified cleanup".into(),
    }
}

impl TemporalAdmission {
    pub(super) fn location(&self) -> (u16, &str) {
        (self.port, &self.operation.key.runtime)
    }

    fn owns(&self, port: u16, record: &LinkRecord) -> bool {
        self.port == port
            && record.launch_id == self.operation.key.runtime
            && record.temporal_operation.as_ref() == Some(&self.operation)
            && record.lease.as_ref().is_some_and(|lease| {
                lease.holder == self.operation.holder
                    && lease.control_session_key == self.operation.control_session_key
            })
    }

    // Always merge onto the locked record. A saved snapshot could resurrect a
    // replaced lease, discard a newer status or clear somebody else's marker.
    pub(super) fn resume(&self, port: u16, record: Option<LinkRecord>) -> io::Result<LinkRecord> {
        let mut record = record
            .filter(|r| self.owns(port, r))
            .ok_or_else(|| io::Error::other("temporal operation ownership changed"))?;
        if let Some(success) = &self.pending {
            success.apply(&mut record);
        }
        if let Some(lease) = &mut record.lease {
            lease.refreshed_at_unix_ms = now_unix_ms();
        }
        Ok(record)
    }
}

impl<L: EmulatorLink> ObservedLink<L> {
    pub(super) fn admit_temporal(&mut self, key: &OperationKey) -> Result<(), LinkError> {
        key.validate()
            .map_err(|e| LinkError::Protocol(e.to_string()))?;
        self.refresh_runtime();
        self.require_runtime_lookup()
            .map_err(|e| LinkError::Protocol(e.to_string()))?;
        if self.admitted.is_some() || self.current_temporal().is_some() {
            return Err(quarantined());
        }
        let (port, runtime) = self.current_location().ok_or_else(|| LinkError::Emulator {
            kind: "unsupported".into(),
            message: "temporal control requires a durable bound runtime".into(),
        })?;
        if runtime != key.runtime {
            return Err(LinkError::Protocol("temporal runtime mismatch".into()));
        }
        self.check_capture(port, runtime, "begin_temporal_control", &Value::Null)?;
        let operation = TemporalOperation {
            key: key.clone(),
            holder: self.holder.clone(),
            control_session_key: self.control_key.clone(),
            state: TemporalState::Active,
        };
        let updated = self
            .store
            .update_current_link_json::<LinkRecord, _>(port, runtime, |record| {
                let mut record =
                    claim_record_lease(record, runtime, &self.holder, &self.control_key)?;
                if record.temporal_operation.is_some()
                    || !record.lease.as_ref().is_some_and(|lease| {
                        lease.holder == self.holder && lease.control_session_key == self.control_key
                    })
                {
                    return Err(io::Error::other("temporal admission ownership changed"));
                }
                record.temporal_operation = Some(operation.clone());
                Ok(record.bounded())
            })
            .map_err(|e| {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    LinkError::Busy
                } else {
                    LinkError::Protocol(format!("persist temporal admission: {e}"))
                }
            })?;
        self.record = Some(updated);
        self.admitted = Some(TemporalAdmission {
            port,
            operation,
            pending: None,
        });
        self.rebuild_snapshot();
        Ok(())
    }

    pub(super) fn check_temporal_request(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<ResponsePublication, LinkError> {
        self.refresh_runtime();
        self.require_runtime_lookup()
            .map_err(|e| LinkError::Protocol(e.to_string()))?;
        let active = self.admitted.as_ref().ok_or_else(quarantined)?;
        let (port, runtime) = self.current_location().ok_or_else(quarantined)?;
        if runtime != active.operation.key.runtime
            || port != active.port
            || active.operation.holder != self.holder
            || active.operation.control_session_key != self.control_key
            || params.get("_temporal_owner")
                != Some(
                    &serde_json::to_value(&active.operation.key)
                        .map_err(|e| LinkError::Protocol(e.to_string()))?,
                )
        {
            return Err(quarantined());
        }
        // A controller can disappear while input is held or the audio sink is open.
        // Keep those acknowledgements visible during a long advance. Validation
        // alone must never look like a successful input acquisition.
        let publication = match method {
            "begin_temporal_operation"
            | "finish_temporal_operation"
            | "step"
            | "step_instructions"
            | "step_input_polls"
            | "step_vertical_interrupts" => ResponsePublication::WithCompletion,
            "set_input" if params["_input_scope"] == "validate" => {
                ResponsePublication::WithCompletion
            }
            // An interrupted press has no trailing advance. Keep its durable
            // acquisition and active marker until the producer certifies cleanup.
            "set_input"
                if active.pending.as_ref().is_some_and(|p| p.cancelled_step)
                    && super::super::link::is_input_release(params) =>
            {
                ResponsePublication::CancelledInputRelease
            }
            "capture_audio" if params["action"] == "read" => ResponsePublication::WithCompletion,
            "pause" | "set_input" | "capture_audio" | "poll_events" => {
                ResponsePublication::Immediate
            }
            _ => return Err(quarantined()),
        };
        let record = self
            .store
            .read_current_link_json::<LinkRecord>(port, runtime)
            .map_err(|e| LinkError::Protocol(format!("temporal safety metadata: {e}")))?
            .filter(|r| active.owns(port, r))
            .ok_or_else(quarantined)?;
        self.check_capture(port, runtime, method, params)?;
        self.record = Some(record);
        Ok(publication)
    }

    pub(super) fn observe_temporal_success(&mut self, mut success: SuccessfulResponse) {
        let Some(active) = self.admitted.as_mut() else {
            return;
        };
        if success.identity.launch_id.as_deref() != Some(&active.operation.key.runtime) {
            self.refresh_runtime();
            return;
        }
        // Recovery happened on the first reply, even when the final child ran much later.
        if let Some(previous) = &active.pending {
            success.first_at = previous.first_at;
        }
        if let Some(record) = self.record.as_mut() {
            success.apply(record);
        }
        active.pending = Some(success);
        self.rebuild_snapshot();
    }

    pub(super) fn complete_temporal(
        &mut self,
        key: &OperationKey,
        verified: bool,
    ) -> Result<(), LinkError> {
        // No further producer request can use a finished parent, even if its final
        // write fails. In that case the durable Active marker still blocks reuse.
        let active = self
            .admitted
            .take_if(|active| active.operation.key == *key)
            .ok_or_else(|| LinkError::Protocol("temporal completion ownership changed".into()))?;
        self.refresh_runtime();
        if verified {
            self.require_runtime_lookup()
                .map_err(|e| LinkError::Protocol(e.to_string()))?;
        }
        if active.operation.holder != self.holder
            || active.operation.control_session_key != self.control_key
            || (verified
                && (self.current_location() != Some(active.location())
                    || self.inner.capabilities().identity.launch_id.as_deref()
                        != Some(&key.runtime)))
        {
            return Err(LinkError::Protocol(
                "temporal completion ownership changed".into(),
            ));
        }
        let updated = self
            .store
            .update_current_link_json::<LinkRecord, _>(active.port, &key.runtime, |record| {
                let mut record = active.resume(active.port, record)?;
                if verified {
                    record.temporal_operation = None;
                } else if let Some(operation) = &mut record.temporal_operation {
                    operation.state = TemporalState::Unverified;
                }
                record.updated_at_unix_ms = now_unix_ms();
                Ok(record.bounded())
            })
            .map_err(|e| LinkError::Protocol(format!("persist temporal completion: {e}")))?;
        self.record = Some(updated);
        self.rebuild_snapshot();
        Ok(())
    }
}
