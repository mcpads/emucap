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
