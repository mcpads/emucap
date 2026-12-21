//! Stage the PC-9801RS writable drives and selected ROM sets before MAME opens them.
use super::{Launch, LaunchSpec};
use crate::bundle::recording_manifest::ContentIdentity;
use crate::content_identity::hash_regular_file;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn names(set: &str) -> &'static [&'static str] {
    match set {
        "pc9801rs" => &[
            "itf_rs.rom",
            "bios_rs.rom",
            "00000.rom",
            "c0000.rom",
            "c8000.rom",
            "d0000.rom",
            "e8000.rom",
            "f0000.rom",
            "f8000.rom",
            "font_rs.rom",
            "24256c-x01.bin",
            "24256c-x02.bin",
            "24256c-x03.bin",
            "24256c-x04.bin",
            "d8000.rom",
            "upd7220.bin",
        ],
        "upd7220" => &["upd7220.bin"],
        "pc9801_26" => &[
            "26k_wyka01_00.bin",
            "26k_wyka02_00.bin",
            "sound.rom",
            "sound_9821.rom",
        ],
        "pc9801_86" => &["sound_rx.rom", "sound_486mu.rom"],
        _ => &[],
    }
}
fn copy(src: &Path, dst: &Path) -> io::Result<ContentIdentity> {
    crate::path_safety::atomic_copy_file(&fs::canonicalize(src)?, dst)?;
    let (sha1, sha256, bytes) = hash_regular_file(dst, u64::MAX)?;
    Ok(ContentIdentity {
        sha1: Some(sha1),
        sha256: Some(sha256),
        bytes,
        path_hint: None,
    })
}
fn firmware(roots: &Path, home: &Path, board: &str) -> io::Result<(String, Value)> {
    let mut paths = Vec::new();
    let mut identity = Vec::new();
    for (index, dir) in roots
        .to_str()
        .ok_or_else(|| bad("invalid MAME ROM search path"))?
        .split(';')
        .enumerate()
    {
        let source = Path::new(dir);
        let target = home.join(format!("roms-{index}"));
        fs::create_dir(&target)?;
        paths.push(target.to_string_lossy().to_string());
        for set in ["pc9801rs", "upd7220", board]
            .into_iter()
            .filter(|s| !s.is_empty())
        {
            // These names are also serialized into the firmware digest.
            // Use a stable separator across hosts, including Windows.
            for file in ["zip", "7z"]
                .into_iter()
                .map(|e| format!("{set}.{e}"))
                .chain(names(set).iter().map(|name| format!("{set}/{name}")))
            {
                let src = source.join(&file);
                if !src.is_file() {
                    continue;
                }
                let dst = target.join(&file);
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent)?;
                }
                let content = copy(&src, &dst)?;
                identity.push(json!({"root_index":index,"name":file,"bytes":content.bytes,"sha256":content.sha256}));
            }
        }
    }
    if identity.is_empty() {
        return Err(bad("no pinned PC-9801RS firmware set found"));
    }
    Ok((paths.join(";"), json!(identity)))
}
pub(super) fn bind(
    launch: &Launch<'_>,
    home: &Path,
    rompath: &Path,
    board: &str,
    mut native: LaunchSpec,
    mut bridge: LaunchSpec,
) -> io::Result<(LaunchSpec, LaunchSpec)> {
    let identity = launch
        .runtime
        .map(|_| crate::launch::mame_host::build_identity(launch.binary, launch.repo_root))
        .transpose()?
        .flatten();
    let Some((build, raw)) = identity else {
        bridge = bridge.env("EMUCAP_PC98_RECORDING_LAUNCH", "");
        return Ok((native, bridge));
    };
    if launch.machine != "pc9801rs" || (!board.is_empty() && names(board).is_empty()) {
        bridge = bridge.env("EMUCAP_PC98_RECORDING_LAUNCH", "");
        return Ok((native, bridge));
    }
    let private = home.join("recording-media");
    fs::create_dir(&private)?;
    let (roms, firmware) = firmware(rompath, &private, board)?;
    let mut media = Vec::new();
    let mut components = Vec::new();
    for (option, device) in [("-flop1", "flop1"), ("-hard", "hard"), ("-flop2", "flop2")] {
        let Some(i) = native.args.iter().position(|v| v == option) else {
            continue;
        };
        let src = Path::new(&native.args[i + 1]);
        let leaf = src
            .file_name()
            .ok_or_else(|| bad("invalid PC98 drive image name"))?;
        let dir = private.join(device);
        fs::create_dir(&dir)?;
        let dst = dir.join(leaf);
        let content = copy(src, &dst)?;
        let path = fs::canonicalize(dst)?;
        native.args[i + 1] = path
            .to_str()
            .ok_or_else(|| bad("invalid drive path"))?
            .to_owned();
        components.push(json!({"device":device,"sha256":content.sha256,"bytes":content.bytes,"mount_generation":1,"mutation_generation":0,"backing_kind":if device=="hard"{"raw"}else{"floppy"}}));
        media.push(json!({"device":device,"path":path,"content":content}));
    }
    if media.is_empty() {
        return Err(bad("no PC98 mounted launch media"));
    }
    let i = native
        .args
        .iter()
        .position(|v| v == "-rompath")
        .ok_or_else(|| bad("PC98 MAME ROM path missing"))?;
    native.args[i + 1] = roms;
    if let Some(raw) = raw {
        native = native.env("EMUCAP_MAME_RAW_BIN", raw.to_string_lossy());
    }
    let components = json!({"machine":"pc9801rs","cbus0":board,"media":components});
    let digest = |v: &Value| -> io::Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(v)?)))
    };
    let host = json!({"upstream":build.upstream,"commit":build.commit,"binary_sha256":build.binary_sha256,
        "patchset_sha256":build.patchset_sha256,"firmware_manifest_sha256":digest(&firmware)?,
        "runtime_components_sha256":digest(&components)?,"firmware_manifest":firmware,"runtime_components":components});
    bridge = bridge.env(
        "EMUCAP_PC98_RECORDING_LAUNCH",
        json!({"host":host,"media":media}).to_string(),
    );
    Ok((native, bridge))
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
