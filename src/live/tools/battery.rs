use super::*;
use sha2::{Digest, Sha256};

/// Largest battery file accepted from an adapter. Cartridge save memory is far smaller.
const MAX_BATTERY_BYTES: u64 = 16 * 1024 * 1024;

/// Have the host write the cartridge battery file, then identify the bytes it wrote.
pub fn save_battery(link: &mut dyn EmulatorLink) -> Result<ToolOutput, LinkError> {
    let reply = link.call("save_battery", json!({}))?;
    let path = reply
        .get("path")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| LinkError::Protocol("save_battery reply names no file".into()))?;
    let unreadable = |error: std::io::Error| {
        LinkError::Protocol(format!("battery file {path} is unreadable: {error}"))
    };
    let metadata = std::fs::symlink_metadata(path).map_err(unreadable)?;
    if !metadata.is_file() || metadata.len() > MAX_BATTERY_BYTES {
        return Err(LinkError::Protocol(format!(
            "battery file {path} is not a regular file of at most {MAX_BATTERY_BYTES} bytes"
        )));
    }
    let bytes = std::fs::read(path).map_err(unreadable)?;
    Ok(ToolOutput::Json(json!({
        "path": path,
        "bytes": bytes.len(),
        "sha256": hex::encode(Sha256::digest(&bytes)),
    })))
}

#[cfg(test)]
#[path = "battery_tests.rs"]
mod tests;
