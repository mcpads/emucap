use super::{patch_required, PreparedPortable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeComponents {
    pub managed_assembly_sha256: String,
    pub native_core: String,
    pub native_core_sha256: String,
}

impl RuntimeComponents {
    pub fn fingerprint(&self) -> String {
        // Field order and compact UTF-8 JSON are the canonical inventory encoding.
        hex::encode(Sha256::digest(
            serde_json::to_vec(self).expect("string fields"),
        ))
    }

    pub(super) fn verify(&self, binary: &Path, extracted: bool) -> io::Result<()> {
        let core_name = if cfg!(target_os = "macos") {
            "MesenCore.dylib"
        } else if cfg!(windows) {
            "MesenCore.dll"
        } else {
            "MesenCore.so"
        };
        if self.native_core != core_name
            || [&self.managed_assembly_sha256, &self.native_core_sha256]
                .iter()
                .any(|s| {
                    s.len() != 64
                        || !s
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
        {
            return Err(patch_required("invalid runtime component inventory"));
        }
        let directory = binary
            .parent()
            .ok_or_else(|| patch_required("missing runtime directory"))?;
        for (name, expected) in [
            ("Mesen.dll", &self.managed_assembly_sha256),
            (core_name, &self.native_core_sha256),
        ] {
            let path = directory.join(name);
            let actual = match crate::content_identity::hash_regular_file(&path, u64::MAX) {
                Ok((_, sha256, _)) => sha256,
                Err(e)
                    if !extracted && name == core_name && e.kind() == io::ErrorKind::NotFound =>
                {
                    continue
                }
                Err(e) => return Err(patch_required(format!("cannot open {name}: {e}"))),
            };
            if &actual != expected {
                return Err(patch_required(format!(
                    "runtime component digest mismatch: {name}"
                )));
            }
        }
        Ok(())
    }
}

pub(super) struct ExtractionCheck {
    directory: PathBuf,
}

impl ExtractionCheck {
    pub fn new(portable: &PreparedPortable) -> io::Result<Self> {
        // A fresh private directory outside the copied app cannot contain a stale approval.
        let directory = portable
            .home
            .join(format!("components-{}", ulid::Ulid::generate()));
        crate::private_fs::create_private_dir(&directory)?;
        Ok(Self { directory })
    }

    pub fn path(&self) -> &Path {
        &self.directory
    }

    pub fn approve(
        &self,
        pid: u32,
        binary: &Path,
        inventory: &RuntimeComponents,
    ) -> io::Result<()> {
        // The entry script can signal only after the CLR has extracted and loaded the native core.
        let ready = self.directory.join("extracted");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready.try_exists()? {
            if !crate::launch::process_alive(pid) || Instant::now() >= deadline {
                return Err(patch_required(
                    "Mesen did not signal native core extraction",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        inventory.verify(binary, true).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("post-extraction verification failed: {e}"),
            )
        })?;
        let temp = self.directory.join("approval.tmp");
        let mut file = crate::private_fs::create_private_file(&temp)?;
        file.write_all(inventory.fingerprint().as_bytes())?;
        drop(file);
        std::fs::rename(temp, self.directory.join("approved"))
    }
}
