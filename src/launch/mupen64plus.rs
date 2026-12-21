//! Isolated launcher for the debugger-enabled Mupen64Plus N64 adapter.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use super::{find_on_path, is_runnable_file, spawn_detached, LaunchSpec, RuntimeEnv};

// Compatibility generation of the published host ABI, not a patch revision.
// Additive exports retain this generation; the loader checks required symbols
// and managed launch separately checks the exact pinned patchset.
pub const REQUIRED_HOST_API: u32 = 9;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildMetadata {
    pub upstream: String,
    pub version: String,
    pub core_commit: String,
    pub host_api: u32,
    pub bundle_sha256: String,
    pub patchset_sha256: String,
    pub test_rom_sha256: String,
    pub debugger: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_sha256: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub data_sha256: BTreeMap<String, String>,
}

pub struct Launch<'a> {
    pub binary: &'a Path,
    pub repo_root: &'a Path,
    pub root: &'a Path,
    pub content: &'a Path,
    pub log_path: &'a Path,
    pub port: u16,
    pub name: Option<&'a str>,
    pub session_token: Option<&'a str>,
    pub runtime: Option<RuntimeEnv<'a>>,
    pub display: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    pub pid: u32,
    pub runtime_home: PathBuf,
}

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "emucap-mupen64plus.exe"
    } else {
        "emucap-mupen64plus"
    }
}

pub fn resolve_binary(repo_root: &Path) -> Option<PathBuf> {
    if !cfg!(any(unix, windows)) {
        return None;
    }
    if let Some(explicit) = std::env::var_os("EMUCAP_M64P_BIN") {
        let path = PathBuf::from(explicit);
        return is_runnable_file(&path).then_some(path);
    }
    let name = binary_name();
    let mut candidates = Vec::new();
    if let Ok(executable) = std::env::current_exe() {
        if let Some(directory) = executable.parent() {
            candidates.push(directory.join(name));
        }
    }
    candidates.push(repo_root.join("target/release").join(name));
    candidates.push(repo_root.join("target/debug").join(name));
    candidates
        .into_iter()
        .find(|path| is_runnable_file(path))
        .or_else(|| find_on_path(name))
}

pub fn default_root(repo_root: &Path) -> PathBuf {
    let lock = std::fs::read_to_string(repo_root.join("adapters/mupen64plus/upstream.lock"))
        .unwrap_or_default();
    let version = lock_value(&lock, "M64P_VERSION").unwrap_or_else(|| "invalid-lock".into());
    repo_root.join(format!(
        "adapters/mupen64plus/work/mupen64plus-bundle-src-{version}/test"
    ))
}

pub fn resolve_root(repo_root: &Path, display: bool) -> Option<PathBuf> {
    let root = std::env::var_os("EMUCAP_M64P_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_root(repo_root));
    require_compatible_root(repo_root, &root, display)
        .ok()
        .map(|_| root)
}

fn lock_value(lock: &str, key: &str) -> Option<String> {
    lock.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")).map(str::to_owned))
}

fn required_lock_value(lock: &str, key: &str) -> io::Result<String> {
    lock_value(lock, key).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{key} is missing from adapters/mupen64plus/upstream.lock"),
        )
    })
}

fn library_exists(root: &Path, stem: &str) -> bool {
    library_path(root, stem).is_some()
}

pub(crate) fn library_path(root: &Path, stem: &str) -> Option<PathBuf> {
    if cfg!(windows) {
        let stem = stem.strip_prefix("lib").unwrap_or(stem);
        let path = root.join(format!("{stem}.dll"));
        return path.is_file().then_some(path);
    }
    [".dylib", ".so", ".so.2"]
        .into_iter()
        .map(|suffix| root.join(format!("{stem}{suffix}")))
        .find(|path| path.is_file())
}

pub fn require_compatible_root(
    repo_root: &Path,
    root: &Path,
    _display: bool,
) -> io::Result<BuildMetadata> {
    if !library_exists(root, "libmupen64plus")
        || !library_exists(root, "mupen64plus-rsp-hle")
        || !library_exists(root, "mupen64plus-input-sdl")
    {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Mupen64Plus core, RSP, or input plugin is missing under {}",
                root.display()
            ),
        ));
    }
    if !library_exists(root, "mupen64plus-video-rice") {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Mupen64Plus Rice video plugin is missing under {}",
                root.display()
            ),
        ));
    }

    let metadata = read_build_metadata(root)?;
    let lock = std::fs::read_to_string(repo_root.join("adapters/mupen64plus/upstream.lock"))?;
    validate_build_metadata(&metadata, &lock)?;
    Ok(metadata)
}

