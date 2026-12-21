use super::{link::EmulatorIdentity, runtime::CurrentManifest};
use crate::bundle::recording_manifest::{ContentIdentity, RuntimeIdentity};
use serde_json::Value;
use std::{fs, path::Path};

pub(super) fn runtime_identity(
    identity: &EmulatorIdentity,
    current: &CurrentManifest,
    revision: &str,
    max_bytes: u64,
) -> Result<RuntimeIdentity, std::io::Error> {
    let content_path = Path::new(&current.content);
    let content = if let Some(initial) = &current.initial_file_identity {
        let digest_is_valid = |digest: &Option<String>, length: usize| {
            digest
                .as_ref()
                .is_some_and(|s| s.len() == length && s.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        if current.content_identity.is_some()
            || !digest_is_valid(&initial.sha256, 64)
            || !digest_is_valid(&initial.sha1, 40)
            || initial.bytes == 0
        {
            return Err(std::io::Error::other(
                "invalid initial writable-media identity",
            ));
        }
        initial.clone()
    } else if current.adapter == "np2kai" {
        return Err(std::io::Error::other(
            "NP2kai launch lacks its initial HDI identity",
        ));
    } else if let Some(graph) = current.content_identity.as_ref() {
        ContentIdentity {
            sha1: None,
            sha256: Some(graph.digest.clone()),
            bytes: graph.size,
            path_hint: content_path
                .file_name()
                .and_then(|value| value.to_str())
                .map(String::from),
        }
    } else {
        let metadata = fs::symlink_metadata(content_path)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(std::io::Error::other("artifact must be a regular file"));
        }
        let (sha1, sha256, bytes) =
            crate::content_identity::hash_regular_file(content_path, max_bytes)?;
        ContentIdentity {
            sha1: Some(sha1),
            sha256: Some(sha256),
            bytes,
            path_hint: content_path
                .file_name()
                .and_then(|value| value.to_str())
                .map(String::from),
        }
    };
    let host = identity
        .host_build
        .as_ref()
        .and_then(Value::as_object)
        .ok_or_else(|| std::io::Error::other("emulator host identity is missing"))?;
    let field = |name: &str| {
        host.get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(String::from)
            .ok_or_else(|| std::io::Error::other(format!("emulator host identity lacks {name}")))
    };
    let upstream = field("commit")?;
    let patchset = field("patchset_sha256")?;
    let binary = field("binary_sha256")?;
    Ok(RuntimeIdentity {
        system: current.system.clone(),
        adapter_id: identity
            .adapter
            .clone()
            .ok_or_else(|| std::io::Error::other("adapter identity is missing"))?,
        server_build: crate::build_identity::BUILD_HASH.into(),
        adapter_build: identity
            .build
            .clone()
            .ok_or_else(|| std::io::Error::other("adapter build is missing"))?,
        emulator_id: host
            .get("upstream")
            .and_then(Value::as_str)
            .unwrap_or("emulator-host")
            .to_string(),
        emulator_build: binary,
        emulator_upstream_revision: upstream,
        emulator_patchset_sha256: patchset,
        firmware_manifest_sha256: host
            .get("firmware_manifest_sha256")
            .map(|_| field("firmware_manifest_sha256"))
            .transpose()?,
        loaded_rom_regions_sha256: host
            .get("loaded_rom_regions_sha256")
            .map(|_| field("loaded_rom_regions_sha256"))
            .transpose()?,
        runtime_components_sha256: host
            .get("runtime_components_sha256")
            .map(|_| field("runtime_components_sha256"))
            .transpose()?,
        execution_profile: current.execution_profile.clone(),
        battery_sha256: current
            .battery_input
            .as_ref()
            .map(|battery| battery.sha256.clone()),
        launch_id: current.launch_id.clone(),
        capability_revision: revision.into(),
        content,
    })
}
