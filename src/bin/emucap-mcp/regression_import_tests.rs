use emucap::analysis::bisect::{CmpOp, Predicate};
use emucap::analysis::regression::{self, Case, Expect, Repro, RomRef};
use emucap::mcp_files::MemoryImportRoot;

use crate::regression_import::{add_bounded_total, stage_case, stage_suite, MAX_SUITE_STATE_BYTES};

fn case(id: &str, repro: Repro) -> Case {
    Case {
        format_version: regression::CASE_FORMAT_VERSION,
        id: id.into(),
        description: "authorized regression".into(),
        rom: RomRef {
            sha1: "rom-id".into(),
            path_hint: "game.rom".into(),
        },
        repro,
        predicate: Predicate {
            memory_type: "wram".into(),
            address: 0,
            length: 1,
            op: CmpOp::Eq,
            value: 0,
        },
        expect: Expect::Absent,
    }
}

fn write_case(directory: &std::path::Path, case: &Case) {
    std::fs::create_dir(directory).unwrap();
    std::fs::write(
        directory.join("case.json"),
        serde_json::to_vec(case).unwrap(),
    )
    .unwrap();
}

#[test]
fn regression_import_requires_a_configured_root_and_rejects_outside() {
    let parent = tempfile::tempdir().unwrap();
    let imports = parent.path().join("imports");
    let outside = parent.path().join("outside-case");
    std::fs::create_dir(&imports).unwrap();
    let value = case(
        "outside-case",
        Repro::InputReplay {
            start: "reset".into(),
            movie: "input.movie".into(),
            anchor: None,
        },
    );
    write_case(&outside, &value);
    std::fs::write(outside.join("input.movie"), b"0:a\n").unwrap();
    let root = MemoryImportRoot::open(&imports).unwrap();

    assert!(stage_case(None, &outside).is_err());
    assert!(stage_case(Some(&root), &outside).is_err());
}

#[test]
fn regression_case_is_staged_from_authorized_handles() {
    let imports = tempfile::tempdir().unwrap();
    let source = imports.path().join("case-one");
    let value = case(
        "case-one",
        Repro::InputReplay {
            start: "state-one".into(),
            movie: "input.movie".into(),
            anchor: None,
        },
    );
    write_case(&source, &value);
    std::fs::write(source.join("input.movie"), b"0:a\n").unwrap();
    std::fs::write(source.join("state-one.mss"), b"state").unwrap();
    let root = MemoryImportRoot::open(imports.path()).unwrap();

    let staged = stage_case(Some(&root), &source).unwrap();
    assert_eq!(regression::load_case(staged.path()).unwrap(), value);
    assert_eq!(
        std::fs::read(staged.path().join("input.movie")).unwrap(),
        b"0:a\n"
    );
    assert_eq!(
        std::fs::read(staged.path().join("state-one.mss")).unwrap(),
        b"state"
    );
}

#[cfg(unix)]
#[test]
fn regression_import_rejects_a_linked_member() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let imports = parent.path().join("imports");
    let source = imports.join("case-one");
    std::fs::create_dir(&imports).unwrap();
    let value = case(
        "case-one",
        Repro::InputReplay {
            start: "reset".into(),
            movie: "input.movie".into(),
            anchor: None,
        },
    );
    write_case(&source, &value);
    let outside = parent.path().join("outside.movie");
    std::fs::write(&outside, b"0:secret\n").unwrap();
    symlink(&outside, source.join("input.movie")).unwrap();
    let root = MemoryImportRoot::open(&imports).unwrap();

    assert!(stage_case(Some(&root), &source).is_err());
}

#[cfg(unix)]
#[test]
fn regression_import_rejects_a_hard_linked_member() {
    let parent = tempfile::tempdir().unwrap();
    let imports = parent.path().join("imports");
    let source = imports.join("case-one");
    std::fs::create_dir(&imports).unwrap();
    let value = case(
        "case-one",
        Repro::InputReplay {
            start: "reset".into(),
            movie: "input.movie".into(),
            anchor: None,
        },
    );
    write_case(&source, &value);
    let outside = parent.path().join("outside.movie");
    std::fs::write(&outside, b"0:secret\n").unwrap();
    std::fs::hard_link(&outside, source.join("input.movie")).unwrap();
    let root = MemoryImportRoot::open(&imports).unwrap();

    assert!(stage_case(Some(&root), &source).is_err());
}

#[test]
fn regression_suite_stages_only_case_directories() {
    let imports = tempfile::tempdir().unwrap();
    let suite = imports.path().join("suite");
    std::fs::create_dir(&suite).unwrap();
    std::fs::write(suite.join("notes.txt"), b"ignored").unwrap();
    let source = suite.join("case-one");
    let value = case(
        "case-one",
        Repro::Savestate {
            state_sha1: "state-one".into(),
            advance_frames: 0,
        },
    );
    write_case(&source, &value);
    std::fs::write(source.join("state-one.mss"), b"state").unwrap();
    std::fs::create_dir(suite.join("empty-directory")).unwrap();
    let root = MemoryImportRoot::open(imports.path()).unwrap();

    let staged = stage_suite(Some(&root), &suite).unwrap();
    let cases = regression::load_suite(staged.path()).unwrap();
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].1, value);
}

