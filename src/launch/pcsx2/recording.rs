//! Stage the BIOS inputs which PCSX2 resolves relative to the configured BIOS.
use super::{read_build_metadata, Launch};
use crate::content_identity::hash_regular_file;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

pub(super) struct RecordingFiles {
    pub bios: PathBuf,
    pub boot: PathBuf,
    pub identity: String,
}

fn copy_checked(source: &Path, destination: &Path) -> io::Result<String> {
    let before = hash_regular_file(source, u64::MAX)?;
    crate::path_safety::atomic_copy_file(source, destination)?;
    if hash_regular_file(destination, u64::MAX)? != before {
        return Err(io::Error::other(
            "PS2 recording source changed during staging",
        ));
    }
    Ok(before.1)
}

fn optional_firmware(bios: &Path, extension: &str) -> io::Result<Option<PathBuf>> {
    let simple = bios.with_extension(extension);
    if matches!(extension, "rom1" | "rom2") {
        let mut appended = OsString::from(bios);
        appended.push(".");
        appended.push(extension);
        for path in [PathBuf::from(appended), simple] {
            match fs::metadata(&path) {
                Ok(meta) if meta.is_file() && meta.len() != 0 => return Ok(Some(path)),
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
        }
        return Ok(None);
    }
    if simple.is_file() {
        return Ok(Some(simple));
    }
    let dir = bios
        .parent()
        .ok_or_else(|| io::Error::other("missing BIOS directory"))?;
    let name = simple
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("invalid BIOS filename"))?;
    let mut found = None;
    for file in fs::read_dir(dir)? {
        let file = file?;
        if file
            .file_name()
            .to_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
        {
            if found.is_some() {
                return Err(io::Error::other("ambiguous BIOS sidecar name"));
            }
            found = Some(file.path());
        }
    }
    Ok(found)
}

pub(super) fn prepare(l: &Launch) -> io::Result<Option<RecordingFiles>> {
    if l.runtime.is_none()
        || !l.elf_entry
            && !l.bios_reset
            && l.secondary.is_none()
            && std::env::var("EMUCAP_PCSX2_EE_ENGINE").as_deref() != Ok("interpreter")
    {
        return Ok(None);
    }
    let source = Path::new(l.content);
    let host = read_build_metadata(l.binary)?;
    let dir = super::super::emu_generation_dir("pcsx2", l.port, l.runtime)?;
    let firmware = dir.join("recording-bios");
    crate::private_fs::ensure_private_dir_tree(&dir, &firmware)?;
    let bios = firmware.join(
        l.bios
            .file_name()
            .ok_or_else(|| io::Error::other("missing selected BIOS name"))?,
    );
    let mut members = BTreeMap::new();
    members.insert("bios", copy_checked(l.bios, &bios)?);
    for key in ["rom1", "rom2", "nvm", "mec"] {
        if let Some(path) = optional_firmware(l.bios, key)? {
            members.insert(key, copy_checked(&path, &bios.with_extension(key))?);
        }
    }
    let firmware_hash = hex::encode(Sha256::digest(serde_json::to_vec(&members)?));
    let parent = l
        .binary
        .parent()
        .ok_or_else(|| io::Error::other("missing PCSX2 executable directory"))?;
    let resources = if parent.ends_with("Contents/MacOS") {
        parent.parent().unwrap().join("Resources")
    } else {
        parent.join("resources")
    };
    let mut components = BTreeMap::new();
    for name in ["GameIndex.yaml", "patches.zip"] {
        components.insert(name, hash_regular_file(&resources.join(name), u64::MAX)?.1);
    }
    if components["patches.zip"] != host.patches_archive_sha256 {
        return Err(io::Error::other(
            "PCSX2 built-in patches differ from verified build",
        ));
    }
    let (boot, content) = if let Some(expected) = l.content_graph {
        // The MCP launcher admitted and staged each named member before creating this session.
        let staged =
            crate::content_identity::identify_composite_content_for_adapter(source, Some("pcsx2"))?;
        if staged.as_ref() != Some(expected) {
            return Err(io::Error::other(
                "staged PS2 media graph differs from its approved identity",
            ));
        }
        (source.to_path_buf(), expected.digest.clone())
    } else {
        let boot = dir.join("recording-media").join(
            source
                .file_name()
                .ok_or_else(|| io::Error::other("missing boot media name"))?,
        );
        let digest = copy_checked(source, &boot)?;
        (boot, digest)
    };
    // PCSX2 resolves its Unix host: root with realpath(), then allows the boot
    // ELF by comparing that absolute spelling with the configured override.
    // A spelling such as /tmp versus /private/tmp otherwise boots only the BIOS.
    #[cfg(unix)]
    let boot = boot.canonicalize()?;
    let identity =
        json!({"primary_content_sha256":content, "host_binary_sha256":host.binary_sha256,
        "host_patchset_sha256":host.patchset_sha256, "host_source_commit":host.commit,
        "runtime_components_sha256":hex::encode(Sha256::digest(serde_json::to_vec(&components)?)),
        "firmware_manifest_sha256":firmware_hash,"firmware_members":members,"upstream":host.upstream})
        .to_string();
    Ok(Some(RecordingFiles {
        bios,
        boot,
        identity,
    }))
}
