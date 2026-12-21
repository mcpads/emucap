//! Preserve the relative library paths installed by the Unix package builder
//! when a managed launch moves an executable into a private generation.

use crate::{content_identity::hash_regular_file, path_safety};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

#[derive(Deserialize)]
struct Package {
    adapter: String,
    files: BTreeMap<String, Member>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Member {
    File { sha256: String, bytes: u64 },
    Link { symlink: String },
}

fn invalid(detail: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("native package: {detail}"),
    )
}

impl Member {
    fn verify_file(&self, path: &Path) -> io::Result<()> {
        let Self::File { sha256, bytes } = self else {
            return Err(invalid("expected a regular file"));
        };
        let (_, digest, size) = hash_regular_file(path, *bytes)?;
        if digest != *sha256 || size != *bytes {
            return Err(invalid("staged file differs from its manifest"));
        }
        Ok(())
    }
}

/// The launcher supplies the destination root. Never infer it by following a
/// path from the package, or import a local build's neighboring lib directory.
pub(super) fn stage(
    adapter: &str,
    source: &Path,
    staged: &Path,
    destination: &Path,
) -> io::Result<()> {
    let entry = source
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .unwrap_or(source);
    let Some(mut root) = entry.parent() else {
        return Ok(());
    };
    // Dolphin puts both frontends one level down, as does Mesen's publish tree.
    if matches!(adapter, "dolphin" | "mesen2") {
        if !matches!(
            root.file_name().and_then(|s| s.to_str()),
            Some("runtime" | "gui")
        ) {
            return Ok(());
        }
        root = root.parent().ok_or_else(|| invalid("missing root"))?;
    }
    let raw = match path_safety::read_bounded_regular_file_no_follow(
        &root.join("NATIVE-PACKAGE.json"),
        8 * 1024 * 1024,
    ) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let package: Package = serde_json::from_slice(&raw)?;
    let relative = source
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(|| invalid("invalid executable path"))?;
    if package.adapter != adapter {
        return Err(invalid("adapter mismatch"));
    }
    package
        .files
        .get(relative)
        .ok_or_else(|| invalid("executable absent from manifest"))?
        .verify_file(staged)?;
    super::replace_runtime_directory(&root.join("lib"), &destination.join("lib"), &[], |tmp| {
        package.copy_libraries(root, tmp)
    })
}

impl Package {
    fn copy_libraries(&self, root: &Path, tmp: &Path) -> io::Result<()> {
        let mut links = Vec::new();
        for (name, member) in &self.files {
            let Some(relative) = name.strip_prefix("lib/") else {
                continue;
            };
            if !path_safety::is_portable_relative_member(relative)
                || relative
                    .split('/')
                    .any(|part| part.is_empty() || part == ".")
            {
                return Err(invalid("unsafe library path"));
            }
            let path = tmp.join(relative);
            fs::create_dir_all(path.parent().unwrap())?;
            match member {
                Member::File { bytes, .. } => {
                    let file = path_safety::open_regular_member_no_follow(root, name)?;
                    if file.metadata()?.len() != *bytes {
                        return Err(invalid("library size mismatch"));
                    }
                    let mut output = fs::File::create_new(&path)?;
                    io::copy(&mut file.take(*bytes), &mut output)?;
                    member.verify_file(&path)?;
                }
                Member::Link { symlink } => {
                    let source = root.join(name);
                    if !path_safety::is_portable_relative_member(symlink)
                        || super::has_symlink_component_under(root, source.parent().unwrap())
                        || fs::read_link(source)? != Path::new(symlink)
                    {
                        return Err(invalid("invalid library link"));
                    }
                    links.push((path, symlink));
                }
            }
        }
        // Framework links are relative. Install them last so no file write
        // can traverse a link, then reject dangling links and cycles.
        for (path, target) in &links {
            std::os::unix::fs::symlink(target, path)?;
        }
        for (path, _) in links {
            fs::canonicalize(path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "packaged_libraries_tests.rs"]
mod tests;
