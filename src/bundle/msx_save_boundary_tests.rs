use super::*;
use flate2::{write::GzEncoder, Compression};
use std::io::Write;

fn row() -> Value {
    json!({"ordinal":0,"epoch":2,"pc":0x4010,"opcode":0x00,"af":1,"bc":2,"de":3,"hl":4,"af2":5,"bc2":6,"de2":7,"hl2":8,"ix":9,"iy":10,"sp":0xf000,"i":0,"r":128,"im":1,"iff1":true,"iff2":false})
}
fn gzip(text: &str) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(text.as_bytes()).unwrap();
    enc.finish().unwrap()
}
fn xml() -> String {
    let regs = row()
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "ordinal" | "opcode" | "epoch"))
        .map(|(k, v)| format!("<{k}>{v}</{k}>"))
        .collect::<String>();
    format!("<serial openmsx_version=\"openMSX 22.0\"><machine version=\"5\"><name>Philips_VG_8020</name><config><config><msxconfig><devices><primary slot=\"0\"><ROM id=\"MSX BIOS with BASIC ROM\"><rom><filename>vg8020_basic-bios1.rom</filename><resolvedSha1>829c00c3114f25b3dae5157c0a238b52a3ac37db</resolvedSha1></rom></ROM></primary></devices></msxconfig></config><device type=\"VDP\"><frameCount>7</frameCount></device></config><extensions><item><config><extension><devices><primary><secondary><ROM><rom><resolvedSha1>{}</resolvedSha1></rom></ROM></secondary></primary></devices></extension></config></item></extensions><cpu version=\"3\"><z80Active>true</z80Active><newZ80Active>true</newZ80Active><z80 version=\"5\"><clock version=\"2\"><lastTick><time>400</time></lastTick></clock><regs version=\"3\">{regs}<halt>0</halt></regs></z80></cpu></machine></serial>","e".repeat(40))
}
#[test]
fn serialized_coordinate_and_cartridge_are_bound() {
    let a = Z80Boundary::from_dispatch("msx1", &"d".repeat(64), 7, 400, &row()).unwrap();
    let source = xml();
    let blob = gzip(&source);
    a.check_bytes(&gzip(&source.replace("openMSX 22.0", "openMSX 21.0")))
        .unwrap();
    assert!(a
        .check_bytes(&gzip(&source.replace("openMSX 22.0", "openMSX 23.0")))
        .is_err());
    a.check_cartridge_bytes(&blob, &"e".repeat(40)).unwrap();
    a.check_runtime_bytes(
        &blob,
        &"e".repeat(40),
        "c63639862a4bca7d577d59ca1b79ae0cb4e2b5b4752d49bd757d868ddd26e72d",
    )
    .unwrap();
    assert!(a
        .check_runtime_bytes(&blob, &"e".repeat(40), &"d".repeat(64))
        .is_err());
    assert!(a
        .check_bytes(&gzip(&source.replace(
            "829c00c3114f25b3dae5157c0a238b52a3ac37db",
            &"d".repeat(40)
        )))
        .is_err());

    assert!(a.check_cartridge_bytes(&blob, &"f".repeat(40)).is_err());
    for (old, new) in [
        ("<r>128", "<r>0"),
        ("<r>128", "<r/><r>128"),
        (
            "<ROM id=\"MSX BIOS with BASIC ROM\"><rom>",
            "<ROM id=\"MSX BIOS with BASIC ROM\"/><ROM><rom>",
        ),
        ("<filename>vg8020", "<filename/><filename>vg8020"),
        ("<r>128</r>", "<r>128</r><r>128</r>"),
        ("<time>400", "<time>399"),
        ("<frameCount>7", "<frameCount>8"),
        ("<name>Philips", "<name>Other"),
        ("<halt>0", "<halt>1"),
        ("<newZ80Active>true", "<newZ80Active>false"),
    ] {
        assert!(
            a.check_bytes(&gzip(&source.replace(old, new))).is_err(),
            "{old}"
        );
    }
    assert!(a.check_bytes(&[blob.as_slice(), b"!"].concat()).is_err());
    assert!(a.check_bytes(&blob[..blob.len() - 2]).is_err());
}
#[test]
fn first_m1_checks_every_declared_coordinate() {
    let r = row();
    let a = Z80Boundary::from_dispatch("msx", &"f".repeat(64), 2, 100, &r).unwrap();
    a.check_dispatch(INSTRUCTION, CLOCK, 100, &r).unwrap();
    for key in r.as_object().unwrap().keys() {
        let mut bad = r.clone();
        bad[key] = if let Some(b) = r[key].as_bool() {
            json!(!b)
        } else if key == "epoch" {
            json!(0)
        } else {
            json!(r[key].as_u64().unwrap() + 1)
        };
        assert!(
            a.check_dispatch(INSTRUCTION, CLOCK, 100, &bad).is_err(),
            "{key}"
        );
    }
    assert!(a.check_dispatch(INSTRUCTION, CLOCK, 101, &r).is_err());
    assert!(a.check_dispatch(INSTRUCTION, "frame", 100, &r).is_err());
    assert!(a.validate(1).is_err());
}
