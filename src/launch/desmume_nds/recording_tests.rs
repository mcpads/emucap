use super::*;

#[test]
fn previous_host_is_only_eligible_for_ordinary_clock_launches() {
    let directory = tempfile::tempdir().unwrap();
    let binary = directory.path().join("desmume-cli");
    let metadata = directory.path().join("emucap-desmume-build.json");
    fs::write(&binary, b"previous").unwrap();
    let lock = include_str!("../../../adapters/desmume-nds/upstream.lock");
    let field = |key| {
        lock.lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
    };
    let mut sidecar = json!({"upstream":field("DESMUME_REPO="),"commit":field("DESMUME_COMMIT="),
       "binary_sha256":hex::encode(Sha256::digest(b"previous")),"patchset_sha256":HOST_RTC_PATCHSET});
    fs::write(&metadata, sidecar.to_string()).unwrap();
    let ordinary = host(&binary, false).unwrap().unwrap();
    assert!(ordinary["firmware_manifest"].get("rtc").is_none());
    assert!(host(&binary, true).is_err());
    sidecar["patchset_sha256"] = json!("00".repeat(32));
    fs::write(metadata, sidecar.to_string()).unwrap();
    assert!(host(&binary, false).is_err());
}
