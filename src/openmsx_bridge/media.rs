//! Frozen drive-A replacement and recovery of guest-written sector bytes.
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use super::{
    disk_state::StateScratch, tcl_utf8_value, BridgeResult, MediaKind, OpenMsxBridge,
    OpenMsxBridgeError, OpenMsxControl,
};

const MAX_DISK: u64 = 64 * 1024 * 1024;

fn image_bytes(path: &Path) -> BridgeResult<Vec<u8>> {
    let bytes = crate::path_safety::read_bounded_regular_file_no_follow(path, MAX_DISK)?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(512) {
        return Err(OpenMsxBridgeError::BadParams(
            "expected a nonempty raw sector image".into(),
        ));
    }
    Ok(bytes)
}

// These are full ROM debuggables registered by the loaded machine, including
// peripheral ROMs which do not expose actualSHA1 through machine_info device.
type FirmwareRom = (&'static str, &'static str, u64);

fn firmware_roms(system: &str) -> BridgeResult<&'static [FirmwareRom]> {
    match system {
        "msx" => Ok(&[
            ("C-BIOS Main ROM", "cbios_main_msx2+.rom", 32768),
            ("C-BIOS Logo ROM", "cbios_logo_msx2+.rom", 16384),
            ("C-BIOS Sub ROM", "cbios_sub.rom", 16384),
            ("C-BIOS MSX-MUSIC ROM", "cbios_music.rom", 16384),
        ]),
        "msx1" => Ok(&[("MSX BIOS with BASIC ROM", "vg8020_basic-bios1.rom", 32768)]),
        "msx2" => Ok(&[
            ("MSX BIOS with BASIC ROM", "nms8250_basic-bios2.rom", 32768),
            ("MSX Sub ROM", "nms8250_msx2sub.rom", 16384),
            ("Memory Mapped FDC ROM", "nms8250_disk.rom", 16384),
        ]),
        "msx2p" => Ok(&[
            (
                "MSX BIOS with BASIC ROM",
                "fs-a1wsx_basic-bios2p.rom",
                32768,
            ),
            ("MSX Sub ROM", "fs-a1wsx_msx2psub.rom", 16384),
            ("MSX Music ROM", "fs-a1wsx_fmbasic.rom", 16384),
            (
                "MSX Kanji Driver with BASIC",
                "fs-a1wsx_kanjibasic.rom",
                32768,
            ),
            ("Kanji ROM", "fs-a1wsx_kanjifont.rom", 262144),
            ("Memory Mapped FDC ROM", "fs-a1wsx_disk.rom", 16384),
            ("FS-A1WSX", "fs-a1wsx_firmware.rom", 2097152),
        ]),
        _ => Err(OpenMsxBridgeError::Protocol(
            "unknown openMSX firmware topology".into(),
        )),
    }
}

fn loaded_firmware_digest(
    system: &str,
    mut command: impl FnMut(&str) -> BridgeResult<String>,
) -> BridgeResult<String> {
    let mut roms = Vec::new();
    for &(device, name, size) in firmware_roms(system)? {
        let actual = command(&format!("debug size {{{device}}}"))?;
        if actual.trim().parse::<u64>().ok() != Some(size) {
            return Err(OpenMsxBridgeError::Protocol(format!(
                "unexpected {device} size"
            )));
        }
        let mut hash = Sha1::new();
        let mut offset = 0;
        while offset < size {
            let len = (size - offset).min(32768);
            let result = command(&format!(
                "binary encode hex [debug read_block {{{device}}} {offset} {len}]"
            ))?;
            let bytes = hex::decode(result.trim())
                .map_err(|e| OpenMsxBridgeError::Protocol(e.to_string()))?;
            if bytes.len() as u64 != len {
                return Err(OpenMsxBridgeError::Protocol(format!(
                    "incomplete {device} read"
                )));
            }
            hash.update(bytes);
            offset += len;
        }
        roms.push(crate::launch::openmsx::StagedFirmware {
            canonical_name: name.into(),
            sha1: hex::encode(hash.finalize()),
            size,
        });
    }
    Ok(crate::launch::openmsx::firmware_digest(&roms))
}

