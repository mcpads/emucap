//! Isolated launcher for the pinned openMSX XML-control adapter.
//!
//! A separate Rust bridge owns openMSX's XML stdio channel. The launcher
//! accepts only the pinned build with the small joystick-ownership extension
//! recorded in its sidecar.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[path = "openmsx/profile.rs"]
mod profile;
#[path = "openmsx/session.rs"]
mod session;

pub use profile::{MediaKind, OpenMsxProfile};
pub(crate) use session::{firmware_digest, firmware_requirements};
#[cfg(test)]
use session::{
    prepare_media, resolve_firmware_inventory, validate_firmware_root, FirmwareRequirement,
};
pub use session::{
    prepare_session, validate_content_for_profile, PreparedMedia, PreparedSession,
    PreparedSessionPaths, StagedFirmware,
};

use super::{
    emu_home_base, find_on_path, is_runnable_file, process_alive, spawn_detached,
    terminate_detached, LaunchSpec, RuntimeEnv,
};

pub const REQUIRED_HOST_API: u32 = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildMetadata {
    pub upstream: String,
    pub version: String,
    pub host_api: u32,
    pub archive_sha256: String,
    // 21.0 needed a separate backport. 22.0 includes it in the archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdl2_compat_patch_sha256: Option<String>,
    pub emucap_patch_sha256: String,
    pub frame_probe_patch_sha256: String,
    pub raster_patch_sha256: String,
    pub disk_state_patch_sha256: String,
    pub realtime_patch_sha256: String,
    pub pkg_config_patch_sha256: String,
    pub msys2_patch_sha256: String,
    pub link_response_patch_sha256: String,
    pub cpu_clock_patch_sha256: String,
    pub dispatch_patch_sha256: String,
    #[serde(default)]
    pub fetch_slots_patch_sha256: Option<String>,
    pub rom_fetch_patch_sha256: Option<String>,
    pub reset_trace_patch_sha256: Option<String>,
    pub saved_trace_patch_sha256: Option<String>,
    pub psg_trace_patch_sha256: Option<String>,
    pub program_patch_sha256: Option<String>,
    pub binary_sha256: String,
    pub console_patch_sha256: String,
    pub native_patch: bool,
}

impl BuildMetadata {
    // Keep the build script's patch order. The binary digest identifies the linked executable.
    fn patches(&self) -> impl Iterator<Item = (&str, &str)> {
        let backport = self
            .sdl2_compat_patch_sha256
            .as_deref()
            .map(|sha| ("OPENMSX_SDL2_COMPAT_PATCH_SHA256", sha));
        let required = [
            ("OPENMSX_EMUCAP_PATCH_SHA256", &self.emucap_patch_sha256),
            (
                "OPENMSX_FRAME_PROBE_PATCH_SHA256",
                &self.frame_probe_patch_sha256,
            ),
            ("OPENMSX_RASTER_PATCH_SHA256", &self.raster_patch_sha256),
            (
                "OPENMSX_DISK_STATE_PATCH_SHA256",
                &self.disk_state_patch_sha256,
            ),
            ("OPENMSX_REALTIME_PATCH_SHA256", &self.realtime_patch_sha256),
            (
                "OPENMSX_PKG_CONFIG_PATCH_SHA256",
                &self.pkg_config_patch_sha256,
            ),
            ("OPENMSX_MSYS2_PATCH_SHA256", &self.msys2_patch_sha256),
            (
                "OPENMSX_LINK_RESPONSE_PATCH_SHA256",
                &self.link_response_patch_sha256,
            ),
            ("OPENMSX_CONSOLE_PATCH_SHA256", &self.console_patch_sha256),
            (
                "OPENMSX_CPU_CLOCK_PATCH_SHA256",
                &self.cpu_clock_patch_sha256,
            ),
            ("OPENMSX_DISPATCH_PATCH_SHA256", &self.dispatch_patch_sha256),
        ]
        .into_iter()
        .map(|(key, digest)| (key, digest.as_str()));
        backport
            .into_iter()
            .chain(required)
            .chain(
                self.fetch_slots_patch_sha256
                    .as_deref()
                    .map(|digest| ("OPENMSX_FETCH_SLOTS_PATCH_SHA256", digest)),
            )
            .chain(
                self.rom_fetch_patch_sha256
                    .as_deref()
                    .map(|digest| ("OPENMSX_ROM_FETCH_PATCH_SHA256", digest)),
            )
            .chain(
                self.reset_trace_patch_sha256
                    .as_deref()
                    .map(|digest| ("OPENMSX_RESET_TRACE_PATCH_SHA256", digest)),
            )
            .chain(
                self.saved_trace_patch_sha256
                    .as_deref()
                    .map(|digest| ("OPENMSX_SAVED_TRACE_PATCH_SHA256", digest)),
            )
            .chain(
                self.psg_trace_patch_sha256
                    .as_deref()
                    .map(|digest| ("OPENMSX_PSG_TRACE_PATCH_SHA256", digest)),
            )
            .chain(
                self.program_patch_sha256
                    .as_deref()
                    .map(|digest| ("OPENMSX_PROGRAM_PATCH_SHA256", digest)),
            )
    }

