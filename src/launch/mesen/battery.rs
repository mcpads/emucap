//! Declared cartridge battery input for a managed Mesen launch.

use super::PreparedPortable;

/// Place the battery where the host loads it for `content`, before the process starts.
pub(super) fn place(
    portable: &PreparedPortable,
    content: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    let data = portable.settings.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "portable Mesen settings have no data directory",
        )
    })?;
    crate::launch::battery::place(&data.join("Saves"), content, "srm", bytes)
}

#[cfg(test)]
#[path = "battery_tests.rs"]
mod tests;
