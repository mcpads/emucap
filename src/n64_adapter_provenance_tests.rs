use super::*;

#[test]
fn recording_identifies_exact_rom_open_bytes_in_all_cartridge_byte_orders() {
    for bytes in [
        [0x80, 0x37, 0x12, 0x40],
        [0x37, 0x80, 0x40, 0x12],
        [0x40, 0x12, 0x37, 0x80],
    ] {
        let record = RecordingIdentity::from_cartridge(Value::Null, bytes.to_vec()).unwrap();
        let source = record.fetch_source(0x1000_0000, 0x8037_1240).unwrap();
        assert_eq!(source["image_word"], 0x8037_1240u32);
        assert_eq!(source["matches_image"], true);
        assert_eq!(
            record.fetch_source(0x1000_0000, 0).unwrap()["matches_image"],
            false
        );
        for physical in [0, 0x0fff_fffc, 0x1000_0001, 0x1000_0004, u64::MAX] {
            assert!(record.fetch_source(physical, 0x8037_1240).is_none());
        }
        assert_eq!(record.content.bytes, 4);
        assert_eq!(
            record.content.sha256.unwrap(),
            hex::encode(Sha256::digest(bytes))
        );
        assert_eq!(
            record.content.sha1.unwrap(),
            hex::encode(sha1::Sha1::digest(bytes))
        );
    }
}

#[test]
fn recording_admission_rechecks_plugins_and_shared_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lock = include_str!("../adapters/mupen64plus/upstream.lock");
    let field = |k| {
        lock.lines()
            .filter_map(|l| l.split_once('='))
            .find_map(|(name, v)| (name == k).then_some(v))
            .unwrap()
    };
    let library = |id: &str| {
        if cfg!(windows) {
            root.join(format!("{}.dll", id.strip_prefix("lib").unwrap_or(id)))
        } else {
            root.join(format!("{id}.so"))
        }
    };
    fs::write(library("libmupen64plus"), b"core").unwrap();
    let mut plugins = std::collections::BTreeMap::new();
    for (_, id) in PLUGINS {
        fs::write(library(id), id).unwrap();
        plugins.insert(id, hex::encode(Sha256::digest(id.as_bytes())));
    }
    let mut data = std::collections::BTreeMap::new();
    for id in DATA {
        fs::write(root.join(id), id).unwrap();
        data.insert(id, hex::encode(Sha256::digest(id.as_bytes())));
    }
    let meta = json!({"upstream":field("M64P_BUNDLE_URL"),"version":field("M64P_VERSION"),
        "core_commit":field("M64P_CORE_COMMIT"),"host_api":field("M64P_HOST_API").parse::<u64>().unwrap(),
        "bundle_sha256":field("M64P_BUNDLE_SHA256"),"patchset_sha256":field("M64P_PATCHSET_SHA256"),
        "test_rom_sha256":field("M64P_TEST_ROM_SHA256"),"debugger":true,"core_sha256":hex::encode(Sha256::digest(b"core")),
        "plugin_sha256":plugins,"data_sha256":data});
    fs::write(root.join("emucap-mupen64plus-build.json"), meta.to_string()).unwrap();
    let shared = root.join("recording-data-1");
    let host = verified_host(root, &shared).unwrap().unwrap();
    fs::write(shared.join("RiceVideoLinux.ini"), b"per-game entry").unwrap();
    assert_eq!(
        fs::read(root.join("RiceVideoLinux.ini")).unwrap(),
        b"RiceVideoLinux.ini"
    );
    assert_eq!(
        host["runtime_components_sha256"],
        hex::encode(Sha256::digest(
            serde_json::to_vec(&host["runtime_components"]).unwrap()
        ))
    );
    fs::write(library(PLUGINS[0].1), b"other").unwrap();
    assert!(verified_host(root, &root.join("recording-data-2"))
        .unwrap_err()
        .to_string()
        .contains("plugin differs"));
    fs::write(library(PLUGINS[0].1), PLUGINS[0].1).unwrap();
    fs::write(root.join("mupen64plus.ini"), b"other").unwrap();
    assert!(verified_host(root, &root.join("recording-data-2"))
        .unwrap_err()
        .to_string()
        .contains("shared data differs"));
}

#[test]
fn fixed_interrupt_timing_changes_the_component_identity_and_keeps_hle() {
    let mut host = json!({"runtime_components":{"plugins":{"mupen64plus-rsp-hle":"pinned"}}});
    seal_components(&mut host).unwrap();
    let ordinary = host.clone();
    host["runtime_components"]["randomize_pi_si_interrupt"] = json!(false);
    seal_components(&mut host).unwrap();
    assert_ne!(
        host["runtime_components_sha256"],
        ordinary["runtime_components_sha256"]
    );
    assert_eq!(
        host["runtime_components"]["plugins"],
        ordinary["runtime_components"]["plugins"]
    );
    let expected = Sha256::digest(serde_json::to_vec(&host["runtime_components"]).unwrap());
    assert_eq!(host["runtime_components_sha256"], hex::encode(expected));
}