    fn recording_host_identity(&self) -> serde_json::Value {
        let mut patchset = Sha256::new();
        patchset.update(b"emucap-openmsx-patch-digests-v1\0");
        for (_, digest) in self.patches() {
            patchset.update(digest.as_bytes());
        }
        serde_json::json!({
            "upstream":self.upstream,
            "commit":format!("{}@sha256:{}", self.version, self.archive_sha256),
            "patchset_sha256":hex::encode(patchset.finalize()),
            "binary_sha256":self.binary_sha256,
            "host_api":self.host_api,
            "reset_trace":self.reset_trace_patch_sha256.is_some(),
            "saved_trace":self.saved_trace_patch_sha256.is_some(),
            "program_trace":self.program_patch_sha256.is_some(),
            "psg_trace":self.psg_trace_patch_sha256.is_some(),
            "rom_fetch":self.rom_fetch_patch_sha256.is_some(),
            "fetch_slots":self.fetch_slots_patch_sha256.is_some(),
        })
    }
}

pub struct Launch<'a> {
    pub binary: &'a Path,
    pub bridge: &'a Path,
    pub repo_root: &'a Path,
    pub system: &'a str,
    pub content: &'a Path,
    pub log_path: &'a Path,
    pub port: u16,
    pub name: Option<&'a str>,
    pub session_token: Option<&'a str>,
    pub runtime: Option<RuntimeEnv<'a>>,
    pub display: bool,
    pub sound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    pub openmsx_pid: u32,
    pub bridge_pid: u32,
    pub runtime_home: PathBuf,
}

fn bridge_binary_name() -> &'static str {
    if cfg!(windows) {
        "emucap-openmsx-bridge.exe"
    } else {
        "emucap-openmsx-bridge"
    }
}

fn lock_value(lock: &str, key: &str) -> Option<String> {
    lock.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")).map(str::to_owned))
}

fn required_lock_value(lock: &str, key: &str) -> io::Result<String> {
    lock_value(lock, key).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{key} is missing from adapters/openmsx/upstream.lock"),
        )
    })
}

fn collect_openmsx_binaries(root: &Path, output: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_openmsx_binaries(&path, output);
            continue;
        }
        let name_matches = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                if cfg!(windows) {
                    name.eq_ignore_ascii_case("openmsx.exe")
                } else {
                    name == "openmsx"
                }
            });
        let has_sidecar =
            super::native_build_metadata_path(&path, "emucap-openmsx-build.json").is_file();
        if name_matches && has_sidecar && is_runnable_file(&path) {
            output.push(path);
        }
    }
}

/// Resolve only the pinned repo build (or an explicit override). Arbitrary host
/// installations are not accepted because their XML/screenshot behavior is not
/// covered by this adapter's runtime proof.
pub fn resolve_binary(repo_root: &Path) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("EMUCAP_OPENMSX_BIN") {
        let path = PathBuf::from(explicit);
        return is_runnable_file(&path).then_some(path);
    }
    let lock = std::fs::read_to_string(repo_root.join("adapters/openmsx/upstream.lock")).ok()?;
    let version = lock_value(&lock, "OPENMSX_VERSION")?;
    let derived = repo_root.join(format!("adapters/openmsx/work/openmsx-{version}/derived"));
    let mut candidates = Vec::new();
    collect_openmsx_binaries(&derived, &mut candidates);
    candidates.sort();
    candidates.into_iter().next()
}

