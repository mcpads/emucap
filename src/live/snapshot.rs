//! Instruction snapshot orchestration. Native capture supplies facts and bytes in one response.
use super::link::{ProgressCallControl, RequestCancellation};
use super::snapshot_store::{self, Request, Store};
use super::{
    link::{EmulatorLink, LinkError},
    runtime::RuntimeStore,
    tools::ToolOutput,
};
use crate::bundle::{
    recording_manifest::StateArtifactIdentity,
    snapshot::{Halt, Receipt, Snapshot, CAPABILITY, MAX_SNAPSHOT_BYTES},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{Duration, Instant};

pub const MAX_HOST_MS: u64 = 30_000;
struct Budget {
    deadline: Instant,
    cancellation: RequestCancellation,
}
impl Budget {
    fn check(&self) -> Result<u64, LinkError> {
        if self.cancellation.is_cancelled() {
            return Err(LinkError::Cancelled);
        }
        let remaining = self
            .deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if remaining == 0 {
            return Err(LinkError::Timeout);
        }
        Ok(remaining)
    }
    fn call(&self, link: &mut dyn EmulatorLink, method: &str) -> Result<Value, LinkError> {
        let control = ProgressCallControl {
            cancellation: self.cancellation.clone(),
            abort: None,
            max_host_ms: Some(self.check()?),
            temporal_stop_ms: None,
            temporal_deadline: None,
        };
        link.call_with_progress(method, json!({}), &mut |_| Ok(()), &control)
    }
}

fn error(message: impl std::fmt::Display) -> LinkError {
    LinkError::Protocol(message.to_string())
}
pub fn supported(link: &dyn EmulatorLink) -> bool {
    link.capabilities()
        .identity
        .host_features
        .iter()
        .any(|s| s == CAPABILITY)
}
fn check_boundary(
    link: &mut dyn EmulatorLink,
    halt: &Halt,
    launch: &str,
    budget: &Budget,
) -> Result<(), LinkError> {
    let value = budget.call(link, "observe_snapshot_halt")?;
    let observed: Halt = serde_json::from_value(value["halt"].clone()).map_err(error)?;
    if &observed != halt
        || link.capabilities().identity.launch_id.as_deref() != Some(launch)
        || link.continuity().runtime_binding.state != super::continuity::RuntimeBindingState::Bound
    {
        return Err(error("snapshot boundary or runtime binding changed"));
    }
    Ok(())
}

pub fn save(link: &mut dyn EmulatorLink, path: &str, key: &str) -> Result<ToolOutput, LinkError> {
    save_in_store(link, path, key, &RuntimeStore::discover().map_err(error)?)
}
pub(crate) fn save_in_store(
    link: &mut dyn EmulatorLink,
    path: &str,
    key: &str,
    runtime: &RuntimeStore,
) -> Result<ToolOutput, LinkError> {
    save_with_cancellation(link, path, key, runtime, RequestCancellation::default())
}

pub fn save_with_cancellation(
    link: &mut dyn EmulatorLink,
    path: &str,
    key: &str,
    runtime: &RuntimeStore,
    cancellation: RequestCancellation,
) -> Result<ToolOutput, LinkError> {
    save_with_cancellation_inner(link, path, key, runtime, cancellation, None)
}

/// Save or observe an instruction snapshot through the MCP server's explicit export authority.
/// Existing keys are observation-only and therefore need lexical root membership but no live
/// destination parent. Fresh keys acquire a create-new export slot before serialization begins.
pub fn save_with_cancellation_in_export_root(
    link: &mut dyn EmulatorLink,
    path: &str,
    key: &str,
    runtime: &RuntimeStore,
    cancellation: RequestCancellation,
    export_root: &crate::mcp_files::McpExportRoot,
) -> Result<ToolOutput, LinkError> {
    save_with_cancellation_inner(link, path, key, runtime, cancellation, Some(export_root))
}

fn save_with_cancellation_inner(
    link: &mut dyn EmulatorLink,
    path: &str,
    key: &str,
    runtime: &RuntimeStore,
    cancellation: RequestCancellation,
    export_root: Option<&crate::mcp_files::McpExportRoot>,
) -> Result<ToolOutput, LinkError> {
    let budget = Budget {
        deadline: Instant::now() + Duration::from_millis(MAX_HOST_MS),
        cancellation,
    };
    budget.check()?;
    if !supported(link) {
        return Err(error("instruction snapshot capture is not advertised"));
    }
    if !Path::new(path).is_absolute() {
        return Err(error("snapshot destination must be absolute"));
    }
    if let Some(root) = export_root {
        root.authorize_selected_path(Path::new(path))
            .map_err(error)?;
    }
    let port = link
        .endpoint_port()
        .ok_or_else(|| error("snapshot requires a managed runtime"))?;
    budget.call(link, "status")?;
    let identity = link.capabilities().identity.clone();
    let current = runtime
        .read_current(port)
        .map_err(error)?
        .ok_or_else(|| error("runtime generation missing"))?;
    if identity.launch_id.as_deref() != Some(&current.launch_id)
        || identity.content.as_deref().is_none_or(|content| {
            !crate::content_identity::same_content_path(&current.content, content)
        })
        || link.continuity().runtime_binding.state != super::continuity::RuntimeBindingState::Bound
    {
        return Err(error("snapshot requires exact runtime binding"));
    }
    let observe_existing = |store: &Store| -> Result<ToolOutput, LinkError> {
        let previous = store
            .request()
            .map_err(|e| error(format!("snapshot key is indeterminate: {e}")))?;
        if previous.destination != path || previous.source.launch_id != current.launch_id {
            return Err(error(
                "snapshot_key conflicts with its reserved launch or destination",
            ));
        }
        Ok(ToolOutput::Json(observe(store, None, None, None)?))
    };
    match Store::open(runtime, key, false) {
        Ok((store, _)) => return observe_existing(&store),
        Err(open_error) if open_error.kind() == std::io::ErrorKind::NotFound => {}
        Err(open_error) => return Err(error(open_error)),
    }
    let export = match export_root {
        Some(root) => snapshot_store::Export::from_mcp(
            runtime,
            root.admit_new_file(Path::new(path)).map_err(error)?,
        )
        .map_err(error)?,
        None => snapshot_store::Export::prepare(runtime, Path::new(path)).map_err(error)?,
    };
    let (store, fresh) = Store::open(runtime, key, true).map_err(error)?;
    if !fresh {
        return observe_existing(&store);
    }
    let source = super::evidence_identity::runtime_identity(
        &identity,
        &current,
        CAPABILITY,
        64 * 1024 * 1024,
    )
    .map_err(error)?;
    let request = Request {
        destination: path.into(),
        source,
        snapshot_id: format!(
            "snapshot-{}",
            ulid::Ulid::generate().to_string().to_lowercase()
        ),
    };
    store.reserve(&request).map_err(error)?;
    let result = capture_and_publish(link, &store, &request, &export, &budget);
    let mut outcome = match result {
        Ok(value) => value,
        Err(e) => {
            let issued = if store.acquire().is_ok() {
                Some(true)
            } else {
                match std::fs::symlink_metadata(store.directory.join("published")) {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(false),
                    _ => None,
                }
            };
            let code = match &e {
                LinkError::Emulator { kind, .. } => kind.as_str(),
                _ => e.kind(),
            };
            let next_action = if code == "unsafe_halt" && issued == Some(false) {
                "If advancing is acceptable, step one main CPU instruction and check status.halt_savestate_safe. Retry only at a safe halt with a new snapshot_key and an unused path."
            } else {
                "Inspect snapshot_receipt with this key; do not repeat serialization."
            };
            json!({"status":"failed", "receipt_issued":issued, "error":e.to_string(),
                "error_code":code, "next_action":next_action})
        }
    };
    outcome["snapshot_key"] = json!(key);
    // Publication remains authoritative if this terminal update cannot be persisted.
    store.terminal(&outcome).map_err(error)?;
    Ok(ToolOutput::Json(outcome))
}
fn capture_and_publish(
    link: &mut dyn EmulatorLink,
    store: &Store,
    request: &Request,
    export: &snapshot_store::Export,
    budget: &Budget,
) -> Result<Value, LinkError> {
    let loaded = budget.call(link, "get_rom_info")?;
    if loaded["sha1"].as_str().is_none_or(|sha| {
        request
            .source
            .content
            .sha1
            .as_deref()
            .is_none_or(|expected| !sha.eq_ignore_ascii_case(expected))
    }) {
        return Err(error("loaded artifact differs before snapshot capture"));
    }
    let captured = budget.call(link, "capture_snapshot")?;
    let halt: Halt = serde_json::from_value(captured["halt"].clone()).map_err(error)?;
    halt.validate().map_err(error)?;
    if captured["state"] != "frozen"
        || captured["boundary"] != "instruction_boundary"
        || captured["format"].as_str().is_none_or(str::is_empty)
        || captured["loaded_artifact_sha1"].as_str() != request.source.content.sha1.as_deref()
    {
        return Err(error("capture lacks exact frozen artifact binding"));
    }
    let encoded = captured["hex"]
        .as_str()
        .ok_or_else(|| error("capture lacks snapshot bytes"))?;
    if encoded.len() as u64 > MAX_SNAPSHOT_BYTES * 2 {
        return Err(error("snapshot exceeds byte bound"));
    }
    let bytes = hex::decode(encoded).map_err(error)?;
    let receipt = Receipt::issue(Snapshot {
        kind: "instruction_snapshot".into(),
        snapshot_id: request.snapshot_id.clone(),
        source: request.source.clone(),
        halt,
        snapshot: StateArtifactIdentity {
            format: captured["format"].as_str().unwrap().into(),
            bytes: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
        },
    })
    .map_err(error)?;
    receipt.verify(&bytes).map_err(error)?;
    check_boundary(link, &receipt.body.halt, &request.source.launch_id, budget)?;
    budget.check()?;
    store.publish(&receipt, &bytes).map_err(error)?;
    budget.check()?;
    export.publish(&bytes).map_err(error)?;
    check_boundary(link, &receipt.body.halt, &request.source.launch_id, budget)?;
    Ok(
        json!({"status":"completed", "state":"frozen", "boundary":"instruction_boundary", "path":request.destination,
        "bytes":bytes.len(), "receipt_issued":true, "export":"completed", "snapshot_receipt":receipt,
        "receipt_path":store.directory.join("published/receipt.json"),
        "snapshot_path":store.directory.join("published/state.bin")}),
    )
}
fn observe(
    store: &Store,
    path: Option<&str>,
    copy_bytes: Option<&[u8]>,
    expected_launch: Option<&str>,
) -> Result<Value, LinkError> {
    let request = match store.request() {
        Ok(request) => request,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"status":"indeterminate", "receipt_issued":null,
                "next_action":"Reserved key has no durable request record. It cannot serialize again."}));
        }
        Err(e) => return Err(error(e)),
    };
    if expected_launch.is_some_and(|s| s != request.source.launch_id) {
        return Err(error("snapshot launch mismatch"));
    }
    let acquired = store.acquire();
    if matches!(std::fs::symlink_metadata(store.directory.join("published")), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        if let Some(outcome) = store.outcome().map_err(error)? {
            return Ok(outcome);
        }
        return Ok(json!({"status":"indeterminate", "receipt_issued":false,
            "snapshot_id":request.snapshot_id, "next_action":"No verified publication exists. This key cannot serialize again."}));
    }
    let (receipt, _) = acquired.map_err(error)?;
    if let Some(bytes) = copy_bytes {
        receipt.verify(bytes).map_err(error)?;
    } else if let Some(path) = path {
        if !Path::new(path).is_absolute() {
            return Err(error("snapshot verification path must be absolute"));
        }
        let bytes = crate::path_safety::read_bounded_regular_file_no_follow(
            Path::new(path),
            MAX_SNAPSHOT_BYTES,
        )
        .map_err(error)?;
        receipt.verify(&bytes).map_err(error)?;
    }
    let (outcome, outcome_error) = match store.outcome() {
        Ok(outcome) => (outcome, None),
        Err(e) => (None, Some(e.to_string())),
    };
    Ok(
        json!({"status":"verified", "receipt_issued":true, "snapshot_receipt":receipt,
        "expected_launch_checked":expected_launch.is_some(), "copy_checked":path.is_some() || copy_bytes.is_some(),
        "save_outcome":outcome, "save_outcome_error":outcome_error,
        "receipt_path":store.directory.join("published/receipt.json"),
        "snapshot_path":store.directory.join("published/state.bin")}),
    )
}
pub fn verify(
    key: &str,
    path: Option<&str>,
    expected_launch: Option<&str>,
) -> Result<ToolOutput, LinkError> {
    verify_in_store(
        &RuntimeStore::discover().map_err(error)?,
        key,
        path,
        expected_launch,
    )
}

/// Verify a caller copy whose bytes were already admitted and read by the MCP import boundary.
pub fn verify_with_copy_bytes(
    key: &str,
    copy_bytes: Option<&[u8]>,
    expected_launch: Option<&str>,
) -> Result<ToolOutput, LinkError> {
    verify_bytes_in_store(
        &RuntimeStore::discover().map_err(error)?,
        key,
        copy_bytes,
        expected_launch,
    )
}

pub(crate) fn verify_in_store(
    runtime: &RuntimeStore,
    key: &str,
    path: Option<&str>,
    expected_launch: Option<&str>,
) -> Result<ToolOutput, LinkError> {
    let (store, _) = Store::open(runtime, key, false).map_err(error)?;
    Ok(ToolOutput::Json(observe(
        &store,
        path,
        None,
        expected_launch,
    )?))
}

pub(crate) fn verify_bytes_in_store(
    runtime: &RuntimeStore,
    key: &str,
    copy_bytes: Option<&[u8]>,
    expected_launch: Option<&str>,
) -> Result<ToolOutput, LinkError> {
    let (store, _) = Store::open(runtime, key, false).map_err(error)?;
    Ok(ToolOutput::Json(observe(
        &store,
        None,
        copy_bytes,
        expected_launch,
    )?))
}
