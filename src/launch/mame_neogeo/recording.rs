//! Provenance for bounded recording on a managed MAME host.
use std::{fs, io, path::Path};

use serde_json::{json, Value};

use super::{Launch, LaunchSpec, NeoGeoSystem};
use crate::bundle::recording_manifest::ContentIdentity;
use crate::content_identity::hash_regular_file;

pub(super) use crate::launch::mame_host::build_identity;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
/// Use the selected archive first. Preserve MAME's original search path for parent and
/// device ROMs. The native startup region manifest additionally identifies their loaded bytes.
pub(super) fn bind(
    launch: &Launch<'_>,
    system: NeoGeoSystem,
    home: &Path,
    mut native: LaunchSpec,
    mut bridge: LaunchSpec,
) -> io::Result<(LaunchSpec, LaunchSpec)> {
    let identity = match launch.runtime {
        Some(_) => build_identity(launch.binary, launch.repo_root)?,
        None => None,
    };
    let Some((build, raw)) = identity else {
        // An inherited environment must not supply provenance for an unverified host.
        bridge = bridge
            .env("EMUCAP_NEOGEO_HOST_BUILD", "")
            .env("EMUCAP_NEOGEO_CONTENT_IDENTITY", "");
        return Ok((native, bridge));
    };
    if let Some(raw) = raw {
        native = native.env("EMUCAP_MAME_RAW_BIN", raw.to_string_lossy());
    }
    let archives = home.join("recording-roms");
    fs::create_dir(&archives)?;
    let (firmware, content) = match stage_archives(launch, system, &archives) {
        Ok(identities) => identities,
        Err(error) => {
            let _ = fs::remove_dir_all(&archives);
            return Err(error);
        }
    };
    let path = native
        .args
        .windows(2)
        .position(|pair| pair[0] == "-rompath")
        .ok_or_else(|| invalid("MAME launch has no ROM search path"))?
        + 1;
    native.args[path] = format!("{};{}", archives.display(), native.args[path]);
    let host: Value = json!({"upstream":build.upstream,"commit":build.commit,"binary_sha256":build.binary_sha256,
                             "patchset_sha256":build.patchset_sha256,"firmware_manifest_sha256":firmware});
    bridge = bridge
        .env("EMUCAP_NEOGEO_HOST_BUILD", host.to_string())
        .env("EMUCAP_NEOGEO_CONTENT_IDENTITY", json!(content).to_string());
    Ok((native, bridge))
}

fn stage_archives(
    launch: &Launch<'_>,
    system: NeoGeoSystem,
    archives: &Path,
) -> io::Result<(String, ContentIdentity)> {
    let staged_bios = archives.join(system.bios_name());
    crate::path_safety::atomic_copy_file(launch.bios, &staged_bios)?;
    let firmware = hash_regular_file(&staged_bios, u64::MAX)?.1;
    let content = if system == NeoGeoSystem::Cd {
        // Control already acquired the approved CUE and tracks into this generation.
        let graph = crate::cue::graph_identity(launch.content)?;
        ContentIdentity {
            sha1: None,
            sha256: Some(graph.sha256),
            bytes: graph.size,
            path_hint: None,
        }
    } else {
        // MAME searches by its normalized driver or software-list name.
        let name = super::zip_stem(launch.content, "cartridge archive", "MAME set")?;
        let staged = archives.join(format!("{name}.zip"));
        if staged != staged_bios {
            crate::path_safety::atomic_copy_file(launch.content, &staged)?;
        } else if fs::canonicalize(launch.bios)? != fs::canonicalize(launch.content)? {
            return Err(invalid(
                "two different Neo Geo archives have the same staging name",
            ));
        }
        let (sha1, sha256, bytes) = hash_regular_file(&staged, u64::MAX)?;
        ContentIdentity {
            sha1: Some(sha1),
            sha256: Some(sha256),
            bytes,
            path_hint: None,
        }
    };
    Ok((firmware, content))
}
