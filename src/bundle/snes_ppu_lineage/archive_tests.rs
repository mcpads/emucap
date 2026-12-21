use super::*;

#[test]
fn archive_budget_counts_index_manifests_and_members_without_wrapping() {
    assert_eq!(
        reserve(MAX_EXPANDED_BYTES - 2, 2).unwrap(),
        MAX_EXPANDED_BYTES
    );
    assert!(reserve(MAX_EXPANDED_BYTES, 1).is_err());
    assert!(reserve(1, u64::MAX).is_err());
}

#[test]
fn reject_untrusted_index_names_before_writing_any_files() {
    let digest = "ab".repeat(32);
    let chain = hex::encode(super::super::campaign::extend_chain([0; 32], &digest).unwrap());
    let temp = tempfile::tempdir().unwrap();
    for path in ["alias", "outside/file", "../redirected", "window-00001"] {
        let raw=format!("{{\"origin\":\"reset_release\",\"f_start\":1,\"f_end\":2}}\n{{\"bundle_path\":\"{path}\",\"manifest_sha256\":\"{digest}\"}}\n");
        let mut file = tempfile::tempfile().unwrap();
        let mut builder = codec::writer(&mut file).unwrap();
        builder
            .append(
                &codec::header(INDEX, raw.len() as u64).unwrap(),
                raw.as_bytes(),
            )
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        file.rewind().unwrap();
        let err = decode(&mut file, &chain, Some(temp.path())).err().unwrap();
        assert!(err.to_string().contains("noncanonical"), "{err}");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
