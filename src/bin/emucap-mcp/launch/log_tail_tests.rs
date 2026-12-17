use super::*;

#[test]
fn tail_keeps_the_last_whole_lines_within_its_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("adapter.log");
    let mut text = String::new();
    for index in 0..400 {
        text.push_str(&format!("line {index}\n\n"));
    }
    text.push_str("Battery file is 3 bytes; the cartridge save memory is 4 bytes.\n");
    std::fs::write(&log, text).unwrap();
    let tail = read(&serde_json::json!({"log": log})).unwrap();
    assert_eq!(tail.len(), MAX_LINES);
    assert_eq!(tail[MAX_LINES - 2], "line 399");
    assert!(tail[MAX_LINES - 1].starts_with("Battery file is 3 bytes"));
}

#[test]
fn absent_or_empty_logs_report_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("adapter.log");
    assert!(read(&serde_json::json!({"log": log})).is_none());
    std::fs::write(&log, "\n\n").unwrap();
    assert!(read(&serde_json::json!({"log": log})).is_none());
    assert!(read(&serde_json::json!({})).is_none());
}