pub fn resolve_bridge(repo_root: &Path) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("EMUCAP_OPENMSX_BRIDGE_BIN") {
        let path = PathBuf::from(explicit);
        return is_runnable_file(&path).then_some(path);
    }
    let name = bridge_binary_name();
    let mut candidates = Vec::new();
    if let Ok(executable) = std::env::current_exe() {
        if let Some(directory) = executable.parent() {
            candidates.push(directory.join(name));
        }
    }
    candidates.push(repo_root.join("target/release").join(name));
    candidates.push(repo_root.join("target/debug").join(name));
    if let Some(on_path) = find_on_path(name) {
        candidates.push(on_path);
    }
    candidates.into_iter().find(|path| is_runnable_file(path))
}

pub fn require_compatible_build(repo_root: &Path, binary: &Path) -> io::Result<BuildMetadata> {
    if !is_runnable_file(binary) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("openMSX executable is not runnable: {}", binary.display()),
        ));
    }
    let metadata_path = super::native_build_metadata_path(binary, "emucap-openmsx-build.json");
    let metadata_bytes =
        crate::path_safety::read_bounded_regular_file_no_follow(&metadata_path, 256 * 1024)?;
    let metadata: BuildMetadata = serde_json::from_slice(&metadata_bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "invalid openMSX build metadata at {}: {error}",
                metadata_path.display()
            ),
        )
    })?;
    let lock = std::fs::read_to_string(repo_root.join("adapters/openmsx/upstream.lock"))?;
    let expected_api = required_lock_value(&lock, "OPENMSX_HOST_API")?
        .parse::<u32>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "OPENMSX_HOST_API is invalid"))?;
    let matches_lock = metadata.upstream == required_lock_value(&lock, "OPENMSX_URL")?
        && metadata.version == required_lock_value(&lock, "OPENMSX_VERSION")?
        && metadata.host_api == expected_api
        && metadata.host_api == REQUIRED_HOST_API
        && metadata.archive_sha256 == required_lock_value(&lock, "OPENMSX_SHA256")?
        && metadata.sdl2_compat_patch_sha256
            == lock_value(&lock, "OPENMSX_SDL2_COMPAT_PATCH_SHA256")
        && metadata.native_patch;
    let patches_match = metadata.patches().all(|(key, digest)| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && lock_value(&lock, key).as_deref() == Some(digest)
    });
    let mut hash = Sha256::new();
    let mut executable = std::fs::File::open(binary)?;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = executable.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    if !matches_lock || !patches_match || metadata.binary_sha256 != hex::encode(hash.finalize()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "openMSX build metadata does not match {}",
                repo_root.join("adapters/openmsx/upstream.lock").display()
            ),
        ));
    }
    Ok(metadata)
}

pub fn resolve_firmware_root(profile: OpenMsxProfile) -> io::Result<Option<PathBuf>> {
    if !profile.uses_real_firmware() {
        return Ok(None);
    }
    let root = std::env::var_os("EMUCAP_OPENMSX_FIRMWARE")
        .map(|path| Ok(PathBuf::from(path)))
        .unwrap_or_else(|| emu_home_base().map(|base| base.join("firmware/openmsx")))?;
    session::validate_firmware_root(&root)?;
    Ok(Some(root))
}

fn system_data(repo_root: &Path, binary: &Path) -> Option<PathBuf> {
    let bin = binary.parent().filter(|p| p.ends_with("bin"))?;
    let prefix = bin.parent()?;
    let complete = |share: &Path| share.join("machines").is_dir() && share.join("scripts").is_dir();
    let adjacent = prefix.join("share");
    if complete(&adjacent) {
        return Some(adjacent);
    }

    // On Linux, the in-tree executable and its build metadata stay under
    // derived/<platform>/bin. make install puts the data under install/share.
    let derived = prefix.parent().filter(|p| p.ends_with("derived"))?;
    let source = derived.parent()?;
    if source.parent()? != repo_root.join("adapters/openmsx/work") {
        return None;
    }
    let installed = source.join("install/share");
    complete(&installed).then_some(installed)
}

