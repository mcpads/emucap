use crate::args::LaunchArgs;
use emucap::live::runtime::BatteryIdentity;

#[derive(Debug, Default)]
pub(super) struct DeclaredBattery {
    pub(super) bytes: Option<Vec<u8>>,
    pub(super) identity: Option<BatteryIdentity>,
}

/// Read the caller's declared battery file once and identify its bytes.
pub(super) fn declared(
    args: &LaunchArgs,
    import_root: Option<&emucap::mcp_files::MemoryImportRoot>,
) -> std::io::Result<DeclaredBattery> {
    let Some(path) = args.battery_path.as_deref() else {
        return Ok(DeclaredBattery::default());
    };
    let root = import_root.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "battery_path is disabled; set {} to an existing directory and restart Control MCP",
                emucap::mcp_files::EMUCAP_MEMORY_IMPORT_ROOT
            ),
        )
    })?;
    let bytes = root.read_bounded_file(
        std::path::Path::new(path),
        emucap::launch::battery::MAX_BYTES,
    )?;
    let identity = BatteryIdentity {
        bytes: bytes.len() as u64,
        sha256: hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes)),
    };
    Ok(DeclaredBattery {
        bytes: Some(bytes),
        identity: Some(identity),
    })
}

/// Where a declared battery file is accepted, for `launch_plan` and launch admission.
pub(super) fn supported(adapter: &str, system: &str) -> bool {
    matches!((adapter, system), ("mesen2", "snes") | ("mednafen", "md"))
}

pub(super) fn contract(adapter: &str, system: &str) -> serde_json::Value {
    if !supported(adapter, system) {
        return serde_json::Value::Null;
    }
    let without = if adapter == "mesen2" {
        "execution_profile=repeatable starts with no battery file; other launches keep the generation's own file"
    } else {
        "every launch starts with no battery file"
    };
    serde_json::json!({
        "supported": true,
        "supply_with": "launch(..., battery_path:FILE)",
        "file_root_env": emucap::mcp_files::EMUCAP_MEMORY_IMPORT_ROOT,
        "file_policy": "regular_single_link_no_symlink_components",
        "recorded_as": ["launch.battery_input", "status.runtime_instance.battery_input", "recording manifest runtime.battery_sha256"],
        "write_with": "debug(operation=\"save_battery\") while frozen",
        "without_battery_path": without,
    })
}
