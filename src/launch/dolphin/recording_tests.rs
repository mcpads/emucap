use super::add_recording_capabilities;

#[test]
fn stages_each_controller_only_on_its_qualified_system_and_host() {
    for api in [9, 10, 11, 12] {
        for system in ["gamecube", "wii"] {
            let mut identity = serde_json::json!({});
            add_recording_capabilities(&mut identity, system, api, false).unwrap();
            assert_eq!(
                identity.get("wii_acl_capability").is_some(),
                api >= 12 && system == "wii"
            );
            let cpu = &identity["capability"];
            let origins = cpu["origins"].as_array().unwrap();
            assert_eq!(
                origins.iter().any(|o| o == "external_save_alignment"),
                api >= 10
            );
            assert_eq!(
                identity.get("gc_si_capability").is_some(),
                api >= 11 && system == "gamecube"
            );
        }
    }
}

#[test]
fn recording_sys_belongs_to_the_running_generation() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("recording home");
    let exe = home.join("runtime/DolphinNoGUI.exe");
    let adjacent = home.join("runtime/Sys");
    std::fs::create_dir_all(&adjacent).unwrap();
    let sys = super::recording_system_directory(&exe, &home).unwrap();
    assert_eq!(
        sys.canonicalize().unwrap(),
        adjacent.canonicalize().unwrap()
    );
    #[cfg(windows)]
    assert_eq!(sys, std::path::absolute(&adjacent).unwrap());

    let other = root.path().join("other/runtime");
    std::fs::create_dir_all(other.join("Sys")).unwrap();
    assert!(super::recording_system_directory(&other.join("DolphinNoGUI.exe"), &home).is_err());
}

#[test]
fn recording_boot_name_follows_dolphin_boot_parameter_separators() {
    let name = std::path::Path::new(r"\\?\C:\qa\게임 디스크\boot.iso");
    let observed = super::recorded_boot_name(name);
    #[cfg(windows)]
    assert_eq!(observed, "//?/C:/qa/게임 디스크/boot.iso");
    #[cfg(not(windows))]
    assert_eq!(observed, name.to_str().unwrap());
}
