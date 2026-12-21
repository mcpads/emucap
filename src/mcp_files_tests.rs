use super::mcp_files::{
    mcp_export_root_from_env, memory_import_root_from_env, McpExportRoot, MemoryImportRoot,
    EMUCAP_EXPORT_ROOT, EMUCAP_MEMORY_IMPORT_ROOT,
};
use std::io::{ErrorKind, Read};
use std::path::Path;

fn read_all(mut file: std::fs::File) -> Vec<u8> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    bytes
}

fn assert_generic_import_denial(error: std::io::Error) {
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        error.to_string(),
        "input file is not an authorized regular import member"
    );
}

#[test]
fn roots_require_absolute_existing_directories() {
    let temporary = tempfile::tempdir().unwrap();
    let file = temporary.path().join("ordinary.bin");
    std::fs::write(&file, b"data").unwrap();
    let missing = temporary.path().join("missing");

    for invalid in [
        Path::new("relative-root"),
        missing.as_path(),
        file.as_path(),
    ] {
        assert!(MemoryImportRoot::open(invalid).is_err());
        assert!(McpExportRoot::open(invalid).is_err());
    }
}

#[cfg(unix)]
#[test]
fn roots_reject_a_configured_symlink() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let real = parent.path().join("real");
    let link = parent.path().join("link");
    std::fs::create_dir(&real).unwrap();
    symlink(&real, &link).unwrap();

    assert!(MemoryImportRoot::open(&link).is_err());
    assert!(McpExportRoot::open(&link).is_err());
}

#[test]
fn environment_roots_are_optional_but_invalid_set_values_fail() {
    let _lock = crate::test_env::lock_env();
    let _restore = crate::test_env::EnvGuard::new(&[EMUCAP_MEMORY_IMPORT_ROOT, EMUCAP_EXPORT_ROOT]);
    std::env::remove_var(EMUCAP_MEMORY_IMPORT_ROOT);
    std::env::remove_var(EMUCAP_EXPORT_ROOT);
    assert!(memory_import_root_from_env().unwrap().is_none());
    assert!(mcp_export_root_from_env().unwrap().is_none());

    std::env::set_var(EMUCAP_MEMORY_IMPORT_ROOT, "relative");
    std::env::set_var(EMUCAP_EXPORT_ROOT, "relative");
    assert!(memory_import_root_from_env().is_err());
    assert!(mcp_export_root_from_env().is_err());

    let temporary = tempfile::tempdir().unwrap();
    std::env::set_var(EMUCAP_MEMORY_IMPORT_ROOT, temporary.path());
    std::env::set_var(EMUCAP_EXPORT_ROOT, temporary.path());
    assert!(memory_import_root_from_env().unwrap().is_some());
    assert!(mcp_export_root_from_env().unwrap().is_some());
}

#[test]
fn import_opens_only_regular_members_below_the_pinned_root() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    let nested = root_path.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let member = nested.join("member.bin");
    std::fs::write(&member, b"selected").unwrap();
    let root = MemoryImportRoot::open(&root_path).unwrap();
    let cloned = root.clone();

    assert_eq!(read_all(cloned.open_file(&member).unwrap()), b"selected");
    assert_generic_import_denial(
        root.open_file(parent.path().join("outside.bin"))
            .unwrap_err(),
    );
    assert_generic_import_denial(root.open_file("relative.bin").unwrap_err());
    assert_generic_import_denial(
        root.open_file(root_path.join("nested/../member.bin"))
            .unwrap_err(),
    );
}

#[test]
fn import_does_not_reveal_whether_an_outside_path_exists() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    std::fs::create_dir(&root_path).unwrap();
    let outside = parent.path().join("outside.bin");
    std::fs::write(&outside, b"secret").unwrap();
    let root = MemoryImportRoot::open(root_path).unwrap();

    let existing = root.open_file(&outside).unwrap_err();
    let missing = root
        .open_file(parent.path().join("missing.bin"))
        .unwrap_err();
    assert_eq!(existing.kind(), missing.kind());
    assert_eq!(existing.to_string(), missing.to_string());
    assert_generic_import_denial(existing);
}

