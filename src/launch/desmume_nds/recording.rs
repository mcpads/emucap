//! Bind interpreter recording to the pinned CLI and the cartridge bytes it will open.
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

use super::{Launch, LaunchSpec};
use crate::bundle::recording_manifest::ContentIdentity;
use crate::content_identity::hash_regular_file;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Build {
    upstream: String,
    commit: String,
    patchset_sha256: String,
    binary_sha256: String,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn host(binary: &Path) -> io::Result<Option<Value>> {
    let sidecar = super::super::native_build_metadata_path(binary, "emucap-desmume-build.json");
    let bytes = match crate::path_safety::read_bounded_regular_file_no_follow(&sidecar, 8192) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let build: Build = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let lock = include_str!("../../../adapters/desmume-nds/upstream.lock");
    let field = |key| {
        lock.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
    };
    if field("DESMUME_REPO") != Some(&build.upstream)
        || field("DESMUME_COMMIT") != Some(&build.commit)
        || field("DESMUME_PATCHSET_SHA256") != Some(&build.patchset_sha256)
        || hash_regular_file(&fs::canonicalize(binary)?, u64::MAX)?.1 != build.binary_sha256
    {
        return Err(invalid(
            "DeSmuME executable or source differs from the pinned build",
        ));
    }
    // The managed CLI supplies no external BIOS or firmware switches. Its HLE and
    // generated firmware defaults are part of the hashed executable.
    let boot = json!({"arm7_bios":"internal","arm9_bios":"internal","boot":"direct",
        "firmware":"internal_default","binary_sha256":build.binary_sha256});
    let firmware_manifest_sha256 = hex::encode(Sha256::digest(serde_json::to_vec(&boot)?));
    Ok(Some(
        json!({"upstream":build.upstream,"commit":build.commit,
        "patchset_sha256":build.patchset_sha256,"binary_sha256":build.binary_sha256,
        "firmware_manifest":boot,"firmware_manifest_sha256":firmware_manifest_sha256}),
    ))
}

pub(super) fn bind(
    l: &Launch<'_>,
    mut native: LaunchSpec,
    bridge: LaunchSpec,
) -> io::Result<(LaunchSpec, LaunchSpec)> {
    let identity = match l.runtime {
        Some(_) => host(l.binary)?,
        None => None,
    };
    let Some(host) = identity else {
        return Ok((
            native
                .env("EMUCAP_NDS_CARTRIDGE_SHA256", "")
                .env("EMUCAP_NDS_FIRMWARE_SHA256", ""),
            bridge
                .env("EMUCAP_NDS_HOST_BUILD", "")
                .env("EMUCAP_NDS_CONTENT_IDENTITY", ""),
        ));
    };
    let source = Path::new(l.content);
    let name = source
        .file_name()
        .ok_or_else(|| invalid("NDS cartridge lacks filename"))?;
    let directory = l
        .log_path
        .parent()
        .ok_or_else(|| invalid("NDS launch lacks generation directory"))?
        .join("recording-rom");
    let target = directory.join(name);
    let arg = native
        .args
        .last_mut()
        .filter(|v| v.as_str() == l.content)
        .ok_or_else(|| invalid("unexpected NDS cartridge argument"))?;
    fs::create_dir(&directory)?;
    let staged = (|| {
        crate::path_safety::atomic_copy_file(source, &target)?;
        hash_regular_file(&target, u64::MAX)
    })();
    let (sha1, sha256, bytes) = match staged {
        Ok(identity) => identity,
        Err(error) => {
            let _ = fs::remove_dir_all(&directory);
            return Err(error);
        }
    };
    *arg = target.to_string_lossy().into_owned();
    native = native
        .env("EMUCAP_NDS_CARTRIDGE_SHA256", sha256.as_str())
        .env(
            "EMUCAP_NDS_FIRMWARE_SHA256",
            host["firmware_manifest_sha256"]
                .as_str()
                .expect("computed firmware identity"),
        );
    let content = ContentIdentity {
        sha1: Some(sha1),
        sha256: Some(sha256),
        bytes,
        path_hint: None,
    };
    Ok((
        native,
        bridge
            .env("EMUCAP_NDS_HOST_BUILD", host.to_string())
            .env("EMUCAP_NDS_CONTENT_IDENTITY", json!(content).to_string()),
    ))
}
