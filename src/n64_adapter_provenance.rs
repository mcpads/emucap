//! Identity of the R4300 core, attached plugins, shared data and ROM_OPEN input.
use super::{platform_library, N64Error, N64Result};
use crate::bundle::recording_manifest::ContentIdentity;
use crate::content_identity::hash_regular_file;
use crate::launch::mupen64plus::{read_build_metadata, validate_build_metadata};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub(super) struct RecordingIdentity {
    image: Vec<u8>,
    order: crate::n64_cartridge::ByteOrder,
    pub(super) host: Value,
    pub(super) content: ContentIdentity,
}

impl RecordingIdentity {
    pub(super) fn from_cartridge(host: Value, rom: Vec<u8>) -> N64Result<Self> {
        let order = crate::n64_cartridge::ByteOrder::from_image(&rom)
            .map_err(|e| N64Error::BadState(e.to_string()))?;
        Ok(Self {
            host,
            content: ContentIdentity {
                sha1: Some(hex::encode(sha1::Sha1::digest(&rom))),
                sha256: Some(hex::encode(Sha256::digest(&rom))),
                bytes: rom.len() as u64,
                path_hint: None,
            },
            image: rom,
            order,
        })
    }

    pub(super) fn fetch_source(&self, physical: u64, opcode: u64) -> Option<Value> {
        let (offsets, image_word) = self.order.fetch(&self.image, physical)?;
        Some(
            json!({"media_sha256":self.content.sha256, "byte_order":self.order,
            "file_byte_offsets":offsets, "image_word":image_word, "matches_image":u64::from(image_word)==opcode}),
        )
    }
}

pub(super) const PLUGINS: [(std::ffi::c_int, &str); 3] = [
    (super::M64PLUGIN_GFX, "mupen64plus-video-rice"),
    (super::M64PLUGIN_INPUT, "mupen64plus-input-sdl"),
    (super::M64PLUGIN_RSP, "mupen64plus-rsp-hle"),
];
const DATA: [&str; 5] = [
    "mupen64plus.ini",
    "InputAutoCfg.ini",
    "RiceVideoLinux.ini",
    "font.ttf",
    "mupencheat.txt",
];

pub(super) fn seal_components(host: &mut Value) -> N64Result<()> {
    let bytes = serde_json::to_vec(&host["runtime_components"]).map_err(std::io::Error::other)?;
    host["runtime_components_sha256"] = json!(hex::encode(Sha256::digest(bytes)));
    Ok(())
}

pub(super) fn verified_host(root: &Path, shared_data: &Path) -> N64Result<Option<Value>> {
    let meta = read_build_metadata(root)?;
    let Some(core) = meta.core_sha256.as_deref() else {
        if meta.plugin_sha256.is_empty() && meta.data_sha256.is_empty() {
            return Ok(None);
        }
        return Err(N64Error::BadState("incomplete N64 core identity".into()));
    };
    validate_build_metadata(&meta, include_str!("../adapters/mupen64plus/upstream.lock"))?;
    let digest = |path: &Path| -> N64Result<String> {
        Ok(hash_regular_file(&fs::canonicalize(path)?, u64::MAX)?.1)
    };
    if digest(&platform_library(root, "libmupen64plus")?)? != core
        || meta.plugin_sha256.len() != PLUGINS.len()
        || meta.data_sha256.len() != DATA.len()
    {
        return Err(N64Error::BadState(
            "N64 core or runtime inventory differs from build".into(),
        ));
    }
    for (_, id) in PLUGINS {
        if meta.plugin_sha256.get(id) != Some(&digest(&platform_library(root, id)?)?) {
            return Err(N64Error::BadState(format!(
                "N64 plugin differs from build: {id}"
            )));
        }
    }
    // Rice updates its per-game INI on shutdown. CoreStartup must point the actual
    // plugin to generation-private copies so the next launch sees the pinned bytes.
    fs::create_dir(shared_data)?;
    let stage = (|| -> N64Result<()> {
        for id in DATA {
            let target = shared_data.join(id);
            crate::path_safety::atomic_copy_file(&root.join(id), &target)?;
            if meta.data_sha256.get(id) != Some(&digest(&target)?) {
                return Err(N64Error::BadState(format!(
                    "N64 shared data differs from build: {id}"
                )));
            }
        }
        Ok(())
    })();
    if let Err(error) = stage {
        let _ = fs::remove_dir_all(shared_data);
        return Err(error);
    }
    let components = json!({"plugins":meta.plugin_sha256,"shared_data":meta.data_sha256});
    let mut host = json!({"upstream":meta.upstream,"commit":meta.core_commit,"binary_sha256":core,
        "patchset_sha256":meta.patchset_sha256,"runtime_components":components});
    seal_components(&mut host)?;
    Ok(Some(host))
}

#[cfg(test)]
#[path = "n64_adapter_provenance_tests.rs"]
mod tests;
