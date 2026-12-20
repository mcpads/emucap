use crate::{
    args::SaveStateArgs, error_result, link_error_result, tool_output_result, SharedLink,
    ToolOutput,
};
use emucap::live::{link::LinkError, runtime::RuntimeStore, snapshot, tools};
use rmcp::{
    model::{CallToolResult, ProgressNotificationParam},
    service::{RequestContext, RoleServer},
};
use std::time::Duration;

use crate::request_ownership::{Admission, CancelOnDrop};

pub(crate) fn read_snapshot_copy(
    root: Option<&emucap::mcp_files::MemoryImportRoot>,
    path: Option<&str>,
) -> Result<Option<Vec<u8>>, CallToolResult> {
    let Some(path) = path else {
        return Ok(None);
    };
    let root = root.ok_or_else(|| {
        crate::invalid_request_result(format!(
            "snapshot copy import is disabled; set {} to an existing directory and restart the MCP server",
            emucap::mcp_files::EMUCAP_MEMORY_IMPORT_ROOT
        ))
    })?;
    root.read_bounded_file(
        std::path::Path::new(path),
        emucap::bundle::snapshot::MAX_SNAPSHOT_BYTES,
    )
    .map(Some)
    .map_err(|error| {
        crate::invalid_request_result(format!("snapshot copy import rejected: {error}"))
    })
}

pub(crate) fn marked_output_path(
    slot: &emucap::mcp_files::McpExportSlot,
    adapter: Option<&str>,
) -> Result<String, LinkError> {
    // MinGW's filesystem code can treat a verbatim drive path as relative.
    // Both the pending save and the calibrated output use this pinned slot.
    #[cfg(windows)]
    if matches!(
        adapter,
        Some("flycast-native" | "flycast" | "dolphin-native" | "dolphin")
    ) {
        let path = slot.windows_drive_path().map_err(save_export_error)?;
        return Ok(path.display().to_string());
    }
    #[cfg(not(windows))]
    let _ = adapter;
    Ok(slot.path().display().to_string())
}

pub(crate) struct AdapterSaveAuthority {
    main: emucap::mcp_files::McpExportSlot,
    _sidecar: Option<emucap::mcp_files::McpExportSlot>,
}

impl AdapterSaveAuthority {
    fn path(&self) -> String {
        self.main.path().display().to_string()
    }

    fn reserve(&self) -> Result<(), emucap::live::link::LinkError> {
        self.main.publish_new(&[]).map_err(save_export_error)?;
        Ok(())
    }

    pub(crate) fn save_for_recording(
        &self,
        link: &mut dyn emucap::live::link::EmulatorLink,
    ) -> Result<ToolOutput, LinkError> {
        let result =
            tools::save_state_for_recording_with_reservation(link, &self.path(), || self.reserve());
        self.finish(result)
    }

    pub(crate) fn save(
        &self,
        save: impl FnOnce(&str) -> Result<ToolOutput, LinkError>,
    ) -> Result<ToolOutput, LinkError> {
        self.reserve()?;
        self.finish(save(&self.path()))
    }

    fn finish(&self, result: Result<ToolOutput, LinkError>) -> Result<ToolOutput, LinkError> {
        // Only a terminal refusal releases the path. On a lost or unreadable reply
        // the producer may still write, even if the reservation is currently empty.
        if matches!(&result, Err(LinkError::Emulator { .. }))
            || matches!(&result, Ok(ToolOutput::Json(value)) if value["status"] == "failed")
        {
            let _ = self.main.remove_if_empty();
        }
        result
    }
}

fn save_export_error(error: std::io::Error) -> emucap::live::link::LinkError {
    emucap::live::link::LinkError::Protocol(format!(
        "failed to reserve save-state destination: {error}"
    ))
}

pub(crate) fn np2kai_sidecar_required(
    link: &mut dyn emucap::live::link::EmulatorLink,
) -> Result<bool, emucap::live::link::LinkError> {
    // Lazy direct and broker links use different protocol sentinels, but neither has a method
    // surface before its first status exchange.
    if link.capabilities().methods.is_empty() {
        link.call("status", serde_json::json!({}))?;
    }
    Ok(link.capabilities().identity.adapter.as_deref() == Some("np2kai-libretro"))
}

pub(crate) fn admit_adapter_save_authority(
    root: &emucap::mcp_files::McpExportRoot,
    requested: &str,
    np2kai_sidecar: bool,
) -> Result<AdapterSaveAuthority, emucap::live::link::LinkError> {
    let main = root
        .admit_new_file(std::path::Path::new(requested))
        .map_err(|error| {
            emucap::live::link::LinkError::Protocol(format!("save-state export rejected: {error}"))
        })?;
    let sidecar = if np2kai_sidecar {
        let mut path = main.path().as_os_str().to_os_string();
        path.push(".emucap.json");
        Some(
            root.admit_new_file(std::path::PathBuf::from(path))
                .map_err(|error| {
                    emucap::live::link::LinkError::Protocol(format!(
                        "save-state sidecar export rejected: {error}"
                    ))
                })?,
        )
    } else {
        None
    };
    Ok(AdapterSaveAuthority {
        main,
        _sidecar: sidecar,
    })
}

