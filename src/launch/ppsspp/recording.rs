//! Bind the managed headless interpreter to the selected binary, VFS data and boot image.
use super::Launch;
use crate::content_identity::hash_regular_file;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Build {
    upstream: String,
    commit: String,
    patchset_sha256: String,
    binary_sha256: String,
    assets_sha256: String,
}

pub(super) struct RecordingFiles {
    pub assets: PathBuf,
    pub boot: PathBuf,
    pub identity: String,
    pub content_sha256: String,
}

fn copy_checked(source: &Path, target: &Path) -> io::Result<String> {
    let original = hash_regular_file(source, u64::MAX)?;
    crate::path_safety::atomic_copy_file(source, target)?;
    let copied = hash_regular_file(target, u64::MAX)?;
    if copied != original {
        return Err(io::Error::other(
            "PPSSPP selected file changed during staging",
        ));
    }
    Ok(copied.1)
}

// Overlap the per-file syncs while bounding the number of open files and
// outstanding writes per launch on hosts with many logical CPUs.
const ASSET_COPY_WORKERS: usize = 8;

fn plan_assets(
    source: &Path,
    target: &Path,
    rel: &Path,
    paths: &mut Vec<String>,
) -> io::Result<()> {
    for entry in fs::read_dir(source.join(rel))? {
        let entry = entry?;
        let child = rel.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            fs::create_dir(target.join(&child))?;
            plan_assets(source, target, &child, paths)?;
        } else if kind.is_file() {
            let key = child
                .to_str()
                .ok_or_else(|| io::Error::other("invalid PPSSPP asset name"))?;
            // Reserve paths in the new private generation before any worker
            // can replace them. The destination may fold case or Unicode.
            fs::File::create_new(target.join(&child))?;
            paths.push(key.replace(std::path::MAIN_SEPARATOR, "/"));
        } else {
            return Err(io::Error::other("unsupported entry in PPSSPP asset tree"));
        }
    }
    Ok(())
}

fn copy_assets(source: &Path, target: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut paths = Vec::new();
    plan_assets(source, target, Path::new(""), &mut paths)?;
    copy_planned_assets(source, target, &paths)
}

fn copy_planned_assets(
    source: &Path,
    target: &Path,
    paths: &[String],
) -> io::Result<BTreeMap<String, String>> {
    let count = ASSET_COPY_WORKERS.min(paths.len());

    // Scoped workers finish before launch or cleanup, even on a spawn or
    // copy error. Only the caller assembles the sorted build identity.
    std::thread::scope(|scope| {
        let mut workers = Vec::with_capacity(count);
        for lane in 0..count {
            let members = paths.iter().skip(lane).step_by(count);
            workers.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                members
                    .map(|key| {
                        let input = crate::path_safety::regular_member_path(source, key)?;
                        let output = crate::path_safety::regular_member_path(target, key)?;
                        let digest = copy_checked(&input, &output)?;
                        Ok((key.clone(), digest))
                    })
                    .collect::<io::Result<Vec<_>>>()
            })?);
        }
        let mut files = BTreeMap::new();
        for worker in workers {
            let batch = worker
                .join()
                .map_err(|_| io::Error::other("PPSSPP asset worker panicked"))??;
            files.extend(batch);
        }
        Ok(files)
    })
}

pub(super) fn prepare(l: &Launch, home: &Path) -> io::Result<Option<RecordingFiles>> {
    if l.display || l.runtime.is_none() {
        return Ok(None);
    }
    let binary = l.binary.canonicalize()?;
    let parent = binary
        .parent()
        .ok_or_else(|| io::Error::other("missing PSP executable directory"))?;
    let sidecar = parent.join("emucap-ppsspp-build.json");
    let raw =
        match crate::path_safety::read_bounded_utf8_regular_file_no_follow(&sidecar, 64 * 1024) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
    let build: Build = serde_json::from_str(&raw)?;
    let lock = include_str!("../../../adapters/ppsspp/upstream.lock");
    for (key, actual) in [
        ("PPSSPP_REPO", &build.upstream),
        ("PPSSPP_COMMIT", &build.commit),
        ("PPSSPP_PATCHSET_SHA256", &build.patchset_sha256),
    ] {
        if !lock
            .lines()
            .any(|line| line.split_once('=') == Some((key, actual.as_str())))
        {
            return Err(io::Error::other(
                "PPSSPP recording build differs from the pinned source",
            ));
        }
    }
    if hash_regular_file(&binary, u64::MAX)?.1 != build.binary_sha256 {
        return Err(io::Error::other(
            "PPSSPP executable differs from its build metadata",
        ));
    }
    let source = parent.join("assets");
    if !fs::symlink_metadata(&source)?.is_dir() || !source.join("flash0").is_dir() {
        return Err(io::Error::other("PPSSPP firmware assets unavailable"));
    }
    let assets = home.join("recording-assets");
    fs::create_dir(&assets)?;
    let files = copy_assets(&source, &assets)?;
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&files)?));
    if digest != build.assets_sha256 {
        return Err(io::Error::other(
            "PPSSPP staged VFS differs from the build metadata",
        ));
    }
    let original = Path::new(l.content);
    let filename = original
        .file_name()
        .ok_or_else(|| io::Error::other("missing PSP boot filename"))?;
    let boot = home.join("recording-media").join(filename);
    let content_sha256 = copy_checked(original, &boot)?;
    let runtime_digest = if l.repeatable {
        hex::encode(Sha256::digest(serde_json::to_vec(
            &json!({"assets_sha256":digest,"rtc_conditions_sha256":super::REPEATABLE_CONDITIONS_SHA256}),
        )?))
    } else {
        digest.clone()
    };
    let identity = json!({
        "primary_content_sha256":content_sha256, "host_binary_sha256": build.binary_sha256,
        "host_patchset_sha256":build.patchset_sha256, "host_source_commit":build.commit,
        "runtime_components_sha256":runtime_digest,"assets_sha256":digest, "upstream":build.upstream,
    })
    .to_string();
    Ok(Some(RecordingFiles {
        assets,
        boot,
        identity,
        content_sha256,
    }))
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