pub fn launch_spec(
    launch: &Launch<'_>,
    session_manifest: &Path,
    runtime_home: &Path,
    pid_file: &Path,
) -> LaunchSpec {
    let mut spec = LaunchSpec::new(launch.bridge, launch.log_path)
        .arg(launch.port.to_string())
        .arg(launch.binary.to_string_lossy().into_owned())
        .arg(session_manifest.to_string_lossy().into_owned())
        .arg(runtime_home.to_string_lossy().into_owned())
        .arg(if launch.display { "1" } else { "0" })
        .arg(pid_file.to_string_lossy().into_owned())
        .arg(if launch.sound { "1" } else { "0" })
        .env(
            "EMUCAP_CONTENT",
            launch.content.to_string_lossy().into_owned(),
        )
        .env("EMUCAP_SYSTEM", launch.system);
    if let Some(share) = system_data(launch.repo_root, launch.binary) {
        spec = spec.env("OPENMSX_SYSTEM_DATA", share.to_string_lossy().into_owned());
    }
    if let Some(name) = launch.name {
        spec = spec.env("EMUCAP_NAME", name);
    }
    if let Some(token) = launch.session_token {
        spec = spec.env("EMUCAP_SESSION_TOKEN", token);
    }
    spec.runtime_env(launch.runtime)
}

fn wait_for_child_pid(bridge_pid: u32, pid_file: &Path, timeout: Duration) -> io::Result<u32> {
    let deadline = Instant::now() + timeout;
    loop {
        if !process_alive(bridge_pid) {
            return Err(io::Error::other(
                "openMSX bridge exited before publishing the emulator PID",
            ));
        }
        match std::fs::read_to_string(pid_file) {
            Ok(raw) => {
                let pid = raw.trim().parse::<u32>().ok().filter(|pid| *pid != 0);
                if let Some(pid) = pid {
                    if process_alive(pid) {
                        return Ok(pid);
                    }
                    return Err(io::Error::other(
                        "openMSX exited before launch ownership was captured",
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "openMSX bridge did not publish the emulator PID within 10 seconds",
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn launch(launch: &Launch<'_>) -> io::Result<Launched> {
    let profile = OpenMsxProfile::for_system(launch.system).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported openMSX system profile: {}", launch.system),
        )
    })?;
    validate_content_for_profile(profile, launch.content)?;
    let build = require_compatible_build(launch.repo_root, launch.binary)?;
    let runtime_home = super::emu_generation_dir("openmsx", launch.port, launch.runtime)?;
    let generation_key = launch
        .runtime
        .map(|runtime| runtime.launch_id.to_owned())
        .unwrap_or_else(|| {
            format!(
                "standalone-{}-{}-{:?}",
                launch.port,
                std::process::id(),
                std::time::SystemTime::now()
            )
        });
    let firmware_root = resolve_firmware_root(profile)?;
    let prepared = prepare_session(
        profile,
        launch.content,
        &runtime_home,
        &generation_key,
        firmware_root.as_deref(),
    )?;
    let pid_file = runtime_home.join("emulator.pid");
    if pid_file.exists() {
        std::fs::remove_file(&pid_file)?;
    }
    if launch.display {
        super::wake_display_before_gui_launch();
    }
    let spec = launch_spec(launch, &prepared.manifest, &runtime_home, &pid_file).env(
        "EMUCAP_OPENMSX_HOST_BUILD",
        build.recording_host_identity().to_string(),
    );
    let bridge_pid = match spawn_detached(&spec) {
        Ok(pid) => pid,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&prepared.root);
            return Err(error);
        }
    };
    let openmsx_pid = match wait_for_child_pid(bridge_pid, &pid_file, Duration::from_secs(10)) {
        Ok(pid) => pid,
        Err(error) => {
            let _ = terminate_detached(bridge_pid);
            let _ = std::fs::remove_dir_all(&prepared.root);
            return Err(error);
        }
    };
    if launch.display {
        super::spawn_display_caffeinate(openmsx_pid);
    }
    Ok(Launched {
        openmsx_pid,
        bridge_pid,
        runtime_home,
    })
}

#[cfg(test)]
#[path = "openmsx_tests.rs"]
mod tests;