#[test]
fn regression_suite_rejects_aggregate_movies_during_staging() {
    let imports = tempfile::tempdir().unwrap();
    let suite = imports.path().join("suite");
    std::fs::create_dir(&suite).unwrap();
    for index in 0..17 {
        let id = format!("case-{index}");
        let source = suite.join(&id);
        let value = case(
            &id,
            Repro::InputReplay {
                start: "reset".into(),
                movie: "input.movie".into(),
                anchor: None,
            },
        );
        write_case(&source, &value);
        std::fs::write(source.join("input.movie"), vec![b'a'; 990_000]).unwrap();
    }
    let root = MemoryImportRoot::open(imports.path()).unwrap();

    let error = stage_suite(Some(&root), &suite).err().unwrap();
    assert!(error.contains("movies exceeds"), "{error}");
}

#[test]
fn regression_suite_rejects_aggregate_case_json_during_staging() {
    let imports = tempfile::tempdir().unwrap();
    let suite = imports.path().join("suite");
    std::fs::create_dir(&suite).unwrap();
    for index in 0..17 {
        let id = format!("case-{index}");
        let source = suite.join(&id);
        let mut value = case(
            &id,
            Repro::InputReplay {
                start: "reset".into(),
                movie: "input.movie".into(),
                anchor: None,
            },
        );
        value.description = "d".repeat(990_000);
        write_case(&source, &value);
        std::fs::write(source.join("input.movie"), b"").unwrap();
    }
    let root = MemoryImportRoot::open(imports.path()).unwrap();

    let error = stage_suite(Some(&root), &suite).err().unwrap();
    assert!(error.contains("case JSON exceeds"), "{error}");
}

#[test]
fn regression_suite_rejects_more_than_the_case_limit() {
    let imports = tempfile::tempdir().unwrap();
    let suite = imports.path().join("suite");
    std::fs::create_dir(&suite).unwrap();
    for index in 0..=regression::MAX_SUITE_CASES {
        let id = format!("case-{index:03}");
        let source = suite.join(&id);
        let value = case(
            &id,
            Repro::InputReplay {
                start: "reset".into(),
                movie: "input.movie".into(),
                anchor: None,
            },
        );
        write_case(&source, &value);
        std::fs::write(source.join("input.movie"), b"").unwrap();
    }
    let root = MemoryImportRoot::open(imports.path()).unwrap();

    let error = stage_suite(Some(&root), &suite).err().unwrap();
    assert!(
        error.contains("exceeds") && error.contains("cases"),
        "{error}"
    );
}

#[test]
fn regression_suite_state_aggregate_accepts_the_limit_and_rejects_one_more_byte() {
    let mut total = MAX_SUITE_STATE_BYTES - 1;
    add_bounded_total(&mut total, 1, MAX_SUITE_STATE_BYTES, "states").unwrap();
    assert_eq!(total, MAX_SUITE_STATE_BYTES);

    let error = add_bounded_total(&mut total, 1, MAX_SUITE_STATE_BYTES, "states")
        .expect_err("the aggregate state limit must be enforced");
    assert!(error.contains("states exceeds"), "{error}");
}

#[test]
fn regression_stages_np2kai_identity_only_for_the_matching_state() {
    use sha2::{Digest, Sha256};
    let imports = tempfile::tempdir().unwrap();
    let source = imports.path().join("state-test");
    let value = case(
        "state-test",
        Repro::Savestate {
            state_sha1: "state-one".into(),
            advance_frames: 2,
        },
    );
    write_case(&source, &value);
    let root = MemoryImportRoot::open(imports.path()).unwrap();
    let file = source.join("state-one.mss");
    let metadata = source.join("state-one.mss.emucap.json");
    let data = serde_json::to_vec(&serde_json::json!({
        "format": "np2kai-libretro-state", "system":"pc98", "target_os":"test",
        "target_arch":"test", "media_sha256":"m", "firmware_sha256":"f",
        "core_sha256":"c", "upstream_commit":"u", "patchset_sha256":"p",
        "build_profile":"test", "frontend_build":"b",
        "state_sha256":hex::encode(Sha256::digest(b"state")),
    }))
    .unwrap();
    std::fs::write(&file, b"state").unwrap();
    std::fs::write(&metadata, &data).unwrap();
    let staged = stage_case(Some(&root), &source).unwrap();
    assert_eq!(
        std::fs::read(staged.path().join("state-one.mss.emucap.json")).unwrap(),
        data
    );
    std::fs::write(&file, b"other").unwrap();
    assert!(stage_case(Some(&root), &source).is_err());
    std::fs::write(&file, b"state").unwrap();
    std::fs::hard_link(&metadata, source.join("alias")).unwrap();
    assert!(stage_case(Some(&root), &source).is_err());
    std::fs::remove_file(source.join("alias")).unwrap();
    std::fs::File::create(metadata)
        .unwrap()
        .set_len(emucap::np2kai_adapter::MAX_STATE_SIDECAR_BYTES + 1)
        .unwrap();
    assert!(stage_case(Some(&root), &source).is_err());
}
