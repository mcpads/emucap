use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

fn index(rows: &[(&str, &str)]) -> Vec<u8> {
    let mut bytes = String::from("{\"origin\":\"reset_release\",\"f_start\":1,\"f_end\":11}\n");
    for &(path, pin) in rows {
        bytes.push_str(&format!(
            "{}\n",
            json!({"bundle_path":path,"manifest_sha256":pin})
        ));
    }
    bytes.into_bytes()
}

#[test]
fn canonical_index_preserves_only_interval_and_ordered_manifest_pins() {
    let a = hex::encode([1; 32]);
    let b = hex::encode([2; 32]);
    let mut chain = [0u8; 32];
    for byte in [1, 2] {
        let mut sha = Sha256::new();
        sha.update(b"emucap-snes-ppu-lineage-campaign-v1\0");
        sha.update(chain);
        sha.update([byte; 32]);
        chain = sha.finalize().into();
    }
    let pin = hex::encode(chain);
    let orig = index(&[("subdir/a", &a), ("other/b", &b)]);
    let mut count = 0;
    let checked = read(&mut orig.as_slice(), &pin, |_| {
        count += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(count, 2);
    let portable = String::from_utf8(checked.bytes).unwrap();
    assert!(!portable.contains("subdir") && !portable.contains("other"));
    assert!(portable.contains("window-00000") && portable.contains("window-00001"));
    let reread = read(&mut portable.as_bytes(), &pin, |_| Ok(())).unwrap();
    assert_eq!(reread.bytes, portable.as_bytes());
    for bad in [
        index(&[]),
        index(&[("b", &b), ("a", &a)]),
        index(&[("a", &a)]),
        index(&[("a", "bad")]),
    ] {
        assert!(read(&mut bad.as_slice(), &pin, |_| Ok(())).is_err());
    }
}
