use super::*;
use std::io::Write;

fn state(driver: &str) -> Vec<u8> {
    let mut header = [0; 32];
    header[..8].copy_from_slice(b"MAMESAVE");
    header[8] = 2;
    header[10..10 + driver.len()].copy_from_slice(driver.as_bytes());
    let mut z = flate2::write::ZlibEncoder::new(header.to_vec(), flate2::Compression::default());
    z.write_all(&[0x61; 12345]).unwrap();
    z.finish().unwrap()
}

fn sample(raw: &[u8]) -> (Boundary, Value) {
    let mut row = [0; 96];
    row[8..16].copy_from_slice(&42u64.to_le_bytes());
    row[16..20].copy_from_slice(&0x2034u32.to_le_bytes());
    row[20..22].copy_from_slice(&0x4e71u16.to_le_bytes());
    row[22..24].copy_from_slice(&0x2700u16.to_le_bytes());
    let mut p = serde_json::json!({"ordinal":0,"pc":0x2034,"opcode":0x4e71,"sr":0x2700});
    let names = (0..8)
        .map(|i| format!("d{i}"))
        .chain((0..8).map(|i| format!("a{i}")))
        .chain(["usp".into(), "ssp".into()]);
    for (i, k) in names.enumerate() {
        let word = (1 << 24) + (i as u32) * 23;
        let offset = 24 + 4 * i;
        row[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
        p[k] = word.into();
    }
    (
        Boundary {
            system: "neogeo_aes".into(),
            driver: "aes".into(),
            content_sha256: "1".repeat(64),
            firmware_manifest_sha256: "2".repeat(64),
            loaded_rom_regions_sha256: "3".repeat(64),
            emulator_build: "4".repeat(64),
            emulator_patchset_sha256: "5".repeat(64),
            state_sha256: hex::encode(Sha256::digest(raw)),
            saved_frame: 14,
            opening_tick: 37,
            first_row_le: hex::encode(row),
        },
        p,
    )
}

#[test]
fn strict_68000_wrapper_rejects_raw_state_wrong_driver_hash_and_zlib_suffix() {
    let raw = state("aes");
    let (b, _) = sample(&raw);
    let packet = mark(&raw, b.clone()).unwrap();
    assert_eq!(unpack(&packet).unwrap(), (b.clone(), raw.as_slice()));
    assert!(unpack(&raw).is_err());
    assert!(unpack(&packet[..12]).is_err());
    let foreign = state("neocdz");
    let (foreign_hash, _) = sample(&foreign);
    assert!(mark(&foreign, foreign_hash).is_err());
    for kind in [
        "truncated",
        "extra",
        "adler",
        "magic",
        "version",
        "flag",
        "driver-padding",
    ] {
        let mut data = raw.clone();
        match kind {
            "truncated" => {
                data.pop();
            }
            "extra" => data.push(0),
            "adler" => *data.last_mut().unwrap() ^= 1,
            "magic" => data[0] = 0,
            "version" => data[8] = 3,
            "flag" => data[9] = 1,
            _ => data[20] = 1,
        }
        let (new_hash, _) = sample(&data);
        assert!(mark(&data, new_hash).is_err(), "{kind}");
    }
    let mut mismatched = b;
    mismatched.state_sha256 = "0".repeat(64);
    assert!(mark(&raw, mismatched).is_err());
}

#[test]
fn first_restored_m68000_dispatch_checks_every_architectural_field_and_clock() {
    let (b, p) = sample(&state("aes"));
    assert!(b.check_dispatch(CPU, CLOCK, 42, &p).is_ok());
    for (key, value) in p.as_object().unwrap() {
        let mut altered = p.clone();
        altered[key] = (value.as_u64().unwrap() ^ 1).into();
        assert!(b.check_dispatch(CPU, CLOCK, 42, &altered).is_err(), "{key}");
    }
    assert!(b.check_dispatch(CPU, CLOCK, 37, &p).is_err());
    assert!(b.check_dispatch(CPU, "frame", 42, &p).is_err());
}

#[test]
fn marked_identity_binds_machine_content_firmware_loaded_regions_and_exact_build() {
    let (b, _) = sample(&state("aes"));
    let runtime = serde_json::json!({
        "system":b.system,"adapter_id":"mame-neogeo-rust-gdb",
        "server_build":"test","adapter_build":"test","emulator_id":"MAME","emulator_upstream_revision":"test",
        "emulator_build":b.emulator_build,"emulator_patchset_sha256":b.emulator_patchset_sha256,
        "firmware_manifest_sha256":b.firmware_manifest_sha256,"loaded_rom_regions_sha256":b.loaded_rom_regions_sha256,
        "launch_id":"launch-1","capability_revision":"test","content":{"sha1":null,"sha256":b.content_sha256,"bytes":4,"path_hint":null}
    });
    assert!(b.matches_runtime(&serde_json::from_value(runtime.clone()).unwrap()));
    for key in [
        "system",
        "adapter_id",
        "emulator_build",
        "emulator_patchset_sha256",
        "firmware_manifest_sha256",
        "loaded_rom_regions_sha256",
        "content",
    ] {
        let mut changed = runtime.clone();
        if key == "content" {
            changed[key]["sha256"] = "d".repeat(64).into();
        } else {
            changed[key] = "d".repeat(64).into();
        }
        assert!(
            !b.matches_runtime(&serde_json::from_value(changed).unwrap()),
            "{key}"
        );
    }
}
