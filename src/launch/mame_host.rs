//! Verify the executable, wrapper and pinned MAME source before managed capture.
use crate::content_identity::hash_regular_file;
use serde::Deserialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Build {
    pub(crate) upstream: String,
    pub(crate) commit: String,
    pub(crate) binary_sha256: String,
    pub(crate) patchset_sha256: String,
    wrapper_sha256: Option<String>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn build_identity(
    binary: &Path,
    repo_root: &Path,
) -> io::Result<Option<(Build, Option<PathBuf>)>> {
    let sidecar = super::native_build_metadata_path(binary, "emucap-mame-build.json");
    let metadata = match crate::path_safety::read_bounded_regular_file_no_follow(&sidecar, 8192) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let build: Build = serde_json::from_slice(&metadata).map_err(io::Error::other)?;
    let lock = fs::read_to_string(repo_root.join("adapters/mame-pc98/upstream.lock"))?;
    let field = |key: &str| {
        lock.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(name, value)| (name == key).then_some(value))
            .ok_or_else(|| invalid("MAME source lock is incomplete"))
    };
    let pinned_patchset = build.patchset_sha256 == field("MAME_LOCK_PATCHSET_SHA256")?
        || ["0022", "0023", "0024", "0025", "0026", "0027", "0028"]
            .iter()
            .any(|version| {
                let pinned = |part: &str| field(&format!("MAME_LOCK_{version}_{part}_SHA256")).ok();
                pinned("PATCHSET") == Some(build.patchset_sha256.as_str())
                    && pinned("BINARY") == Some(build.binary_sha256.as_str())
                    && build
                        .wrapper_sha256
                        .as_deref()
                        .is_some_and(|sha| pinned("WRAPPER") == Some(sha))
            });
    if build.upstream != field("MAME_LOCK_URL")?
        || build.commit
            != format!(
                "{}@sha256:{}",
                field("MAME_LOCK_TAG")?,
                field("MAME_LOCK_SHA256")?
            )
        || !pinned_patchset
    {
        return Err(invalid(
            "MAME build metadata differs from the pinned source or patches",
        ));
    }
    let selected = fs::canonicalize(binary)?;
    let (_, sha, _) = hash_regular_file(&selected, u64::MAX)?;
    let raw = if sha == build.binary_sha256 {
        None
    } else if build.wrapper_sha256.as_ref() == Some(&sha) {
        let path = match std::env::var_os("EMUCAP_MAME_RAW_BIN").filter(|p| !p.is_empty()) {
            Some(selected) => PathBuf::from(selected),
            None => sidecar.with_file_name("mame.raw"),
        };
        let raw = fs::canonicalize(path)?;
        if hash_regular_file(&raw, u64::MAX)?.1 != build.binary_sha256 {
            return Err(invalid(
                "MAME executable selected by the wrapper differs from the sidecar",
            ));
        }
        Some(raw)
    } else {
        return Err(invalid("MAME executable differs from its build sidecar"));
    };
    Ok(Some((build, raw)))
}
