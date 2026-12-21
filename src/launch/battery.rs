//! Declared cartridge battery input shared by the managed launchers.

use std::path::Path;

/// Largest battery file accepted from a caller. Cartridge save memory is far smaller.
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;

fn invalid(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message.to_owned())
}

/// Read a caller's battery file once, so the placed bytes and the recorded digest agree.
pub fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err(invalid(&format!(
            "battery_path must be a regular file of at most {MAX_BYTES} bytes: {}",
            path.display()
        )));
    }
    std::fs::read(path)
}

/// Write the battery as `<directory>/<content stem>.<extension>`, where the host loads it for
/// `content`. `directory` is created when absent and must not be a symlink.
pub(super) fn place(
    directory: &Path,
    content: &str,
    extension: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    let stem = Path::new(content)
        .file_stem()
        .ok_or_else(|| invalid("content path has no file name for its battery file"))?;
    match std::fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(invalid("battery directory is not a private directory"));
        }
        Ok(_) => {}
        Err(_) => std::fs::create_dir(directory)?,
    }
    let mut name = stem.to_os_string();
    name.push(".");
    name.push(extension);
    crate::path_safety::atomic_write_file(&directory.join(name), bytes)
}

#[cfg(test)]
#[path = "battery_tests.rs"]
mod tests;
