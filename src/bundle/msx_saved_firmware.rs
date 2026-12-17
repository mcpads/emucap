//! Reconstruct the installed firmware manifest from the ROMs resolved inside store_machine.
use crate::launch::openmsx::{
    firmware_digest, firmware_requirements, OpenMsxProfile, StagedFirmware,
};
use anyhow::{bail, ensure, Context, Result};
use quick_xml::events::BytesStart;
use std::collections::{BTreeMap, BTreeSet};

const DEVICES: &str = "/serial/machine/config/config/msxconfig/devices/";
#[derive(Default)]
pub(super) struct Inventory {
    devices: Vec<(usize, String)>,
    window: Option<(String, String)>,
    declared_hashes: Vec<String>,
    unused_ic18: BTreeSet<String>,
    saw_filename: bool,
    saw_digest: bool,
    name: Option<String>,
    sha1: Option<String>,
    resolved: BTreeMap<String, (String, String)>,
}
impl Inventory {
    pub fn start(&mut self, path: &str, e: &BytesStart<'_>) -> Result<()> {
        if let Some(rest) = path.strip_prefix(DEVICES) {
            let leaf = rest.rsplit('/').next().unwrap_or("");
            if leaf != "rom" && !rest.contains("/rom/") {
                if let Some(id) = e.try_get_attribute("id")? {
                    self.devices
                        .push((path.len(), std::str::from_utf8(&id.value)?.to_owned()));
                }
            }
            if let Some((_, field)) = rest.rsplit_once("/rom/") {
                match field {
                    "filename" => ensure!(
                        !std::mem::replace(&mut self.saw_filename, true),
                        "duplicate saved firmware filename"
                    ),
                    "resolvedSha1" => ensure!(
                        !std::mem::replace(&mut self.saw_digest, true),
                        "duplicate saved firmware digest"
                    ),
                    "window" => {
                        let attr = |key: &str| -> Result<String> {
                            let a = e
                                .try_get_attribute(key)?
                                .context("missing IC18 window attribute")?;
                            Ok(std::str::from_utf8(&a.value)?.to_owned())
                        };
                        ensure!(
                            self.window
                                .replace((attr("base")?, attr("size")?))
                                .is_none(),
                            "duplicate IC18 firmware window"
                        );
                    }
                    "sha1" => {}
                    _ => bail!("unsupported native openMSX firmware source {field}"),
                }
            }
            if leaf == "rom" {
                self.window = None;
                self.declared_hashes.clear();
                self.saw_filename = false;
                self.saw_digest = false;
                self.name = None;
                self.sha1 = None;
            }
        }
        Ok(())
    }
    pub fn text(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        if let Some((_, field)) = path
            .strip_prefix(DEVICES)
            .and_then(|s| s.rsplit_once("/rom/"))
        {
            let slot = match field {
                "filename" => &mut self.name,
                "resolvedSha1" => &mut self.sha1,
                "sha1" => {
                    ensure!(
                        bytes.len() == 40 && self.declared_hashes.len() < 16,
                        "invalid firmware SHA-1 candidate list"
                    );
                    self.declared_hashes
                        .push(std::str::from_utf8(bytes)?.to_owned());
                    return Ok(());
                }
                _ => bail!("unsupported native openMSX firmware source {field}"),
            };
            let text = std::str::from_utf8(bytes)?.trim();
            ensure!(
                text.len() <= 128 && slot.replace(text.to_owned()).is_none(),
                "duplicate or invalid openMSX firmware {field}"
            );
        }
        Ok(())
    }
    pub fn end(&mut self, path: &str) -> Result<()> {
        if path.starts_with(DEVICES) && path.ends_with("/rom") {
            let (_, device) = self
                .devices
                .last()
                .filter(|(len, _)| *len == path.len() - "/rom".len())
                .context("missing saved firmware device owner")?;
            let name = self
                .name
                .take()
                .context("missing native firmware filename")?;
            if let Some((base, size)) = self.window.take() {
                let bounds = match device.as_str() {
                    "MSX BIOS with BASIC ROM" => ("0x70000", "0x8000"),
                    "MSX Music" => ("0x60000", "0x4000"),
                    "MSX Sub ROM" => ("0x78000", "0x4000"),
                    "Memory Mapped FDC" => ("0x7C000", "0x4000"),
                    _ => bail!("unsupported IC18 window owner"),
                };
                ensure!(
                    !self.saw_digest
                        && name == "fs-a1wsx_IC18.rom"
                        && self.declared_hashes == ["28cc0fbab62d9b4ff5d16971795ebb8a4e02f1f6"]
                        && (base.as_str(), size.as_str()) == bounds
                        && self.unused_ic18.insert(device.clone()),
                    "unrecognized or resolved composite firmware alternative"
                );
                return Ok(());
            }
            let sha1 = self
                .sha1
                .take()
                .context("missing native resolved firmware SHA-1")?;
            ensure!(
                self.resolved.insert(name, (device.clone(), sha1)).is_none(),
                "duplicate firmware device"
            );
        }
        if self
            .devices
            .last()
            .is_some_and(|(len, _)| *len == path.len())
        {
            self.devices.pop();
        }
        Ok(())
    }
    pub fn digest(mut self, system: &str) -> Result<String> {
        ensure!(
            self.unused_ic18.is_empty() || system == "msx2p",
            "IC18 window is incompatible with saved machine"
        );
        let board = OpenMsxProfile::for_system(system).context("unknown openMSX profile")?;
        let cbios = [
            (
                "cbios_main_msx2+.rom",
                "eedb8e7fa7a3add746b76a87077b3af8c2fc07aa",
            ),
            (
                "cbios_logo_msx2+.rom",
                "db2635ef7e3f8589518dca65f2e3b515edc5372d",
            ),
            ("cbios_sub.rom", "2fcb40413e7d373f0f2dbdc815ce18746ddf3684"),
            (
                "cbios_music.rom",
                "5c5eb001e6a1fe29edb7abd428a3967bb388e5db",
            ),
        ];
        let ordered = if board == OpenMsxProfile::CbiosMsx2p {
            cbios
                .into_iter()
                .map(|(name, sha)| (name, vec![sha.to_owned()]))
                .collect::<Vec<_>>()
        } else {
            firmware_requirements(board)
                .into_iter()
                .map(|r| (r.canonical_name, r.accepted_sha1))
                .collect()
        };
        let mut files = Vec::new();
        for (name, allowed) in ordered {
            let (device, sha1) = self
                .resolved
                .remove(name)
                .with_context(|| format!("missing native firmware {name}"))?;
            let (owner, size) = match name {
                "cbios_main_msx2+.rom" => ("C-BIOS Main ROM", 32768),
                "cbios_logo_msx2+.rom" => ("C-BIOS Logo ROM", 16384),
                "cbios_sub.rom" => ("C-BIOS Sub ROM", 16384),
                "cbios_music.rom" => ("C-BIOS MSX-MUSIC", 16384),
                "vg8020_basic-bios1.rom"
                | "nms8250_basic-bios2.rom"
                | "fs-a1wsx_basic-bios2p.rom" => ("MSX BIOS with BASIC ROM", 32768),
                "nms8250_msx2sub.rom" | "fs-a1wsx_msx2psub.rom" => ("MSX Sub ROM", 16384),
                "nms8250_disk.rom" | "fs-a1wsx_disk.rom" => ("Memory Mapped FDC", 16384),
                "fs-a1wsx_fmbasic.rom" => ("MSX Music", 16384),
                "fs-a1wsx_kanjibasic.rom" => ("MSX Kanji Driver with BASIC", 32768),
                "fs-a1wsx_kanjifont.rom" => ("Kanji ROM", 262144),
                "fs-a1wsx_firmware.rom" => ("FS-A1WSX", 2097152),
                _ => bail!("unqualified native firmware {name}"),
            };
            ensure!(
                owner == device && allowed.contains(&sha1),
                "incorrect saved firmware device or resolved SHA-1 for {name}"
            );
            files.push(StagedFirmware {
                canonical_name: name.to_owned(),
                sha1,
                size,
            });
        }
        ensure!(
            self.resolved.is_empty(),
            "unexpected native firmware device"
        );
        Ok(firmware_digest(&files))
    }
}
