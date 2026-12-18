//! Bind interpreter recording to the pinned CLI and the cartridge bytes it will open.
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

use super::{Launch, LaunchSpec};
use crate::bundle::recording_manifest::ContentIdentity;
use crate::content_identity::hash_regular_file;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Build {
    upstream: String,
    commit: String,
    patchset_sha256: String,
    binary_sha256: String,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub const FIXED_RTC_PROFILE: &str = "nds_fixed_rtc";

// Preserve ordinary launches with the previous NDT1 producer. Only the
// current pin can attest to the scheduler clock extension.
const HOST_RTC_PATCHSET: &str = "70547df86972596bc9bd8575b16f5891414ef7c07d7e562ea0a631f272af5db0";

pub fn fixed_rtc_profile() -> crate::live::runtime::ExecutionProfileIdentity {
    crate::live::runtime::ExecutionProfileIdentity {
        id: FIXED_RTC_PROFILE.into(),
        conditions_sha256: hex::encode(Sha256::digest(
            b"nds-fixed-rtc-v1;direct-cartridge;internal-bios-and-firmware;interpreter;pre-first-dispatch;NRTC1;2000-01-01T00:00:00;floor(nds_timer/67027964);wrap=36525-days",
        )),
    }
}

pub(crate) fn boot_manifest(binary_sha256: &str, fixed_rtc: bool) -> Value {
    let mut boot = json!({"arm7_bios":"internal","arm9_bios":"internal","boot":"direct",
        "firmware":"internal_default","binary_sha256":binary_sha256});
    if fixed_rtc {
        boot["rtc"] = json!("NRTC1");
    }
    boot
}

fn host(binary: &Path, fixed_rtc: bool) -> io::Result<Option<Value>> {
    let sidecar = super::super::native_build_metadata_path(binary, "emucap-desmume-build.json");
    let bytes = match crate::path_safety::read_bounded_regular_file_no_follow(&sidecar, 8192) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let build: Build = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let lock = include_str!("../../../adapters/desmume-nds/upstream.lock");
    let field = |key| {
        lock.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
    };
    if field("DESMUME_REPO") != Some(&build.upstream)
        || field("DESMUME_COMMIT") != Some(&build.commit)
        || (field("DESMUME_PATCHSET_SHA256") != Some(&build.patchset_sha256)
            && (fixed_rtc || build.patchset_sha256 != HOST_RTC_PATCHSET))
        || hash_regular_file(&fs::canonicalize(binary)?, u64::MAX)?.1 != build.binary_sha256
    {
        return Err(invalid(
            "DeSmuME executable or source differs from the pinned build",
        ));
    }
    // The managed CLI supplies no external BIOS or firmware switches. Its HLE and
    // generated firmware defaults are part of the hashed executable.
    // The native save marker and recording manifest must distinguish RTC
    // sources even when the cartridge and the executable are identical.
    let boot = boot_manifest(&build.binary_sha256, fixed_rtc);
    let firmware_manifest_sha256 = hex::encode(Sha256::digest(serde_json::to_vec(&boot)?));
    Ok(Some(
        json!({"upstream":build.upstream,"commit":build.commit,
        "patchset_sha256":build.patchset_sha256,"binary_sha256":build.binary_sha256,
        "firmware_manifest":boot,"firmware_manifest_sha256":firmware_manifest_sha256}),
    ))
}

pub(super) fn bind(
    l: &Launch<'_>,
    mut native: LaunchSpec,
    bridge: LaunchSpec,
    fixed_rtc: bool,
) -> io::Result<(LaunchSpec, LaunchSpec)> {
    if fixed_rtc && (l.display || !l.start_frozen || l.runtime.is_none()) {
        return Err(invalid(
            "nds_fixed_rtc requires a managed headless direct entry",
        ));
    }
    // Do not inherit an RTC selection into an ordinary or unmanaged launch.
    native = native.env("EMUCAP_NDS_RTC", if fixed_rtc { "NRTC1" } else { "" });
    let identity = match l.runtime {
        Some(_) => host(l.binary, fixed_rtc)?,
        None => None,
    };
    let Some(host) = identity else {
        if fixed_rtc {
            return Err(invalid(
                "nds_fixed_rtc requires pinned DeSmuME build metadata",
            ));
        }
        return Ok((
            native
                .env("EMUCAP_NDS_CARTRIDGE_SHA256", "")
                .env("EMUCAP_NDS_FIRMWARE_SHA256", ""),
            bridge
                .env("EMUCAP_NDS_HOST_BUILD", "")
                .env("EMUCAP_NDS_CONTENT_IDENTITY", ""),
        ));
    };
    let source = Path::new(l.content);
    let name = source
        .file_name()
        .ok_or_else(|| invalid("NDS cartridge lacks filename"))?;
    let directory = l
        .log_path
        .parent()
        .ok_or_else(|| invalid("NDS launch lacks generation directory"))?
        .join("recording-rom");
    let target = directory.join(name);
    let arg = native
        .args
        .last_mut()
        .filter(|v| v.as_str() == l.content)
        .ok_or_else(|| invalid("unexpected NDS cartridge argument"))?;
    fs::create_dir(&directory)?;
    let staged = (|| {
        crate::path_safety::atomic_copy_file(source, &target)?;
        hash_regular_file(&target, u64::MAX)
    })();
    let (sha1, sha256, bytes) = match staged {
        Ok(identity) => identity,
        Err(error) => {
            let _ = fs::remove_dir_all(&directory);
            return Err(error);
        }
    };
    *arg = target.to_string_lossy().into_owned();
    native = native
        .env("EMUCAP_NDS_CARTRIDGE_SHA256", sha256.as_str())
        .env(
            "EMUCAP_NDS_FIRMWARE_SHA256",
            host["firmware_manifest_sha256"]
                .as_str()
                .expect("computed firmware identity"),
        );
    let content = ContentIdentity {
        sha1: Some(sha1),
        sha256: Some(sha256),
        bytes,
        path_hint: None,
    };
    Ok((
        native,
        bridge
            .env("EMUCAP_NDS_HOST_BUILD", host.to_string())
            .env("EMUCAP_NDS_CONTENT_IDENTITY", json!(content).to_string()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_host_is_only_eligible_for_ordinary_clock_launches() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("desmume-cli");
        let metadata = directory.path().join("emucap-desmume-build.json");
        fs::write(&binary, b"previous").unwrap();
        let lock = include_str!("../../../adapters/desmume-nds/upstream.lock");
        let field = |key| {
            lock.lines()
                .find_map(|line| line.strip_prefix(key))
                .unwrap()
        };
        let mut sidecar = json!({"upstream":field("DESMUME_REPO="),"commit":field("DESMUME_COMMIT="),
           "binary_sha256":hex::encode(Sha256::digest(b"previous")),"patchset_sha256":HOST_RTC_PATCHSET});
        fs::write(&metadata, sidecar.to_string()).unwrap();
        let ordinary = host(&binary, false).unwrap().unwrap();
        assert!(ordinary["firmware_manifest"].get("rtc").is_none());
        assert!(host(&binary, true).is_err());
        sidecar["patchset_sha256"] = json!("00".repeat(32));
        fs::write(metadata, sidecar.to_string()).unwrap();
        assert!(host(&binary, false).is_err());
    }
}