pub async fn save(
    link: SharedLink,
    args: SaveStateArgs,
    export_root: emucap::mcp_files::McpExportRoot,
    context: RequestContext<RoleServer>,
) -> CallToolResult {
    if args.mark_external_origin && (args.preserve_for_recording || args.snapshot_key.is_some()) {
        return error_result(
            "bad_params",
            "mark_external_origin takes a path and owns its preview and restore",
        );
    }
    if args.preserve_for_recording && args.snapshot_key.is_some() {
        return error_result(
            "bad_params",
            "snapshot_key and preserve_for_recording are distinct receipt classes",
        );
    }
    let cancellation = Admission::cancellation(&context);
    let _guard = CancelOnDrop(cancellation.clone());
    let worker_cancel = cancellation.clone();
    let admission = Admission::take(&context);
    let mut worker = tokio::task::spawn_blocking(move || {
        let _admission = admission;
        let mut link = link.lock().unwrap_or_else(|e| e.into_inner());
        let np2kai_sidecar = np2kai_sidecar_required(&mut *link)?;
        let admit = |path: &str| {
            export_root
                .admit_new_file(std::path::Path::new(path))
                .map_err(|error| {
                    emucap::live::link::LinkError::Protocol(format!(
                        "save-state export rejected: {error}"
                    ))
                })
        };
        if args.mark_external_origin {
            let export = admit(&args.path)?;
            let path =
                marked_output_path(&export, link.capabilities().identity.adapter.as_deref())?;
            let result = tools::save_marked_origin(&mut *link, &path);
            drop(export);
            result
        } else if args.preserve_for_recording {
            let export = admit_adapter_save_authority(&export_root, &args.path, np2kai_sidecar)?;
            export.save_for_recording(&mut *link)
        } else if snapshot::supported(&*link) {
            let key = args.snapshot_key.as_deref().ok_or_else(|| {
                emucap::live::link::LinkError::Protocol(
                    "snapshot_key is required before instruction snapshot saving".into(),
                )
            })?;
            snapshot::save_with_cancellation_in_export_root(
                &mut *link,
                &args.path,
                key,
                &RuntimeStore::discover()
                    .map_err(|e| emucap::live::link::LinkError::Protocol(e.to_string()))?,
                worker_cancel,
                &export_root,
            )
        } else if args.snapshot_key.is_some() {
            Err(emucap::live::link::LinkError::Protocol(
                "instruction snapshot capture is not advertised".into(),
            ))
        } else {
            // Adapter-backed saves may replace their destination. Reserve a fresh private leaf so
            // the only path they can replace is the one created for this operation.
            let export = admit_adapter_save_authority(&export_root, &args.path, np2kai_sidecar)?;
            export.save(|path| tools::save_state_with_key_fresh_outputs(&mut *link, path, None))
        }
    });
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    ticks.tick().await;
    let mut elapsed = 0;
    let mut cancelled = false;
    loop {
        tokio::select! {
            biased;
            result = &mut worker => return match result {
                Ok(Ok(ToolOutput::Json(v))) if v["status"] == "failed" => CallToolResult::structured_error(v),
                Ok(Ok(output)) => tool_output_result(output),
                Ok(Err(e)) => link_error_result(e),
                Err(e) => error_result("snapshot_worker", e),
            },
            _ = context.ct.cancelled(), if !cancelled => { cancellation.cancel(); cancelled = true; },
            _ = ticks.tick(), if !cancelled => {
                elapsed += 1;
                if let Some(token) = context.meta.get_progress_token() {
                    let note = ProgressNotificationParam::new(token, elapsed as f64).with_message("Saving snapshot");
                    if !matches!(tokio::time::timeout(Duration::from_secs(1), context.peer.notify_progress(note)).await, Ok(Ok(()))) {
                        cancellation.cancel(); cancelled = true;
                    }
                }
            }
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn marked_exports_use_the_admitted_drive_path_for_mingw_producers() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("저장 상태");
    std::fs::create_dir(&parent).unwrap();
    let exports = emucap::mcp_files::McpExportRoot::open(&parent).unwrap();
    for adapter in ["dolphin-native", "dolphin", "flycast-native", "flycast"] {
        for step in ["pending", "calibrated"] {
            let leaf = format!("{adapter}-{step}.bin");
            let slot = exports.admit_new_file(parent.join(&leaf)).unwrap();
            let native = marked_output_path(&slot, Some(adapter)).unwrap();
            assert!(!native.starts_with(r"\\?\"));
            let path = std::path::Path::new(&native);
            assert!(path.is_absolute());
            assert_eq!(path.file_name().unwrap(), leaf.as_str());
            assert_eq!(
                marked_output_path(&slot, None).unwrap(),
                slot.path().display().to_string()
            );
            assert_eq!(
                marked_output_path(&slot, Some("pcsx2")).unwrap(),
                slot.path().display().to_string()
            );
            std::fs::write(path, b"first").unwrap();
            assert_eq!(std::fs::read(slot.path()).unwrap(), b"first");
            assert!(marked_output_path(&slot, Some(adapter)).is_err());
        }
    }
}
