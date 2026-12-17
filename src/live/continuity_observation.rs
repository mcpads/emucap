//! Publication decisions use the locked record, never a previously cached lease.

use super::{EmulatorLink, LinkRecord, ObservedLink, SuccessfulResponse, TransportState};
use serde_json::Value;

impl<L: EmulatorLink> ObservedLink<L> {
    /// Refresh public diagnostics without losing a newer local response time.
    /// Never transfer it to a different record. All publication decisions
    /// independently reread the durable timestamps under both writer locks.
    pub(super) fn refresh_observations(&mut self, mut record: Option<LinkRecord>) {
        if let (None, Some(mut local), Some(disk)) =
            (&self.admitted, self.record.take(), record.as_mut())
        {
            let observed = local.last_response_unix_ms;
            if observed > disk.last_response_unix_ms && self.owns_lease(disk, &disk.launch_id) {
                local.last_response_unix_ms = disk.last_response_unix_ms;
                if local == *disk {
                    disk.last_response_unix_ms = observed;
                }
            }
        }
        self.record = record;
    }

    pub(super) fn owns_lease(&self, record: &LinkRecord, launch_id: &str) -> bool {
        record.launch_id == launch_id
            && record.lease.as_ref().is_some_and(|lease| {
                lease.holder == self.holder && lease.control_session_key == self.control_key
            })
    }
}

impl SuccessfulResponse {
    /// A repeated acknowledgement must not hide a changed identity or recovery.
    pub(super) fn same_metadata(&self, record: &LinkRecord) -> bool {
        !record.truncated
            && record.last_method.as_ref() == Some(&self.method)
            && record.last_identity.as_ref() == Some(&self.identity)
            && record.transport_state == TransportState::Connected
            && record.consecutive_timeouts == 0
            && !record.last_failure.as_ref().is_some_and(|f| f.active)
            && record.last_response_unix_ms.is_some_and(|at| self.at >= at)
    }

    /// Only timestamps can differ. Measure from the durable response, so even a
    /// continuously busy controller checkpoints its observations. Neither time
    /// nor the absence of reads is evidence about lease expiry.
    pub(super) fn repeats(&self, record: &LinkRecord, value: &Value) -> bool {
        const INTERVAL_MS: u64 = 250;
        let eligible = match self.method.as_str() {
            "status" => record.last_status.as_ref() == Some(value),
            "poll_events" => {
                value["events"].as_array().is_some_and(Vec::is_empty) && value["dropped"] == 0
            }
            "read_memory" | "read_memory_batch" => true,
            _ => false,
        };
        eligible
            && record.temporal_operation.is_none()
            && self.same_metadata(record)
            && record
                .last_response_unix_ms
                .and_then(|at| self.at.checked_sub(at))
                .is_some_and(|elapsed| elapsed < INTERVAL_MS)
    }
}
