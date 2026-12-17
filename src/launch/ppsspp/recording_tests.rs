use super::*;
use tempfile::tempdir;

#[test]
fn asset_destinations_cannot_be_reused_or_overwritten() {
    let source = tempdir().unwrap();
    let target = tempdir().unwrap();
    fs::write(source.path().join("font"), b"selected").unwrap();
    let previous = target.path().join("font");
    fs::write(&previous, b"unrelated").unwrap();
    assert_eq!(
        copy_assets(source.path(), target.path())
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(previous).unwrap(), b"unrelated");
}

#[test]
fn missing_member_fails_the_batch_after_the_other_workers_finish() {
    let source = tempdir().unwrap();
    let target = tempdir().unwrap();
    for i in 0..ASSET_COPY_WORKERS {
        fs::write(source.path().join(format!("member-{i}")), b"data").unwrap();
    }
    let mut paths = Vec::new();
    plan_assets(source.path(), target.path(), Path::new(""), &mut paths).unwrap();
    fs::remove_file(source.path().join(&paths[0])).unwrap();
    let error = copy_planned_assets(source.path(), target.path(), &paths).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    for path in &paths[1..] {
        assert_eq!(fs::read(target.path().join(path)).unwrap(), b"data");
    }
}

#[test]
fn staged_assets_keep_sorted_keys_and_independent_bytes_across_launches() {
    let source = tempdir().unwrap();
    let mut expected = BTreeMap::new();
    let targets = [tempdir().unwrap(), tempdir().unwrap()];
    for i in (0..19).rev() {
        let key = format!("nested/{}/member-{i}", i % 3);
        let file = source.path().join(&key);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let data = vec![i as u8; i * 73];
        fs::write(&file, &data).unwrap();
        expected.insert(key, hex::encode(Sha256::digest(&data)));
    }
    for target in &targets {
        let files = copy_assets(source.path(), target.path()).unwrap();
        assert_eq!(files, expected);
        for (key, digest) in files {
            let data = fs::read(target.path().join(key)).unwrap();
            assert_eq!(hex::encode(Sha256::digest(data)), digest);
        }
    }
    let sample = "nested/1/member-1";
    fs::write(targets[0].path().join(sample), b"changed").unwrap();
    assert_eq!(fs::read(targets[1].path().join(sample)).unwrap(), [1; 73]);
    assert_eq!(fs::read(source.path().join(sample)).unwrap(), [1; 73]);
}

#[cfg(unix)]
#[test]
fn asset_tree_refuses_a_symlink_to_an_external_file_or_directory() {
    let outside = tempdir().unwrap();
    let file = outside.path().join("private");
    fs::write(&file, b"private").unwrap();
    for referent in [file.as_path(), outside.path()] {
        let source = tempdir().unwrap();
        let target = tempdir().unwrap();
        std::os::unix::fs::symlink(referent, source.path().join("alias")).unwrap();
        assert!(copy_assets(source.path(), target.path()).is_err());
        assert!(!target.path().join("alias").exists());
    }
}

#[cfg(unix)]
#[test]
fn queued_assets_recheck_directory_components_before_copy() {
    for replace_source in [true, false] {
        let source = tempdir().unwrap();
        let target = tempdir().unwrap();
        let external = tempdir().unwrap();
        fs::create_dir(source.path().join("flash0")).unwrap();
        fs::write(source.path().join("flash0/font"), b"source").unwrap();
        fs::write(external.path().join("font"), b"external").unwrap();
        let mut paths = Vec::new();
        plan_assets(source.path(), target.path(), Path::new(""), &mut paths).unwrap();
        let replaced = if replace_source {
            source.path()
        } else {
            target.path()
        };
        fs::rename(replaced.join("flash0"), replaced.join("before")).unwrap();
        std::os::unix::fs::symlink(external.path(), replaced.join("flash0")).unwrap();
        assert!(copy_planned_assets(source.path(), target.path(), &paths).is_err());
        assert_eq!(fs::read(external.path().join("font")).unwrap(), b"external");
        let reserved = if replace_source {
            "flash0/font"
        } else {
            "before/font"
        };
        assert_eq!(fs::read(target.path().join(reserved)).unwrap(), b"");
    }
}