impl<C: OpenMsxControl> OpenMsxBridge<C> {
    pub(super) fn require_runtime_identity(&mut self, operation: &str) -> BridgeResult<()> {
        let machine = self.control.command("machine_info config_name")?;
        let machine_type = self.control.command("machine_info type")?;
        if machine != self.session.machine || machine_type != self.session.machine_type {
            return Err(OpenMsxBridgeError::Emulator(format!(
                "openMSX identity drift during {operation}: expected {} ({}), observed {machine} ({machine_type})",
                self.session.machine, self.session.machine_type
            )));
        }
        let media_slot = match self.session.media.kind {
            MediaKind::Cartridge => "carta",
            MediaKind::Disk => "diska",
            MediaKind::Cassette => "cassetteplayer",
        };
        let encoded = self.control.command(&format!(
            "binary encode hex [encoding convertto utf-8 \
             [dict get [machine_info media {media_slot}] target]]"
        ))?;
        let bytes = hex::decode(encoded.trim()).map_err(|error| {
            OpenMsxBridgeError::Protocol(format!(
                "openMSX returned invalid mounted-media path hex: {error}"
            ))
        })?;
        let observed = PathBuf::from(String::from_utf8(bytes).map_err(|error| {
            OpenMsxBridgeError::Protocol(format!(
                "openMSX returned a non-UTF-8 mounted-media path: {error}"
            ))
        })?);
        if self.session.media.kind == MediaKind::Disk && self.disk_ejected {
            return if observed.as_os_str().is_empty() {
                Ok(())
            } else {
                Err(OpenMsxBridgeError::Emulator(
                    "expected empty drive A".into(),
                ))
            };
        }
        let expected = fs::canonicalize(&self.session.media.mounted_path)?;
        let observed = fs::canonicalize(&observed).map_err(|error| {
            OpenMsxBridgeError::Emulator(format!(
                "openMSX mounted-media path is not accessible during {operation}: {}: {error}",
                observed.display()
            ))
        })?;
        if observed != expected {
            return Err(OpenMsxBridgeError::Emulator(format!(
                "openMSX media identity drift during {operation}: expected {}, observed {}",
                expected.display(),
                observed.display()
            )));
        }
        Ok(())
    }

    pub(super) fn firmware_manifest_sha256(&self) -> Option<&str> {
        self.host_build
            .as_ref()
            .and_then(|build| build["firmware_manifest_sha256"].as_str())
            .or(self.session.firmware_manifest_sha256.as_deref())
    }

    /// Hash the bytes exposed by the running C-BIOS machine, including the music ROM
    /// whose MSX-MUSIC device has no actualSHA1 property in machine_info.
    pub(super) fn recording_firmware_digest(&mut self) -> BridgeResult<String> {
        if let Some(digest) = &self.session.firmware_manifest_sha256 {
            return Ok(digest.clone());
        }
        if self.session.system != "msx" {
            return Err(OpenMsxBridgeError::Protocol(
                "missing staged firmware manifest".into(),
            ));
        }
        loaded_firmware_digest(&self.session.system, |cmd| self.control.command(cmd))
    }