#[cfg(unix)]
#[test]
fn import_rejects_final_and_intermediate_symlinks() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    let real = root_path.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let member = real.join("member.bin");
    std::fs::write(&member, b"secret").unwrap();
    symlink(&member, root_path.join("file-link.bin")).unwrap();
    symlink(&real, root_path.join("directory-link")).unwrap();
    let root = MemoryImportRoot::open(&root_path).unwrap();

    assert_generic_import_denial(root.open_file(root_path.join("file-link.bin")).unwrap_err());
    assert_generic_import_denial(
        root.open_file(root_path.join("directory-link/member.bin"))
            .unwrap_err(),
    );
}

#[cfg(unix)]
#[test]
fn import_rejects_hard_links_and_special_files() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    std::fs::create_dir(&root_path).unwrap();
    let outside = parent.path().join("outside.bin");
    std::fs::write(&outside, b"secret").unwrap();
    let hard_link = root_path.join("hard-link.bin");
    std::fs::hard_link(&outside, &hard_link).unwrap();
    let fifo = root_path.join("pipe");
    let fifo_name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: fifo_name is a live NUL-terminated path and the mode is a valid permission mask.
    assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    let root = MemoryImportRoot::open(&root_path).unwrap();

    assert_generic_import_denial(root.open_file(&hard_link).unwrap_err());
    assert_generic_import_denial(root.open_file(&fifo).unwrap_err());
}

#[cfg(unix)]
#[test]
fn import_root_handle_survives_path_replacement() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    let moved = parent.path().join("admitted");
    std::fs::create_dir(&root_path).unwrap();
    std::fs::write(root_path.join("member.bin"), b"admitted").unwrap();
    let root = MemoryImportRoot::open(&root_path).unwrap();

    std::fs::rename(&root_path, &moved).unwrap();
    std::fs::create_dir(&root_path).unwrap();
    std::fs::write(root_path.join("member.bin"), b"replacement").unwrap();

    assert_eq!(
        root.read_bounded_file(root_path.join("member.bin"), 8)
            .unwrap(),
        b"admitted"
    );
    assert!(root
        .read_bounded_file(root_path.join("member.bin"), 7)
        .is_err());
}

#[cfg(unix)]
#[test]
fn import_directory_rejects_final_and_intermediate_symlinks() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    let real = root_path.join("real");
    let nested = real.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    symlink(&nested, root_path.join("final-link")).unwrap();
    symlink(&real, root_path.join("intermediate-link")).unwrap();
    let root = MemoryImportRoot::open(&root_path).unwrap();

    assert_generic_import_denial(
        root.open_directory(root_path.join("final-link"))
            .unwrap_err(),
    );
    assert_generic_import_denial(
        root.open_directory(root_path.join("intermediate-link/nested"))
            .unwrap_err(),
    );
}

#[cfg(unix)]
#[test]
fn import_directory_detects_path_replacement_but_retains_admitted_members() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    let selected = root_path.join("selected");
    let moved = root_path.join("admitted");
    std::fs::create_dir_all(&selected).unwrap();
    std::fs::write(selected.join("member.bin"), b"admitted").unwrap();
    let root = MemoryImportRoot::open(&root_path).unwrap();
    let directory = root.open_directory(&selected).unwrap();

    std::fs::rename(&selected, &moved).unwrap();
    std::fs::create_dir(&selected).unwrap();
    std::fs::write(selected.join("member.bin"), b"replacement").unwrap();

    assert_eq!(
        directory.read_bounded_member("member.bin", 8).unwrap(),
        b"admitted"
    );
    assert!(directory.child_directories(1).is_err());
}