pub(crate) fn read_build_metadata(root: &Path) -> io::Result<BuildMetadata> {
    let metadata_path = root.join("emucap-mupen64plus-build.json");
    let metadata_bytes =
        crate::path_safety::read_bounded_regular_file_no_follow(&metadata_path, 256 * 1024)?;
    let metadata: BuildMetadata = serde_json::from_slice(&metadata_bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "invalid Mupen64Plus build metadata at {}: {error}",
                metadata_path.display()
            ),
        )
    })?;
    Ok(metadata)
}

pub(crate) fn validate_build_metadata(metadata: &BuildMetadata, lock: &str) -> io::Result<()> {
    let expected_api = required_lock_value(lock, "M64P_HOST_API")?
        .parse::<u32>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "M64P_HOST_API is invalid"))?;
    let matches_lock = metadata.upstream == required_lock_value(lock, "M64P_BUNDLE_URL")?
        && metadata.version == required_lock_value(lock, "M64P_VERSION")?
        && metadata.core_commit == required_lock_value(lock, "M64P_CORE_COMMIT")?
        && metadata.host_api == expected_api
        && metadata.host_api == REQUIRED_HOST_API
        && metadata.bundle_sha256 == required_lock_value(lock, "M64P_BUNDLE_SHA256")?
        && (metadata.patchset_sha256 == required_lock_value(lock, "M64P_PATCHSET_SHA256")?
            || lock_value(lock, "M64P_RICE_PATCHSET_SHA256").as_deref()
                == Some(metadata.patchset_sha256.as_str())
            || lock_value(lock, "M64P_VI_PATCHSET_SHA256").as_deref()
                == Some(metadata.patchset_sha256.as_str())
            || lock_value(lock, "M64P_RSP_TASK_PATCHSET_SHA256").as_deref()
                == Some(metadata.patchset_sha256.as_str())
            || lock_value(lock, "M64P_RENDER_FENCE_PATCHSET_SHA256").as_deref()
                == Some(metadata.patchset_sha256.as_str()))
        && metadata.test_rom_sha256 == required_lock_value(lock, "M64P_TEST_ROM_SHA256")?
        && metadata.debugger;
    if !matches_lock {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Mupen64Plus build metadata does not match upstream.lock; rebuild or install the pinned native bundle",
        ));
    }
    Ok(())
}

pub fn validate_content(content: &Path) -> io::Result<()> {
    if !content.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("N64 ROM not found: {}", content.display()),
        ));
    }
    let supported = content
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "z64" | "n64" | "v64"));
    if !supported {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "N64 content must use a .z64, .n64, or .v64 cartridge extension",
        ));
    }
    Ok(())
}

pub fn launch_spec(launch: &Launch<'_>, runtime_home: &Path) -> LaunchSpec {
    let mut spec = LaunchSpec::new(launch.binary, launch.log_path)
        .arg(launch.port.to_string())
        .arg(launch.content.to_string_lossy().into_owned())
        .arg(launch.root.to_string_lossy().into_owned())
        .arg(runtime_home.to_string_lossy().into_owned())
        .env("EMUCAP_N64_DISPLAY", if launch.display { "1" } else { "0" })
        .env(
            "EMUCAP_CONTENT",
            launch.content.to_string_lossy().into_owned(),
        );
    if let Some(name) = launch.name {
        spec = spec.env("EMUCAP_NAME", name);
    }
    if let Some(token) = launch.session_token {
        spec = spec.env("EMUCAP_SESSION_TOKEN", token);
    }
    spec.runtime_env(launch.runtime)
}

pub fn launch(launch: &Launch<'_>) -> io::Result<Launched> {
    launch_at_entry(launch, false)
}
pub fn launch_at_entry(launch: &Launch<'_>, controlled_entry: bool) -> io::Result<Launched> {
    launch_with_rsp_profile(launch, controlled_entry, false)
}

pub const HLE_RECORDING_PROFILE: &str = "mupen64plus_instruction_recording";

