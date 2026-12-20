//! The openMSX native gzip contains the machine, VDP, active Z80 and cartridge identities.
use super::Z80Boundary;
use anyhow::{bail, ensure, Context, Result};
use flate2::bufread::GzDecoder;
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

const MAX_XML: u64 = 32 * 1024 * 1024;
const CPU: &str = "/serial/machine/cpu";
const CART: &str = "/serial/machine/extensions/item/config/extension/devices/primary/secondary/ROM/rom/resolvedSha1";

#[path = "msx_saved_firmware.rs"]
mod firmware;

fn field_key(path: &str, vdp: bool) -> Option<&str> {
    match path {
        "/serial/machine/name" => Some("machine"),
        "/serial/machine/cpu/z80/clock/lastTick/time" => Some("tick"),
        "/serial/machine/config/device/frameCount" if vdp => Some("vdp_frame"),
        "/serial/machine/cpu/z80Active" => Some("active"),
        "/serial/machine/cpu/newZ80Active" => Some("next_active"),
        CART => Some("content_sha1"),
        _ => path
            .strip_prefix(CPU)
            .and_then(|s| s.strip_prefix("/z80/regs/"))
            .filter(|s| !s.contains('/')),
    }
}

pub(super) fn check(bytes: &[u8], expected: &Z80Boundary) -> Result<(String, String)> {
    ensure!(
        bytes.len() as u64 <= MAX_XML,
        "openMSX compressed save exceeds the cartridge bound"
    );
    let mut gzip = GzDecoder::new(bytes);
    let mut xml = Vec::new();
    (&mut gzip)
        .take(MAX_XML + 1)
        .read_to_end(&mut xml)
        .context("invalid openMSX gzip state")?;
    ensure!(
        xml.len() as u64 <= MAX_XML && gzip.into_inner().is_empty(),
        "oversized or trailing openMSX save data"
    );
    let mut reader = Reader::from_reader(xml.as_slice());
    reader.config_mut().expand_empty_elements = true;
    let mut path = String::new();
    let mut starts = Vec::new();
    let mut values = BTreeMap::new();
    let mut declared_keys = BTreeSet::new();
    let mut vdp = false;
    let mut roms = firmware::Inventory::default();
    let mut cartridges = 0;
    let mut sections = BTreeSet::new();
    loop {
        match reader.read_event()? {
            Event::Start(e) => {
                let tag = e.name().into_inner();
                ensure!(
                    tag.len() <= 128 && starts.len() < 64,
                    "invalid openMSX XML nesting"
                );
                starts.push(path.len());
                path.push('/');
                path.push_str(tag);
                roms.start(&path, &e)?;
                if let Some(key) = field_key(&path, vdp) {
                    ensure!(
                        declared_keys.len() < 40 && declared_keys.insert(key.to_owned()),
                        "duplicate native Z80 state element {key}"
                    );
                }
                // Both releases serialize these state sections with the same schema.
                let version: Option<(&str, &[&str])> = match path.as_str() {
                    "/serial" => Some(("openmsx_version", &["openMSX 21.0", "openMSX 22.0"])),
                    "/serial/machine" => Some(("version", &["5"])),
                    "/serial/machine/cpu" => Some(("version", &["3"])),
                    "/serial/machine/cpu/z80" => Some(("version", &["5"])),
                    "/serial/machine/cpu/z80/clock" => Some(("version", &["2"])),
                    "/serial/machine/cpu/z80/regs" => Some(("version", &["3"])),
                    _ => None,
                };
                if let Some((attr, supported)) = version {
                    ensure!(
                        sections.insert(path.clone())
                            && e.try_get_attribute(attr)?
                                .is_some_and(|a| supported.contains(&a.value.as_ref())),
                        "duplicate or unsupported native Z80 state section {path}"
                    );
                }

                if path == "/serial/machine/extensions/item" {
                    cartridges += 1;
                }
                if path == "/serial/machine/config/device" {
                    vdp = false;
                    for attr in e.attributes() {
                        let attr = attr?;
                        if attr.key.as_ref() == "type" {
                            vdp = attr.value == "VDP";
                        }
                    }
                }
            }
            Event::End(_) => {
                roms.end(&path)?;
                if path == "/serial/machine/config/device" {
                    vdp = false;
                }
                path.truncate(starts.pop().context("unexpected end of openMSX XML")?);
            }
            Event::Text(t) => {
                roms.text(&path, &t)?;
                if path.contains("/changer/disk/filename/") || path.ends_with("/changer/checksum") {
                    ensure!(
                        t.trim_ascii().is_empty(),
                        "Z80 cartridge save includes mounted disk media"
                    );
                }
                if let Some(key) = field_key(&path, vdp) {
                    let val = t.trim();
                    ensure!(
                        val.len() <= 128 && values.insert(key.to_owned(), val.to_owned()).is_none(),
                        "duplicate or invalid native Z80 state field {key}"
                    );
                }
            }
            Event::DocType(d) => ensure!(
                d.as_ref() == "openmsx-serialize SYSTEM 'openmsx-serialize.dtd'",
                "unsupported openMSX document type"
            ),
            Event::GeneralRef(_) | Event::CData(_) => {
                ensure!(
                    !path.starts_with(CPU)
                        && path != CART
                        && !path.contains("/rom/")
                        && !path.contains("/changer/"),
                    "invalid reference in native Z80 state"
                );
            }
            Event::Eof => break,
            _ => {}
        }
    }
    ensure!(
        sections.len() == 6 && cartridges == 1 && starts.is_empty(),
        "expected one openMSX machine and cartridge"
    );
    let machine = match expected.system.as_str() {
        "msx" => "C-BIOS_MSX2+",
        "msx1" => "Philips_VG_8020",
        "msx2" => "Philips_NMS_8250",
        "msx2p" => "Panasonic_FS-A1WSX",
        _ => bail!("unsupported Z80 save machine"),
    };
    let read = |k: &str| {
        values
            .get(k)
            .map(String::as_str)
            .with_context(|| format!("missing native Z80 field {k}"))
    };
    ensure!(
        read("machine")? == machine
            && read("active")? == "true"
            && read("next_active")? == "true"
            && read("halt")? == "0",
        "save is not at an active Z80 instruction on the declared machine"
    );
    let declared = serde_json::to_value(expected)?;
    for (key, value) in declared.as_object().expect("Z80 declaration fields") {
        if matches!(key.as_str(), "content_sha256" | "system" | "cpu" | "opcode") {
            continue;
        }
        ensure!(
            {
                let native = read(key)?;
                match value {
                    serde_json::Value::Bool(b) => native.parse::<bool>().ok() == Some(*b),
                    serde_json::Value::Number(n) => {
                        native.bytes().all(|c| c.is_ascii_digit())
                            && native
                                .parse::<u64>()
                                .ok()
                                .is_some_and(|v| n.as_u64() == Some(v))
                    }
                    _ => false,
                }
            },
            "serialized Z80 save differs at {key}"
        );
    }
    let sha = read("content_sha1")?;
    ensure!(
        crate::bundle::publish::valid_hex_digest(sha, 20)
            && !sha.bytes().any(|c| c.is_ascii_uppercase()),
        "invalid serialized Z80 cartridge SHA-1"
    );
    Ok((sha.to_owned(), roms.digest(&expected.system)?))
}