#[cfg(unix)]
#[test]
fn import_directory_rejects_linked_members_and_symlink_entries() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("imports");
    let selected = root_path.join("selected");
    let real_child = selected.join("real-child");
    std::fs::create_dir_all(&real_child).unwrap();
    let outside = parent.path().join("outside.bin");
    std::fs::write(&outside, b"outside").unwrap();
    std::fs::hard_link(&outside, selected.join("hard-link.bin")).unwrap();
    symlink(&real_child, selected.join("linked-child")).unwrap();
    let root = MemoryImportRoot::open(&root_path).unwrap();
    let directory = root.open_directory(&selected).unwrap();

    assert!(directory.read_bounded_member("hard-link.bin", 8).is_err());
    assert!(directory.child_directories(8).is_err());
}

#[test]
fn import_directory_enforces_the_enumeration_entry_limit() {
    let root_path = tempfile::tempdir().unwrap();
    let selected = root_path.path().join("selected");
    std::fs::create_dir_all(selected.join("one")).unwrap();
    std::fs::create_dir(selected.join("two")).unwrap();
    let root = MemoryImportRoot::open(root_path.path()).unwrap();
    let directory = root.open_directory(&selected).unwrap();

    assert_eq!(directory.child_directories(2).unwrap().len(), 2);
    assert_eq!(
        directory.child_directories(1).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}

#[test]
fn export_fresh_slot_publishes_once_and_exposes_its_path() {
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    let destination = nested.join("capture.bin");
    let exports = McpExportRoot::open(root.path()).unwrap();
    let slot = exports.clone().admit_new_file(&destination).unwrap();

    assert_eq!(
        slot.path(),
        std::fs::canonicalize(&nested).unwrap().join("capture.bin")
    );
    slot.publish_new(b"capture").unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), b"capture");
    assert_eq!(
        slot.publish_new(b"replacement").unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&destination).unwrap(), b"capture");
}

#[test]
fn export_directory_slot_requires_a_fresh_leaf_and_pins_its_parent() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("exports");
    std::fs::create_dir(&root_path).unwrap();
    let exports = McpExportRoot::open(&root_path).unwrap();
    let destination = root_path.join("memory-dump");
    let slot = exports.admit_new_directory(&destination).unwrap();

    assert_eq!(
        slot.path(),
        std::fs::canonicalize(&root_path)
            .unwrap()
            .join("memory-dump")
    );
    std::fs::create_dir(slot.path()).unwrap();
    assert!(exports.admit_new_directory(&destination).is_err());
}

#[test]
fn export_rejects_outside_existing_and_missing_parent_destinations() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("exports");
    let outside = parent.path().join("exports-other");
    std::fs::create_dir(&root_path).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let exports = McpExportRoot::open(&root_path).unwrap();

    let existing_outside = exports
        .admit_new_file(outside.join("outside.bin"))
        .unwrap_err();
    let missing_outside = exports
        .admit_new_file(parent.path().join("missing-outside/outside.bin"))
        .unwrap_err();
    assert_eq!(existing_outside.kind(), missing_outside.kind());
    assert_eq!(existing_outside.to_string(), missing_outside.to_string());
    let existing = root_path.join("existing.bin");
    std::fs::write(&existing, b"existing").unwrap();
    assert_eq!(
        exports.admit_new_file(&existing).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert!(exports
        .admit_new_file(root_path.join("missing/child.bin"))
        .is_err());
}

#[cfg(unix)]
#[test]
fn export_rejects_symlink_leaf_and_directory_components() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("exports");
    let real = root_path.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let protected = parent.path().join("protected.bin");
    std::fs::write(&protected, b"protected").unwrap();
    symlink(&protected, root_path.join("leaf.bin")).unwrap();
    symlink(&real, root_path.join("directory-link")).unwrap();
    let exports = McpExportRoot::open(&root_path).unwrap();

    assert!(exports.admit_new_file(root_path.join("leaf.bin")).is_err());
    assert!(exports
        .admit_new_file(root_path.join("directory-link/new.bin"))
        .is_err());
    assert_eq!(std::fs::read(&protected).unwrap(), b"protected");
}