    /// Re-measure every firmware ROM on the newly active motherboard before accepting a save origin.
    pub(super) fn require_restored_firmware(&mut self) -> BridgeResult<()> {
        let actual = loaded_firmware_digest(&self.session.system, |cmd| self.control.command(cmd))?;
        if self.firmware_manifest_sha256() != Some(actual.as_str()) {
            return Err(OpenMsxBridgeError::BadState(
                "restored openMSX firmware differs from the launch manifest".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn require_recording_content(
        &mut self,
        content: &crate::bundle::recording_manifest::ContentIdentity,
    ) -> BridgeResult<()> {
        self.require_runtime_identity("recording admission")?;
        let media = &self.session.media;
        let mismatch = || {
            OpenMsxBridgeError::BadState(
                "recording requires the live media bytes to match the declared launch content"
                    .into(),
            )
        };
        if self.disk_ejected
            || content.bytes != media.source_size
            || content.sha1.as_deref() != Some(media.source_sha1.as_str())
        {
            return Err(mismatch());
        }
        if media.kind == MediaKind::Cartridge {
            let live = self.control.command(
                "dict get [machine_info device [lindex [dict get [machine_info extension [lindex [carta] 1]] devices] 0]] actualSHA1"
            )?;
            if live.trim() != media.source_sha1 {
                return Err(mismatch());
            }
        }
        // Export sectors through the emulated drive to include writes cached by the guest.
        let scratch;
        let disk_path;
        let path = if media.kind == MediaKind::Disk {
            scratch = StateScratch::new(&self.runtime_home)?;
            disk_path = scratch.disk();
            self.control.command(&format!(
                "diskmanipulator savedsk diska {}",
                tcl_utf8_value(&disk_path)?
            ))?;
            disk_path.as_path()
        } else {
            media.mounted_path.as_path()
        };
        let (sha1, sha256, size) = crate::content_identity::hash_regular_file(path, content.bytes)?;
        if size != content.bytes
            || sha1 != media.source_sha1
            || content.sha256.as_deref() != Some(sha256.as_str())
        {
            return Err(mismatch());
        }
        Ok(())
    }

    pub(super) fn get_rom_info(&self) -> BridgeResult<Value> {
        Ok(json!({
            "system": self.session.system,
            "machine": self.session.machine,
            "machine_type": self.session.machine_type,
            "media": self.session.media.kind.as_str(),
            "path": self.session.media.source_path.display().to_string(),
            "sha1": self.session.media.source_sha1,
            "size": self.session.media.source_size,
            "mounted_path": if self.disk_ejected { None } else { Some(self.session.media.mounted_path.display().to_string()) },
            "firmware_manifest_sha256": self.firmware_manifest_sha256(),
        }))
    }

    pub(super) fn media_devices(&self) -> Value {
        if self.session.media.kind != MediaKind::Disk {
            return json!([]);
        }
        json!([{"id":"diska", "kind":"floppy", "reset_on_load":false,
            "must_be_loaded":false, "supports_runtime_change":true, "supports_eject":true,
            "notes":"Insert imports the given bytes into a private copy. Reinsert previous.path to retain guest writes; copy it outside the generation before stop. Save states require an inserted disk."}])
    }

    pub(super) fn mounted_media(&mut self) -> BridgeResult<Value> {
        if self.session.media.kind != MediaKind::Disk {
            return Ok(json!([]));
        }
        self.require_runtime_identity("media status")?;
        Ok(json!([{"device":"diska", "mounted":!self.disk_ejected,
            "path":if self.disk_ejected { None } else { Some(&self.session.media.mounted_path) },
            "ownership":"generation", "identity_scope":"live mount; launch source identity is unchanged"}]))
    }

    /// Independent sector export: safe to copy or reinsert even after a later state load.
    pub(super) fn preserve_disk(&mut self) -> BridgeResult<Value> {
        if self.session.media.kind != MediaKind::Disk || self.disk_ejected {
            return Ok(json!({"device":"diska", "mounted":false}));
        }
        let mut scratch = StateScratch::new(&self.runtime_home)?;
        self.control.command(&format!(
            "diskmanipulator savedsk diska {}",
            tcl_utf8_value(&scratch.disk())?
        ))?;
        let bytes = image_bytes(&scratch.disk())?;
        let value = json!({"device":"diska", "mounted":true, "path":scratch.disk(),
            "sha1":hex::encode(Sha1::digest(&bytes)), "size":bytes.len(),
            "ownership":"generation", "bytes":"native sector export including guest writes"});
        scratch.retain();
        Ok(value)
    }

    pub(super) fn change_media(&mut self, params: &Value) -> BridgeResult<Value> {
        self.require_frozen("change_media")?;
        self.boundary_seq += 1;
        if params.get("device").and_then(Value::as_str) != Some("diska") {
            return Err(OpenMsxBridgeError::BadParams(
                "use device diska from status.media_devices".into(),
            ));
        }
        let eject = match params.get("eject") {
            None => false,
            Some(Value::Bool(value)) => *value,
            _ => {
                return Err(OpenMsxBridgeError::BadParams(
                    "eject must be boolean".into(),
                ))
            }
        };
        let path = params.get("path").and_then(Value::as_str);
        if eject == path.is_some() || (eject && params.get("expected_sha1").is_some()) {
            return Err(OpenMsxBridgeError::BadParams(
                "provide exactly one of path or eject=true; expected_sha1 applies to insertion"
                    .into(),
            ));
        }
        let mut staged = None;
        let mut inserted = Value::Null;
        if let Some(path) = path {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err(OpenMsxBridgeError::BadParams(
                    "media path must be absolute".into(),
                ));
            }
            let bytes = image_bytes(&path)?;
            let digest = hex::encode(Sha1::digest(&bytes));
            if let Some(expected) = params.get("expected_sha1") {
                if !expected
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&digest))
                {
                    return Err(OpenMsxBridgeError::BadParams(
                        "media SHA-1 precondition failed".into(),
                    ));
                }
            }
            let scratch = StateScratch::new(&self.runtime_home)?;
            fs::write(scratch.disk(), &bytes)?;
            inserted = json!({"path":scratch.disk(), "source_path":path, "sha1":digest,
                "size":bytes.len(), "identity_scope":"inserted bytes"});
            staged = Some(scratch);
        }
        self.require_runtime_identity("change_media preflight")?;
        let previous = self.preserve_disk()?;
        let frame = self.current_frame()?;
        let command = if let Some(scratch) = &staged {
            format!("diska insert {}", tcl_utf8_value(&scratch.disk())?)
        } else {
            "diska eject".into()
        };
        if let Err(primary) = self.control.command(&command) {
            // Native insertion constructs the new Disk before swapping ownership.
            // Readback proves whether that strong exception guarantee still holds.
            let verified = self
                .require_stop_conjunction("change_media rejection")
                .and_then(|()| self.require_runtime_identity("change_media rejection"))
                .and_then(|()| {
                    if self.current_frame()? == frame {
                        Ok(())
                    } else {
                        Err(OpenMsxBridgeError::Emulator("frame changed".into()))
                    }
                });
            if let Err(error) = verified {
                if let Some(scratch) = &mut staged {
                    scratch.retain();
                }
                return self.fail_debugger(format!(
                    "media change outcome unverified: {primary}; current_media=unverified; rollback_failure={error}; previous={previous}"
                ));
            }
            return Err(OpenMsxBridgeError::Emulator(format!(
                "media change rejected; original retained: {primary}; previous={previous}"
            )));
        }
        if let Some(scratch) = &mut staged {
            self.session.media.mounted_path = scratch.disk();
            scratch.retain();
        }
        self.disk_ejected = eject;
        let verified = self
            .require_stop_conjunction("change_media")
            .and_then(|()| self.require_runtime_identity("change_media"))
            .and_then(|()| {
                if self.current_frame()? == frame {
                    Ok(())
                } else {
                    Err(OpenMsxBridgeError::Emulator(
                        "media change advanced guest frame".into(),
                    ))
                }
            });
        if let Err(error) = verified {
            return self.fail_debugger(format!(
                "media change readback failed; current_media=unverified; rollback_failure={error}; previous={previous}"
            ));
        }
        Ok(
            json!({"status":"completed", "state":"frozen", "frame":frame,
            "device":"diska", "action":if eject {"eject"} else {"mount"},
            "previous":previous, "current":self.mounted_media()?[0], "media":inserted}),
        )
    }
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;