#[derive(Clone, Copy)]
pub enum RspProfile {
    HleRecording,
    Lle,
    Repeatable,
    ViRepeatable,
    ViJointRepeatable,
}
impl RspProfile {
    pub fn identity(self) -> crate::live::runtime::ExecutionProfileIdentity {
        use sha2::{Digest, Sha256};
        let common = "cxd4-2.6.0;pure-r4300;headless;gfx-hle=0;audio-hle=0;wait-for-cpu=0;cpu-semaphore=0;emitted-imem-dispatch";
        let repeatable = format!("{common};cold-process;rsp-power-on=zero-gpr-vr-acc-flags;rdp-undefined=zero;pi-si-interrupt-jitter=off");
        let (id, conditions) = match self {
            Self::HleRecording => (
                HLE_RECORDING_PROFILE,
                "rsp-hle;pure-r4300;headless;cold-pif-hle;pi-si-interrupt-jitter=off;private-saves=empty;mempak-seed=0".into(),
            ),
            Self::Lle => ("mupen64plus_rsp_lle", common.to_owned()),
            Self::Repeatable => ("mupen64plus_rsp_lle_repeatable", repeatable),
            Self::ViJointRepeatable => (
                "mupen64plus_rsp_lle_vi_joint_repeatable",
                format!(
                    "{repeatable};trace-boundary=vertical-interrupt;joint-blocks-and-task-spans"
                ),
            ),
            Self::ViRepeatable => (
                "mupen64plus_rsp_lle_vi_repeatable",
                format!("{repeatable};trace-boundary=vertical-interrupt"),
            ),
        };
        crate::live::runtime::ExecutionProfileIdentity {
            id: id.into(),
            conditions_sha256: hex::encode(Sha256::digest(conditions.as_bytes())),
        }
    }
}

pub fn rsp_lle_profile() -> crate::live::runtime::ExecutionProfileIdentity {
    RspProfile::Lle.identity()
}

pub fn launch_with_rsp_profile(
    launch: &Launch<'_>,
    controlled_entry: bool,
    rsp_lle: bool,
) -> io::Result<Launched> {
    launch_with_rsp_mode(launch, controlled_entry, rsp_lle.then_some(RspProfile::Lle))
}

pub(crate) const MEMPAK_PATCHSET: &str =
    "f16ffeab3f8af554ec084f0e2ec6ad112a0e2fa08878cabb558b6e0561ea90bb";

pub(crate) const RICE_PATCHSET: &str =
    "f3431fe1806262f05f90011d37396779b8ba34e21167f6012f2431a38dfde18d";

pub fn launch_with_rsp_mode(
    launch: &Launch<'_>,
    controlled_entry: bool,
    rsp: Option<RspProfile>,
) -> io::Result<Launched> {
    let hle_recording = matches!(rsp, Some(RspProfile::HleRecording));
    if hle_recording && (launch.display || !controlled_entry) {
        return Err(io::Error::other(
            "N64 instruction recording needs a hidden controlled launch",
        ));
    }
    let lle = rsp.is_some() && !hle_recording;
    if lle && (launch.display || !launch.root.join("rsp-cxd4/emucap-rsp-cxd4.json").is_file()) {
        return Err(io::Error::other("RSP LLE needs a hidden launch and the optional pinned cxd4 plugin; run adapters/mupen64plus/rsp-cxd4/build.sh"));
    }
    if controlled_entry && launch.display {
        return Err(io::Error::other("controlled N64 launch is headless"));
    }
    validate_content(launch.content)?;
    let native = require_compatible_root(launch.repo_root, launch.root, launch.display)?;
    if hle_recording && native.patchset_sha256 != MEMPAK_PATCHSET {
        return Err(io::Error::other(
            "N64 instruction recording needs fixed Controller Pak initialization. Rebuild adapters/mupen64plus/build.sh",
        ));
    }
    if cfg!(windows)
        && lle
        && !matches!(
            native.patchset_sha256.as_str(),
            RICE_PATCHSET | MEMPAK_PATCHSET
        )
    {
        return Err(io::Error::other(
            "Windows RSP LLE needs the Rice empty-row fix. Rebuild adapters/mupen64plus/build.sh",
        ));
    }
    let runtime_home = super::emu_generation_dir("mupen64plus", launch.port, launch.runtime)?;
    let spec = launch_spec(launch, &runtime_home)
        .env(
            "EMUCAP_N64_TRACE_VI",
            match rsp {
                Some(RspProfile::ViRepeatable) => "1",
                Some(RspProfile::ViJointRepeatable) => "joint",
                _ => "0",
            },
        )
        .env(
            "EMUCAP_N64_RSP_LLE",
            match rsp {
                Some(
                    RspProfile::Repeatable
                    | RspProfile::ViRepeatable
                    | RspProfile::ViJointRepeatable,
                ) => "repeatable",
                Some(RspProfile::Lle) => "1",
                Some(RspProfile::HleRecording) => "fixed-hle",
                None => "0",
            },
        )
        .env(
            "EMUCAP_N64_CONTROLLED_ENTRY",
            if controlled_entry { "1" } else { "0" },
        );
    let pid = spawn_detached(&spec)?;
    if launch.display {
        super::spawn_display_caffeinate(pid);
    }
    Ok(Launched { pid, runtime_home })
}

#[cfg(test)]
#[path = "mupen64plus_tests.rs"]
mod tests;
