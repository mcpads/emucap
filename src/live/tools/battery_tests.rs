use super::*;
use crate::live::link::FakeLink;

#[test]
fn written_file_is_identified_by_size_and_digest() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("game.srm");
    std::fs::write(&path, b"abc").unwrap();
    let mut link = FakeLink::ok(json!({"path": path.to_str().unwrap()}));
    let ToolOutput::Json(result) = save_battery(&mut link).unwrap() else {
        panic!("expected JSON");
    };
    assert_eq!(link.last_method.as_deref(), Some("save_battery"));
    assert_eq!(result["bytes"], 3);
    assert_eq!(
        result["sha256"],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn missing_path_missing_file_and_directory_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("absent.srm");
    for reply in [
        json!({}),
        json!({"path": missing.to_str().unwrap()}),
        json!({"path": root.path().to_str().unwrap()}),
    ] {
        let mut link = FakeLink::ok(reply);
        assert!(save_battery(&mut link).is_err());
    }
}
