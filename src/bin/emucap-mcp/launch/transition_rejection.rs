use super::*;

pub(super) fn transition_rejection(
    reason: EntryReason,
    status: serde_json::Value,
    current: Option<&emucap::live::runtime::CurrentManifest>,
) -> serde_json::Value {
    let (message, next_action) = match reason {
        EntryReason::RuntimeMetadataInvalid => (
            "runtime current capsule is unreadable; refusing to guess ownership",
            "Inspect status.runtime_diagnostics and repair or isolate the exact runtime metadata before launching.",
        ),
        EntryReason::ListenerBlocked | EntryReason::RuntimeCandidateAmbiguity => (
            "listening_port is already occupied or has ambiguous runtime candidates; refusing launch",
            "Inspect status and resolve the exact listener or runtime candidate without editing session files.",
        ),
        EntryReason::ListenerUnavailable => (
            "listening_port is unavailable; refusing launch",
            "Call bootstrap or status again to establish a listener.",
        ),
        EntryReason::FailurePreserved => (
            "the current generation is preserving failure evidence; refusing replacement",
            "Call get_failure_context before dismissing or replacing the failed generation.",
        ),
        EntryReason::TransportUncertain => (
            "adapter control status is stalled or malformed; refusing to infer disconnection",
            "Call status again or stop the exact managed generation before starting another launch.",
        ),
        EntryReason::LiveManagedGeneration => (
            "an emulator is already connected or the current launch generation is still alive",
            "Inspect status and reattach. Use replace=true only for an intentional replacement.",
        ),
        EntryReason::LiveUnmanagedGeneration => (
            "an emulator is already connected but legacy or unmanaged ownership cannot be proven",
            "Inspect status and stop the existing emulator through its verified owner before launching.",
        ),
        EntryReason::LeaseOccupied => (
            "the current generation lease is held by another live controller",
            "Wait for the current controller to release the lease.",
        ),
        EntryReason::LeaseUnknown => (
            "the current generation lease holder is unverifiable",
            "Inspect status and restore verifiable ownership; do not edit lease or link files.",
        ),
        EntryReason::BridgeExited => (
            "the current emulator is alive but its required bridge exited",
            "Inspect status and use replace=true only if terminating the exact managed generation is intended.",
        ),
        EntryReason::BridgeIdentityUnknown => (
            "current bridge process identity is unknown; refusing unsafe transition",
            "Verify bridge process identity and act only on the exact managed generation.",
        ),
        EntryReason::ProcessIdentityUnknown => (
            "current process liveness is unknown; refusing unsafe transition",
            "Verify process-start identity before retrying launch or replacement.",
        ),
        EntryReason::TransportReattach => (
            "the current launch generation should be reattached instead of duplicated",
            "Call status to reattach to the same generation.",
        ),
        EntryReason::ReadyNoHistory
        | EntryReason::TerminalHistory
        | EntryReason::OwnedHelperCleanupPending => (
            "generation transition was rejected after its readiness classification changed",
            "Call status and retry against the current generation.",
        ),
    };
    let mut value = serde_json::json!({
        "launched": false,
        "reason": message,
        "entry_reason": reason,
        "status": status,
        "next_action": next_action,
    });
    if let Some(current) = current {
        value["runtime_instance"] = current.public_value();
    }
    if matches!(
        reason,
        EntryReason::LiveManagedGeneration | EntryReason::LiveUnmanagedGeneration
    ) {
        value["connected_emulator"] = value["status"]
            .get("emulator_identity")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
    }
    value
}