#[test]
fn export_publish_new_never_clobbers_a_racing_leaf() {
    let root = tempfile::tempdir().unwrap();
    let destination = root.path().join("capture.bin");
    let exports = McpExportRoot::open(root.path()).unwrap();
    let slot = exports.admit_new_file(&destination).unwrap();
    std::fs::write(&destination, b"racer").unwrap();

    assert_eq!(
        slot.publish_new(b"capture").unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&destination).unwrap(), b"racer");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn export_slot_parent_handle_survives_ancestor_replacement() {
    let root = tempfile::tempdir().unwrap();
    let selected = root.path().join("selected");
    let admitted = root.path().join("admitted");
    std::fs::create_dir(&selected).unwrap();
    let destination = selected.join("capture.bin");
    let exports = McpExportRoot::open(root.path()).unwrap();
    let slot = exports.admit_new_file(&destination).unwrap();

    std::fs::rename(&selected, &admitted).unwrap();
    std::fs::create_dir(&selected).unwrap();
    slot.publish_new(b"capture").unwrap();

    assert!(!selected.join("capture.bin").exists());
    assert_eq!(
        std::fs::read(admitted.join("capture.bin")).unwrap(),
        b"capture"
    );
}

#[cfg(unix)]
#[test]
fn export_root_replacement_is_not_admitted() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("exports");
    let moved = parent.path().join("admitted-root");
    std::fs::create_dir(&root_path).unwrap();
    let exports = McpExportRoot::open(&root_path).unwrap();

    std::fs::rename(&root_path, &moved).unwrap();
    std::fs::create_dir(&root_path).unwrap();

    assert!(exports
        .admit_new_file(root_path.join("capture.bin"))
        .is_err());
    assert!(exports.authorize_existing_directory(&root_path).is_err());
    assert!(!root_path.join("capture.bin").exists());
    assert!(!moved.join("capture.bin").exists());
}

#[test]
fn export_authorizes_only_existing_real_directories_below_root() {
    let parent = tempfile::tempdir().unwrap();
    let root_path = parent.path().join("exports");
    let nested = root_path.join("nested");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let ordinary = root_path.join("ordinary.bin");
    std::fs::write(&ordinary, b"file").unwrap();
    let exports = McpExportRoot::open(&root_path).unwrap();

    assert_eq!(
        exports.authorize_existing_directory(&nested).unwrap(),
        std::fs::canonicalize(&nested).unwrap()
    );
    assert_eq!(
        exports.authorize_existing_directory(&root_path).unwrap(),
        std::fs::canonicalize(&root_path).unwrap()
    );
    assert!(exports.authorize_existing_directory(&outside).is_err());
    assert!(exports
        .authorize_existing_directory("relative-directory")
        .is_err());
    assert!(exports.authorize_existing_directory(&ordinary).is_err());
}

#[cfg(unix)]
#[test]
fn export_directory_authorization_rejects_symlink_components() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = root.path().join("link");
    symlink(&real, &link).unwrap();
    let exports = McpExportRoot::open(root.path()).unwrap();

    assert!(exports.authorize_existing_directory(&link).is_err());
}

#[cfg(windows)]
#[test]
fn native_drive_path_rechecks_the_admitted_slot_and_preserves_the_leaf() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("저장 경로");
    std::fs::create_dir(&parent).unwrap();
    let root = McpExportRoot::open(&parent).unwrap();
    let slot = root.admit_new_file(parent.join("대기.mark")).unwrap();
    let path = slot.windows_drive_path().unwrap();
    assert!(path.is_absolute());
    assert!(!path.to_str().unwrap().starts_with(r"\\?\"));
    assert_eq!(path.file_name(), slot.path().file_name());
    std::fs::write(path, b"first publication").unwrap();
    assert_eq!(std::fs::read(slot.path()).unwrap(), b"first publication");
    assert!(slot.windows_drive_path().is_err());
}
