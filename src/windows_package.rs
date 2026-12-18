//! Dependencies used by Windows hosts whose executable and core live in different directories.
//! Only fixed names from the supplied package may be copied or explicitly loaded.

use crate::{content_identity::hash_regular_file, path_safety};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Package {
    adapter: String,
    target: String,
    executable: String,
    files: BTreeMap<String, File>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    bytes: u64,
    sha256: String,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Windows native package identity mismatch",
    )
}

impl File {
    fn verify(&self, path: &Path) -> io::Result<()> {
        let (_, digest, length) = hash_regular_file(path, self.bytes)?;
        if length != self.bytes || digest != self.sha256 {
            return Err(invalid());
        }
        Ok(())
    }
}

fn dependency(root: &Path, adapter: &str, core: &Path, name: &str) -> io::Result<Option<File>> {
    let raw = match path_safety::read_bounded_regular_member(
        root,
        "NATIVE-PACKAGE.json",
        8 * 1024 * 1024,
    ) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let mut package: Package = serde_json::from_slice(&raw)?;
    if package.adapter != adapter
        || package.target != "windows-x86_64"
        || core.file_name() != Some(package.executable.as_ref())
    {
        return Err(invalid());
    }
    package
        .files
        .get(&package.executable)
        .ok_or_else(invalid)?
        .verify(core)?;
    // Older or statically linked builds may have no shared dependency.
    Ok(package.files.remove(name))
}

/// The private copy is the DLL load directory for the libretro core.
pub(crate) fn stage_np2kai(source: &Path, staged: &Path) -> io::Result<()> {
    const DLL: &str = "libwinpthread-1.dll";
    let root = source.parent().ok_or_else(invalid)?;
    let Some(member) = dependency(root, "np2kai", staged, DLL)? else {
        return Ok(());
    };
    let bytes =
        path_safety::read_bounded_regular_member(root, DLL, member.bytes.min(8 * 1024 * 1024))?;
    if bytes.len() as u64 != member.bytes || hex::encode(Sha256::digest(&bytes)) != member.sha256 {
        return Err(invalid());
    }
    let mut output = fs::File::create_new(staged.with_file_name(DLL))?;
    output.write_all(&bytes)?;
    let mut permissions = output.metadata()?.permissions();
    permissions.set_readonly(true);
    output.set_permissions(permissions)
}

pub(crate) fn mupen_sdl3(root: &Path, core: &Path) -> io::Result<Option<PathBuf>> {
    const DLL: &str = "SDL3.dll";
    let Some(member) = dependency(root, "mupen64plus", core, DLL)? else {
        return Ok(None);
    };
    let path = root.join(DLL);
    member.verify(&path)?;
    Ok(Some(path))
}

#[cfg(test)]
#[path = "windows_package_tests.rs"]
mod tests;
