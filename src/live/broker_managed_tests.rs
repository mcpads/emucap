use super::*;
use crate::live::broker;
use crate::live::broker_link::{lazy, lazy_with_token};
use crate::live::link::EmulatorLink;
use crate::live::runtime::ManifestSpec;
use serde_json::json;
use std::net::TcpListener;

fn manager(store: &RuntimeStore, port: u16, owner: &str) -> Managed {
    Managed {
        store: store.clone(),
        port,
        owner: owner.into(),
        ready: false,
        staged: None,
    }
}

fn manifest(prepared: &crate::live::runtime::PreparedGeneration) -> CurrentManifest {
    prepared.manifest(ManifestSpec {
        adapter: "openmsx".into(),
        system: "msx".into(),
        content: "test.rom".into(),
        emulator_pid: std::process::id(),
        bridge_pid: None,
        backend_endpoint: None,
        build: Some("test".into()),
    })
}

#[test]
fn dedicated_launch_needs_probe_and_keeps_lifecycle_authority_separate() {
    let tmp = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(tmp.path().join("sessions"));
    let emu = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = emu.local_addr().unwrap().port();
    let console = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = console.local_addr().unwrap().to_string();
    let shared = broker::new_session_token();
    let token = tag(&shared, b"controller", port, "session");
    let root = token.clone();
    std::thread::spawn(move || broker::serve(emu, console, root));
    let timeout = Duration::from_secs(3);
    let mut ordinary = lazy_with_token(&addr, None, &shared, timeout);
    for credential in [
        &shared,
        &tag(&shared, b"controller", port, "other"),
        &tag(&shared, b"controller", port.wrapping_add(1), "session"),
    ] {
        assert!(
            probe_session_with_token_until(&addr, credential, Instant::now() + timeout).is_err()
        );
    }
    assert!(ordinary.stage_broker_launch("ignored").unwrap().is_none());
    assert!(ordinary.endpoint_port().is_none());
    let mut bad = lazy_with_token(&addr, None, &broker::new_session_token(), timeout);
    bad.managed = Some(manager(&store, port, "session"));
    assert!(bad.call("status", json!({})).is_err());
    assert!(bad.endpoint_port().is_none());

    let mut owner = lazy_with_token(&addr, None, &token, timeout);
    owner.managed = Some(manager(&store, port, "session"));
    assert!(owner.endpoint_port().is_none());
    assert!(matches!(
        owner.call("status", json!({})),
        Err(LinkError::NotConnected)
    ));
    assert_eq!(owner.endpoint_port(), Some(port));
    assert_eq!(
        owner.session_token(),
        Some(broker::producer_token_from_controller(&token).as_str())
    );
    let generation = store.prepare(port).unwrap();
    let launch = generation.launch_id();
    let binding = owner.stage_broker_launch(launch).unwrap().unwrap();
    assert_eq!(owner.expected_launch_id.as_deref(), Some(launch));
    assert!(owner.stage_broker_launch("other").is_err());
    owner.finish_broker_launch(false);
    assert!(owner.expected_launch_id.is_none());
    assert!(owner.endpoint_port().is_none());
    assert!(matches!(
        owner.call("status", json!({})),
        Err(LinkError::NotConnected)
    ));
    assert_eq!(
        owner.stage_broker_launch(launch).unwrap(),
        Some(binding.clone())
    );
    let mut current = manifest(&generation);
    current.broker_binding = Some(binding.clone());
    generation.commit(&current).unwrap();
    owner.finish_broker_launch(true);
    let public = current.public_value().to_string();
    assert!(!public.contains(&binding.owner) && !public.contains(&binding.instance));
    assert!(!serde_json::to_string(&current).unwrap().contains(&token));
    assert!(store.live_current_with_auth(port).unwrap().is_none());
    let mut direct = crate::live::tcp::lazy(&format!("127.0.0.1:{port}"), timeout).unwrap();
    direct.set_runtime_store(store.clone());
    assert_eq!(
        direct.runtime_reservations()[0]["reattach"]["reason"],
        "dedicated_broker_required"
    );
    assert!(
        matches!(direct.reattach_runtime(launch),Err(LinkError::Emulator{kind,..}) if kind=="dedicated_broker_required")
    );
    assert!(bad.stage_broker_launch("replacement").is_err());
    let mut same = manager(&store, port, "session");
    assert_eq!(same.target(&token, &addr, timeout).unwrap(), launch);
    assert!(same
        .target(&broker::new_session_token(), &addr, timeout)
        .is_err());
    assert_eq!(same.endpoint(), Some(port), "local stop remains available");
    let mut stranger = manager(&store, port, "different");
    assert!(stranger.endpoint().is_none());
    assert!(stranger.target(&token, &addr, timeout).is_err());
    assert!(lazy(&addr, None, timeout).endpoint_port().is_none());
}

#[test]
fn a_dedicated_controller_cannot_adopt_a_direct_or_misbound_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(tmp.path().join("sessions"));
    let port = 49812;
    let mut owner = manager(&store, port, "same");
    let first = store.prepare(port).unwrap();
    first.commit(&manifest(&first)).unwrap();
    assert!(owner.endpoint().is_none());
    let second = store.prepare(port).unwrap();
    let mut rebound = manifest(&second);
    let token = broker::new_session_token();
    rebound.broker_binding = Some(owner.binding(&token, first.launch_id()));
    second.commit(&rebound).unwrap();
    assert!(owner.endpoint().is_none());
    assert!(owner.target(&token, "127.0.0.1:0", Duration::ZERO).is_err());
}
