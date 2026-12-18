use super::parse_predicate;

#[test]
fn parse_predicate_accepts_hex_like_mcp() {
    // #45: CLI도 0x/$ 16진을 받아야(MCP와 동일). address·value 16진, length 10진.
    let p = parse_predicate("wram:0x7e0010:2:eq:$1234").unwrap();
    assert_eq!(p.address, 0x7e0010);
    assert_eq!(p.value, 0x1234);
    assert_eq!(p.length, 2);
    // 10진도 여전히 동작
    let d = parse_predicate("wram:100:1:eq:5").unwrap();
    assert_eq!(d.address, 100);
    assert_eq!(d.value, 5);
}

#[test]
fn composite_pin_requires_a_descriptor_and_a_tracking_graph_id() {
    let dir = tempfile::tempdir().unwrap();
    let cue = dir.path().join("disc.CUE");
    // The CLI must never chase the unapproved reference inside a descriptor.
    std::fs::write(&cue, b"FILE missing.bin BINARY").unwrap();
    let id = format!("sha256-{}", "ba".repeat(32));
    assert_eq!(super::rom_identity(&cue, Some(&id)).unwrap(), id);
    assert_eq!(
        super::rom_identity(&cue, None).unwrap(),
        emucap::rom::sha1_of_file(&cue).unwrap()
    );
    for bad in [
        "sha256-123",
        &id.to_uppercase(),
        &"0".repeat(40),
        &format!("sha256-{}", "z".repeat(64)),
    ] {
        assert!(super::rom_identity(&cue, Some(bad)).is_err());
    }
    let rom = dir.path().join("game.nes");
    std::fs::write(&rom, b"rom").unwrap();
    assert!(super::rom_identity(&rom, Some(&id)).is_err());
}

#[test]
fn copy_state_preserves_a_plain_save_and_rejects_an_unrelated_sidecar() {
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    let saved = source.path().join("original.state");
    std::fs::write(&saved, b"state").unwrap();
    let id = super::copy_state(&saved, destination.path()).unwrap();
    assert_eq!(
        std::fs::read(destination.path().join(format!("{id}.mss"))).unwrap(),
        b"state"
    );
    std::fs::write(emucap::np2kai_adapter::state_sidecar(&saved), b"{}").unwrap();
    let other = tempfile::tempdir().unwrap();
    assert!(super::copy_state(&saved, other.path()).is_err());
    assert!(!other.path().join(format!("{id}.mss.emucap.json")).exists());
}
