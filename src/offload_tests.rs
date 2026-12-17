use super::*;

fn offload_at(
    value: &serde_json::Value,
    root: &std::path::Path,
    path: &std::path::Path,
) -> Result<serde_json::Value, String> {
    let root = crate::mcp_files::McpExportRoot::open(root).map_err(|error| error.to_string())?;
    let slot = root
        .admit_new_file(path)
        .map_err(|error| error.to_string())?;
    offload_result_to_slot(value, &slot)
}

#[test]
fn offload_writes_file_and_returns_summary() {
    let dir = tempfile::TempDir::new().unwrap();
    let p = dir.path().join("out.json");
    let v = serde_json::json!({"rows": [{"a":1},{"a":2},{"a":3},{"a":4}]});
    let s = offload_at(&v, dir.path(), &p).unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap().join("out.json");
    assert_eq!(
        s["output_path"],
        serde_json::json!(canonical.display().to_string())
    );
    assert!(s["bytes"].as_u64().unwrap() > 0);
    assert_eq!(s["count"], serde_json::json!(4)); // 첫 배열 필드 길이
    assert_eq!(s["head"].as_array().unwrap().len(), 3); // head=첫 3
                                                        // 파일에 전체가 보존
    let back: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    assert_eq!(back, v);
}

#[test]
fn offload_top_level_array() {
    let dir = tempfile::TempDir::new().unwrap();
    let p = dir.path().join("arr.json");
    let v = serde_json::json!([1, 2, 3, 4, 5]);
    let s = offload_at(&v, dir.path(), &p).unwrap();
    assert_eq!(s["count"], serde_json::json!(5));
    assert_eq!(s["head"].as_array().unwrap().len(), 3);
    assert!(s["offloaded"].as_bool().unwrap());
}

#[test]
fn offload_rejects_missing_parent_without_creating_it() {
    let dir = tempfile::TempDir::new().unwrap();
    let p = dir.path().join("a/b/c/out.json");
    let v = serde_json::json!({"x": 1});
    assert!(offload_at(&v, dir.path(), &p).is_err());
    assert!(!dir.path().join("a").exists());
}

#[test]
fn offload_no_array_no_count() {
    let dir = tempfile::TempDir::new().unwrap();
    let p = dir.path().join("scalar.json");
    let v = serde_json::json!({"x": 42, "y": "hello"});
    let s = offload_at(&v, dir.path(), &p).unwrap();
    assert!(s.get("count").is_none());
    assert!(s.get("head").is_none());
    assert!(s["bytes"].as_u64().unwrap() > 0);
}

#[cfg(unix)]
#[test]
fn offload_rejects_a_destination_symlink() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::TempDir::new().unwrap();
    let outside = dir.path().join("outside.json");
    std::fs::write(&outside, "original").unwrap();
    let output = dir.path().join("output.json");
    symlink(&outside, &output).unwrap();
    assert!(offload_at(&serde_json::json!({"x": 1}), dir.path(), &output).is_err());
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "original");
}

#[test]
fn offload_refuses_to_replace_an_existing_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let output = dir.path().join("out.json");
    std::fs::write(&output, b"previous").unwrap();

    assert!(offload_at(&serde_json::json!({"x": 1}), dir.path(), &output).is_err());
    assert_eq!(std::fs::read(output).unwrap(), b"previous");
}

#[test]
fn offload_rejects_a_path_outside_the_export_root() {
    let root = tempfile::TempDir::new().unwrap();
    let outside = tempfile::TempDir::new().unwrap();
    let output = outside.path().join("out.json");

    assert!(offload_at(&serde_json::json!({"x": 1}), root.path(), &output).is_err());
    assert!(!output.exists());
}
