//! Mesen2 portable launch preparation, cross-platform.
//!
//! The emucap Lua's socket needs Mesen's script I/O + network access enabled, a script timeout large
//! enough for one big read (dump_memory reads a whole region in a single call), and SingleInstance off
//! so starting an emucap instance doesn't take over the user's other open ROM, and a controller
//! connected on the game port (emu.setInput reaches no device otherwise). A minimal settings.json
//! keeps every launch in the copied portable home instead of loading the user's config or native
//! libraries, and asks Mesen to initialize its built-in native input mappings in memory. Required
//! values are also passed as CLI overrides with `--donotSaveSettings`; neither path modifies the
//! user's file.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

mod battery;
mod components;
pub use components::RuntimeComponents;

pub const REQUIRED_HOST_API: u32 = 5;
pub const REPEATABLE_PROFILE_ID: &str = "mesen_snes_repeatable";
pub const REPEATABLE_CONDITIONS_SHA256: &str =
    "b9f4760915a13576fe4fa5c55a75dffd0e79987ac6259cea1bff5a1701826d6b";
pub const SMS_REPEATABLE_PROFILE_ID: &str = "mesen_sms_repeatable";
pub const SMS_REPEATABLE_CONDITIONS_SHA256: &str =
    "90e49cad69125fbf997f6e85fd1ae66c07a29bf1b1d4a3eda97a64b33fd137a1";
pub const NES_REPEATABLE_PROFILE_ID: &str = "mesen_nes_repeatable";
pub const NES_REPEATABLE_CONDITIONS_SHA256: &str =
    "afbba019f35ae4fc17ffd97a9bd38aa84880ce4f405583b4a08dfa6f8ed29e6d";
pub const GB_REPEATABLE_PROFILE_ID: &str = "mesen_gb_repeatable";
pub const GB_REPEATABLE_CONDITIONS_SHA256: &str =
    "3d53035563013949e349bf94ba0895afaa155130aa9c163aa1b111995bf37d1a";
pub(crate) const REPEATABLE_SEED: &str = "1162696003";
const REPEATABLE_UNIX_TIME: &str = "788918400";
const PORTABLE_DATA_DIRS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/adapters/mesen2/portable-data-dirs.txt"
));
const REPEATABLE_PERSISTENCE_DIRS: [&str; 5] =
    ["Cheats", "Debugger", "GameConfig", "Satellaview", "Saves"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildMetadata {
    pub upstream: String,
    pub tag: String,
    pub commit: String,
    pub host_api: u32,
    pub patchset_sha256: String,
    pub binary_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_components: Option<RuntimeComponents>,
}

fn patch_required(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("mesen-patch-required: {}", message.into()),
    )
}

pub fn build_metadata_path(binary: &Path) -> PathBuf {
    binary
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("emucap-mesen-build.json")
}

pub fn read_build_metadata(binary: &Path) -> std::io::Result<BuildMetadata> {
    let path = build_metadata_path(binary);
    let raw = crate::path_safety::read_bounded_utf8_regular_file_no_follow(&path, 256 * 1024)
        .map_err(|e| {
        patch_required(format!(
            "compatible build metadata is missing at {} ({e}); run adapters/mesen2/build.sh or build.ps1",
            path.display()
        ))
    })?;
    let metadata: BuildMetadata = serde_json::from_str(&raw).map_err(|e| {
        patch_required(format!("invalid build metadata at {}: {e}", path.display()))
    })?;
    if metadata.host_api != REQUIRED_HOST_API {
        return Err(patch_required(format!(
            "host API {} is incompatible; expected {}",
            metadata.host_api, REQUIRED_HOST_API
        )));
    }
    if metadata.commit.len() != 40 || !metadata.commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(patch_required(
            "metadata commit is not a full git object id",
        ));
    }
    if metadata.patchset_sha256.len() != 64
        || !metadata
            .patchset_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err(patch_required("metadata patchset_sha256 is invalid"));
    }
    if metadata.binary_sha256.len() != 64
        || !metadata
            .binary_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err(patch_required("metadata binary_sha256 is invalid"));
    }
    let mut binary_file = std::fs::File::open(binary)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = binary_file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let actual_binary_sha256 = hex::encode(hasher.finalize());
    if !metadata
        .binary_sha256
        .eq_ignore_ascii_case(&actual_binary_sha256)
    {
        return Err(patch_required(format!(
            "metadata binary_sha256 does not match {}",
            binary.display()
        )));
    }
    if let Some(inventory) = &metadata.runtime_components {
        inventory.verify(binary, false)?;
    }
    Ok(metadata)
}

fn lock_value(lock: &str, key: &str) -> Option<String> {
    lock.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")).map(str::to_owned))
}

/// Validate the sidecar against the repository's pinned source lock. The sidecar is a fast
/// preflight; the Lua hello feature remains the authoritative runtime check after launch.
pub fn require_compatible_build(root: &Path, binary: &Path) -> std::io::Result<BuildMetadata> {
    let metadata = read_build_metadata(binary)?;
    let lock_path = root.join("adapters/mesen2/upstream.lock");
    let lock = std::fs::read_to_string(&lock_path)?;
    let expected_repo = lock_value(&lock, "MESEN_REPO")
        .ok_or_else(|| patch_required("MESEN_REPO missing from upstream.lock"))?;
    let expected_tag = lock_value(&lock, "MESEN_TAG")
        .ok_or_else(|| patch_required("MESEN_TAG missing from upstream.lock"))?;
    let expected_commit = lock_value(&lock, "MESEN_COMMIT")
        .ok_or_else(|| patch_required("MESEN_COMMIT missing from upstream.lock"))?;
    let expected_api = lock_value(&lock, "MESEN_HOST_API")
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| patch_required("MESEN_HOST_API invalid in upstream.lock"))?;
    let expected_patchset = lock_value(&lock, "MESEN_PATCHSET_SHA256")
        .ok_or_else(|| patch_required("MESEN_PATCHSET_SHA256 missing from upstream.lock"))?;
    if metadata.upstream != expected_repo
        || metadata.tag != expected_tag
        || metadata.commit != expected_commit
        || metadata.host_api != expected_api
        || metadata.patchset_sha256 != expected_patchset
    {
        return Err(patch_required(format!(
            "build sidecar does not match {}",
            lock_path.display()
        )));
    }
    Ok(metadata)
}

pub fn local_build_candidates(root: &Path) -> Vec<PathBuf> {
    let source = root.join("adapters/mesen2/work/mesen/bin");
    #[cfg(target_os = "macos")]
    let rid = if cfg!(target_arch = "aarch64") {
        "osx-arm64"
    } else {
        "osx-x64"
    };
    #[cfg(target_os = "linux")]
    let rid = if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux-x64"
    };
    #[cfg(target_os = "macos")]
    {
        let publish = source.join(rid).join("Release").join(rid).join("publish");
        vec![
            publish.join("Mesen.app/Contents/MacOS/Mesen"),
            publish.join("Mesen"),
            source.join(rid).join("Release/Mesen"),
        ]
    }
    #[cfg(target_os = "linux")]
    {
        vec![
            source
                .join(rid)
                .join("Release")
                .join(rid)
                .join("publish/Mesen"),
            source.join(rid).join("Release/Mesen"),
        ]
    }
    #[cfg(windows)]
    {
        vec![source.join("win-x64").join("Release/Mesen.exe")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = source;
        Vec::new()
    }
}

/// Resolve the Mesen executable: explicit override, repository build, OS install, then PATH.
/// Compatibility is checked separately so an incompatible binary can be reported as patch-required rather
/// than being confused with a missing executable.
pub fn resolve_binary(root: &Path) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("MESEN_BIN") {
        let p = PathBuf::from(explicit);
        if super::is_runnable_file(&p) {
            return Some(p);
        }
        if let Some(binary) = app_bundle_executable(&p) {
            if super::is_runnable_file(&binary) {
                return Some(binary);
            }
        }
    }
    if let Some(local) = super::first_existing_file(local_build_candidates(root)) {
        return Some(local);
    }
    if let Some(default) = super::first_existing_file(default_install_candidates()) {
        return Some(default);
    }
    let exe = if cfg!(windows) { "Mesen.exe" } else { "Mesen" };
    super::find_on_path(exe)
}

fn app_bundle_executable(path: &Path) -> Option<PathBuf> {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        .then(|| path.join("Contents/MacOS/Mesen"))
}

pub fn default_install_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from(
            "/Applications/Mesen.app/Contents/MacOS/Mesen",
        )]
    }
    #[cfg(windows)]
    {
        let mut candidates = Vec::new();
        for key in [
            "LOCALAPPDATA",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "USERPROFILE",
        ] {
            if let Some(base) = std::env::var_os(key).map(PathBuf::from) {
                candidates.push(base.join("Programs/Mesen/Mesen.exe"));
                candidates.push(base.join("Mesen/Mesen.exe"));
            }
        }
        candidates
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPortable {
    pub binary: PathBuf,
    pub settings: PathBuf,
    pub home: PathBuf,
}

fn app_bundle_root(binary: &Path) -> Option<(&Path, PathBuf)> {
    for ancestor in binary.ancestors() {
        if ancestor
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            let rel = binary.strip_prefix(ancestor).ok()?.to_path_buf();
            return Some((ancestor, rel));
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn stage_app_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    use rustix::fs::{fclonefileat, CloneFlags, CWD};
    use rustix::io::Errno;

    // Each disposable app contains hundreds of files. Clone regular files into
    // the private staging tree so settings and executable writes remain isolated.
    // Across volumes and on filesystems without cloning, keep the portable copy.
    let file = crate::path_safety::open_regular_file_no_follow(source)?;
    match fclonefileat(&file, CWD, destination, CloneFlags::NOOWNERCOPY) {
        Ok(()) => Ok(()),
        Err(Errno::XDEV | Errno::NOTSUP | Errno::OPNOTSUPP | Errno::NOSYS | Errno::INVAL) => {
            super::copy_file_replace(source, destination)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "macos")]
fn isolate_app_bundle_identity(app_root: &Path, port: u16) -> std::io::Result<()> {
    let info_plist = app_root.join("Contents/Info.plist");
    if super::has_symlink_component_under(app_root, &info_plist) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "portable Mesen Info.plist contains a symlink, refusing to modify it: {}",
                info_plist.display()
            ),
        ));
    }
    if !info_plist.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "portable Mesen app is missing Contents/Info.plist: {}",
                app_root.display()
            ),
        ));
    }

    // LaunchServices and macOS saved-state storage key off this identifier. Bind the private
    // namespace to the copied app path so same-port launch generations cannot inherit it.
    let mut hasher = Sha256::new();
    hasher.update(app_root.as_os_str().as_encoded_bytes());
    let digest = hex::encode(hasher.finalize());
    let identifier = format!("ca.mesen.emucap.p{port}.g{}", &digest[..16]);
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-replace", "CFBundleIdentifier", "-string", &identifier])
        .arg(&info_plist)
        .output()
        .map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!(
                    "failed to run plutil for portable Mesen identity at {}: {e}",
                    info_plist.display()
                ),
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(std::io::Error::other(format!(
            "failed to set portable Mesen bundle identifier at {}: {}",
            info_plist.display(),
            stderr.trim()
        )));
    }
    Ok(())
}

/// Copy Mesen into an emucap-owned portable directory and locate its optional settings path. The
/// source binary/app is read-only input; system-specific launch preparation decides whether a
/// settings file is needed.
pub fn prepare_portable_binary(
    source_binary: &Path,
    port: u16,
) -> std::io::Result<PreparedPortable> {
    let home = super::emu_generation_dir("mesen2", port, None)?;
    prepare_portable_binary_in_home(source_binary, port, home, true)
}

fn portable_data_paths(data_root: &Path) -> Vec<PathBuf> {
    PORTABLE_DATA_DIRS
        .lines()
        .filter(|name| !name.is_empty())
        .map(|name| data_root.join(name))
        .collect()
}

fn prepare_portable_binary_in_home(
    source_binary: &Path,
    port: u16,
    home: PathBuf,
    preserve_data: bool,
) -> std::io::Result<PreparedPortable> {
    #[cfg(not(target_os = "macos"))]
    let _ = port;

    std::fs::create_dir_all(&home)?;

    let (binary, settings) = if source_binary.starts_with(&home) {
        if super::has_symlink_component_under(&home, source_binary) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "portable Mesen binary path contains a symlink, refusing to launch: {}",
                    source_binary.display()
                ),
            ));
        }
        let settings = source_binary
            .parent()
            .unwrap_or(&home)
            .join("settings.json");
        (source_binary.to_path_buf(), settings)
    } else if let Some((app_root, rel)) = app_bundle_root(source_binary) {
        let app_name = app_root.file_name().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid Mesen app path: {}", app_root.display()),
            )
        })?;
        let dst_root = home.join(app_name);
        let data_root = rel.parent().unwrap_or_else(|| Path::new(""));
        if preserve_data {
            super::copy_dir_replace_preserving_dirs(
                app_root,
                &dst_root,
                &portable_data_paths(data_root),
            )?;
        } else {
            #[cfg(target_os = "macos")]
            super::stage_runtime_directory(app_root, &dst_root, &[], stage_app_file)?;
            #[cfg(not(target_os = "macos"))]
            super::copy_dir_replace(app_root, &dst_root)?;
        }
        let binary = dst_root.join(rel);
        let settings = binary.parent().unwrap_or(&dst_root).join("settings.json");
        (binary, settings)
    } else if build_metadata_path(source_binary).is_file() {
        let exe_name = source_binary.file_name().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid Mesen binary path: {}", source_binary.display()),
            )
        })?;
        let source_dir = source_binary.parent().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "invalid Mesen publish directory: {}",
                    source_binary.display()
                ),
            )
        })?;
        let dst_dir = home.join("portable");
        if dst_dir.starts_with(source_dir) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "portable Mesen destination must not be inside its source publish directory: {}",
                    dst_dir.display()
                ),
            ));
        }
        if preserve_data {
            super::copy_dir_replace_preserving_dirs(
                source_dir,
                &dst_dir,
                &portable_data_paths(Path::new("")),
            )?;
        } else {
            super::copy_dir_replace(source_dir, &dst_dir)?;
        }
        let binary = dst_dir.join(exe_name);
        #[cfg(unix)]
        super::packaged_libraries::stage("mesen2", source_binary, &binary, &home)?;
        let settings = dst_dir.join("settings.json");
        (binary, settings)
    } else {
        let exe_name = source_binary.file_name().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid Mesen binary path: {}", source_binary.display()),
            )
        })?;
        let dst_dir = home.join("portable");
        let binary = dst_dir.join(exe_name);
        super::copy_file_replace(source_binary, &binary)?;
        let settings = dst_dir.join("settings.json");
        (binary, settings)
    };

    #[cfg(target_os = "macos")]
    if let Some((app_root, _)) = app_bundle_root(&binary) {
        isolate_app_bundle_identity(app_root, port)?;
    }

    // launch() installs the generation-owned portable marker after validating this
    // copied runtime, replacing any settings file bundled with the build.
    Ok(PreparedPortable {
        binary,
        settings,
        home,
    })
}

/// Everything the launcher needs to bring up Mesen for emucap. `binary`/`lua` are resolved paths;
/// `content` is the ROM; `port` is the MCP's listening_port.
#[derive(Clone, Copy)]
pub struct Launch<'a> {
    pub binary: &'a Path,
    pub content: &'a str,
    pub lua: &'a Path,
    pub log_path: &'a Path,
    pub port: u16,
    pub name: Option<&'a str>,
    pub build: Option<&'a str>,
    pub session_token: Option<&'a str>,
    pub runtime: Option<super::RuntimeEnv<'a>>,
    pub start_frozen: bool,
    pub repeatable: bool,
    /// Host audio output. Off by default so an agent launch is silent and the audio device cannot
    /// act as a second pacing governor.
    pub sound: bool,
    /// Declared cartridge battery bytes, placed before the first load.
    pub battery: Option<&'a [u8]>,
}

/// Use the same adapter entry for the managed launch identity and the child environment.
pub fn repeatable_profile(lua: &Path) -> Option<(&'static str, &'static str)> {
    match lua.file_name()?.to_str()? {
        "emucap-gb.lua" => Some((GB_REPEATABLE_PROFILE_ID, GB_REPEATABLE_CONDITIONS_SHA256)),
        "emucap-nes.lua" => Some((NES_REPEATABLE_PROFILE_ID, NES_REPEATABLE_CONDITIONS_SHA256)),
        "emucap-sms.lua" => Some((SMS_REPEATABLE_PROFILE_ID, SMS_REPEATABLE_CONDITIONS_SHA256)),
        "emucap-snes.lua" => Some((REPEATABLE_PROFILE_ID, REPEATABLE_CONDITIONS_SHA256)),
        _ => None,
    }
}

fn launch_spec(
    l: &Launch<'_>,
    binary: &Path,
    host_build: &BuildMetadata,
    display: bool,
) -> super::LaunchSpec {
    let opts = crate::launch::spec::SpecOpts {
        content: l.content,
        port: l.port,
        name: l.name,
        session_token: l.session_token,
        runtime: l.runtime,
        headless: !display,
    };
    let mut spec = crate::launch::spec::mesen_spec(binary, l.log_path, l.lua, &opts)
        .env("EMUCAP_MESEN_UPSTREAM_COMMIT", &host_build.commit)
        .env("EMUCAP_MESEN_PATCHSET_SHA256", &host_build.patchset_sha256)
        .env("EMUCAP_MESEN_BINARY_SHA256", &host_build.binary_sha256);
    if let Some(build) = l.build {
        spec = spec.env("EMUCAP_BUILD_HASH", build);
    }
    spec = spec.env(
        "EMUCAP_START_FROZEN",
        if l.start_frozen || l.repeatable {
            "1"
        } else {
            "0"
        },
    );
    spec = spec.env("EMUCAP_MESEN_AUDIO", if l.sound { "1" } else { "0" });
    let profile = repeatable_profile(l.lua).filter(|_| l.repeatable);
    for (key, id) in [
        ("EMUCAP_MESEN_GB_REPEATABLE", GB_REPEATABLE_PROFILE_ID),
        ("EMUCAP_MESEN_SMS_REPEATABLE", SMS_REPEATABLE_PROFILE_ID),
        ("EMUCAP_MESEN_NES_REPEATABLE", NES_REPEATABLE_PROFILE_ID),
    ] {
        spec = spec.env(
            key,
            if profile.is_some_and(|p| p.0 == id) {
                "1"
            } else {
                "0"
            },
        );
    }
    if let Some((id, digest)) = profile {
        spec = spec.env("EMUCAP_REPEATABLE_CONDITIONS_SHA256", digest);
        if id == REPEATABLE_PROFILE_ID {
            spec = spec
                .env("EMUCAP_EXECUTION_PROFILE", "repeatable")
                .env("EMUCAP_REPEATABLE_SEED", REPEATABLE_SEED)
                .env("EMUCAP_FIXED_UNIX_TIME", REPEATABLE_UNIX_TIME);
        } else {
            spec = spec.env("EMUCAP_EXECUTION_PROFILE", id);
        }
    }
    spec
}

fn prepare_launch_portable(l: &Launch<'_>) -> std::io::Result<PreparedPortable> {
    let home = super::emu_generation_dir("mesen2", l.port, l.runtime)?;
    prepare_portable_binary_in_home(l.binary, l.port, home, false)
}

/// Preserve the visible Mesen launch for existing Rust callers.
pub fn launch(l: &Launch) -> std::io::Result<u32> {
    launch_with_display(l, true)
}

/// Run the portable host in a desktop window or as a managed windowless session.
pub fn launch_with_display(l: &Launch, display: bool) -> std::io::Result<u32> {
    if !display && l.runtime.is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "headless Mesen requires a managed launch generation",
        ));
    }
    if l.repeatable && repeatable_profile(l.lua).is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "this Mesen adapter has no repeatable launch profile",
        ));
    }
    let content = admitted_content_path(l.content)?;
    let l = &Launch {
        content: &content,
        ..*l
    };
    let host_build = read_build_metadata(l.binary)?;
    let portable = prepare_launch_portable(l)?;
    ensure_portable_settings(
        &portable,
        l.repeatable,
        HostOutput {
            display,
            sound: l.sound,
        },
        l.lua.file_name().and_then(|s| s.to_str()).unwrap_or(""),
    )?;
    if l.repeatable {
        clear_repeatable_persistence(&portable)?;
    }
    if let Some(bytes) = l.battery {
        battery::place(&portable, l.content, bytes)?;
    }
    provision_gba_bios(l, &portable)?;
    let mut spec = launch_spec(l, &portable.binary, &host_build, display);
    let check = if let Some(inventory) = &host_build.runtime_components {
        if read_build_metadata(&portable.binary)? != host_build {
            return Err(patch_required(
                "staged Mesen build identity changed during copy",
            ));
        }
        Some((components::ExtractionCheck::new(&portable)?, inventory))
    } else {
        None
    };
    spec = spec.env(
        "EMUCAP_MESEN_EXTRACTION_CHECK",
        match &check {
            Some((check, _)) => check
                .path()
                .to_str()
                .ok_or_else(|| patch_required("non-UTF8 extraction check path"))?
                .to_owned(),
            None => String::new(),
        },
    );
    if display {
        crate::launch::wake_display_before_gui_launch();
    }
    let pid = crate::launch::spawn_detached(&spec)?;
    if let Some((check, inventory)) = check {
        use crate::live::runtime::{capture_process, process_state, ProcessState};
        let process = capture_process(pid);
        if let Err(err) = check.approve(pid, &portable.binary, inventory) {
            let _ = super::terminate_detached_checked(pid, || {
                process_state(&process) == ProcessState::Alive
            });
            return Err(err);
        }
    }
    if display {
        crate::launch::spawn_display_caffeinate(pid);
    }
    Ok(pid)
}

fn admitted_content_path(content: &str) -> std::io::Result<String> {
    let reject_script = |path: &Path| {
        // C# Path.GetExtension treats `.lua` itself as an extension; Rust's
        // Path::extension does not. Match the native filename suffix instead.
        if path.file_name().is_some_and(|name| {
            let bytes = name.as_encoded_bytes();
            bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".lua")
        }) {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Mesen content must be game media; Lua scripts belong to the adapter entry point",
            ))
        } else {
            Ok(())
        }
    };
    reject_script(Path::new(content))?;
    let path = std::fs::canonicalize(content)?;
    reject_script(&path)?;
    if !path.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Mesen content must be a regular file",
        ));
    }
    path.into_os_string().into_string().map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Mesen content path must be UTF-8",
        )
    })
}

const PORTABLE_SETTINGS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/adapters/mesen2/portable-settings.json"
));

fn is_gba_launch(l: &Launch) -> bool {
    l.lua.file_name().and_then(|name| name.to_str()) == Some("emucap-gba.lua")
        || Path::new(l.content)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("gba"))
}

struct HostOutput {
    display: bool,
    sound: bool,
}

/// A settings.json beside the executable is Mesen's portable-data marker. It keeps configuration and
/// native-library lookup in the generation copy, and the shared template requests Mesen's built-in
/// native input defaults. For GBA it also makes the staged Firmware directory the lookup path.
/// Settings copied from the build are replaced so build-machine state cannot affect an isolated
/// launch.
fn portable_settings_bytes(
    repeatable: bool,
    output: HostOutput,
    entry: &str,
) -> std::io::Result<Vec<u8>> {
    let mut settings: serde_json::Value = serde_json::from_str(PORTABLE_SETTINGS)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    settings["Audio"] = serde_json::json!({ "EnableAudio": output.sound });
    // A managed windowless session has no rewind hotkey. Avoid saving a
    // second, growing history alongside explicit recordings and checkpoints.
    if !output.display {
        settings["Preferences"]["EnableRewind"] = serde_json::json!(false);
    }
    if !repeatable {
        let mut bytes = serde_json::to_vec_pretty(&settings)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        bytes.push(b'\n');
        return Ok(bytes);
    }
    if entry == "emucap-gb.lua" {
        let profile: serde_json::Value = serde_json::from_str(include_str!(
            "../../adapters/mesen2/gb-repeatable-profile.json"
        ))?;
        settings["Gameboy"] = profile["settings"].clone();
    } else if entry == "emucap-nes.lua" {
        let profile: serde_json::Value = serde_json::from_str(include_str!(
            "../../adapters/mesen2/nes-repeatable-profile.json"
        ))?;
        settings["Nes"] = profile["settings"].clone();
    } else if entry == "emucap-sms.lua" {
        let profile: serde_json::Value = serde_json::from_str(include_str!(
            "../../adapters/mesen2/sms-repeatable-profile.json"
        ))?;
        settings["Sms"] = profile["settings"].clone();
    } else {
        settings["Snes"] = serde_json::json!({
            "RamPowerOnState": "Random",
            "EnableRandomPowerOnState": false,
            "BsxUseCustomTime": true,
            "BsxCustomDate": "1995-01-01T00:00:00+00:00",
            "BsxCustomTime": "00:00:00"
        });
    }
    let mut bytes = serde_json::to_vec_pretty(&settings)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn ensure_portable_settings(
    portable: &PreparedPortable,
    repeatable: bool,
    output: HostOutput,
    entry: &str,
) -> std::io::Result<()> {
    if super::has_symlink_component_under(&portable.home, &portable.settings) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "portable Mesen settings path contains a symlink, refusing to write: {}",
                portable.settings.display()
            ),
        ));
    }
    if portable.settings.exists() && !portable.settings.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "portable Mesen settings path is not a regular file: {}",
                portable.settings.display()
            ),
        ));
    }
    let settings = portable_settings_bytes(repeatable, output, entry)?;
    crate::path_safety::atomic_write_file(&portable.settings, &settings)
}

fn clear_repeatable_persistence(portable: &PreparedPortable) -> std::io::Result<()> {
    let data = portable.settings.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "portable Mesen settings have no data directory",
        )
    })?;
    for name in REPEATABLE_PERSISTENCE_DIRS {
        let path = data.join(name);
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "repeatable Mesen persistence path is not a private directory: {}",
                    path.display()
                ),
            ));
        }
        std::fs::remove_dir_all(path)?;
    }
    Ok(())
}

/// The default GBA BIOS source when `EMUCAP_GBA_BIOS` is unset: the emucap-owned firmware directory
/// `<emucap-home>/firmware/gba_bios.bin`. This is the shared firmware dir alongside the per-emulator
/// homes (matching the docs and legacy launcher's `$EMUCAP_MESEN_BASE/firmware/gba_bios.bin`), NOT
/// under `mesen2/<port>` — a per-port location would never be found at the documented path.
fn default_gba_bios_source() -> std::io::Result<PathBuf> {
    Ok(super::emu_home_base()?.join("firmware/gba_bios.bin"))
}

/// GBA needs a real BIOS (gba_bios.bin), which Mesen looks for in its data folder's `Firmware`
/// directory; without it Mesen pops a firmware prompt that breaks the headless/agent flow, and a
/// freshly-copied portable starts with an empty Firmware. When launching the GBA entry script, stage
/// the BIOS into the portable Firmware directory first. Source order: explicit `EMUCAP_GBA_BIOS`,
/// else `default_gba_bios_source()`. When no explicit source is set and the destination BIOS is
/// already staged in the prepared portable copy, accept it rather than failing if the shared source
/// has since gone.
/// A missing *explicitly-configured* source fails fast with a clear precondition instead of hanging
/// on the prompt.
fn provision_gba_bios(l: &Launch, portable: &PreparedPortable) -> std::io::Result<()> {
    if !is_gba_launch(l) {
        return Ok(());
    }
    let firmware = portable
        .binary
        .parent()
        .ok_or_else(|| {
            std::io::Error::other("cannot locate the portable Mesen Firmware directory")
        })?
        .join("Firmware");
    let dst = firmware.join("gba_bios.bin");

    let explicit = std::env::var_os("EMUCAP_GBA_BIOS");
    // No explicit source + an already-staged BIOS: honour the staged copy so a launch does not fail
    // when the shared firmware source has been moved/removed since the first run.
    if explicit.is_none()
        && dst
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0x4000)
    {
        return Ok(());
    }
    let src = match explicit {
        Some(p) => PathBuf::from(p),
        None => default_gba_bios_source()?,
    };
    if !src.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "GBA needs a real BIOS (gba_bios.bin): set EMUCAP_GBA_BIOS to it, or place it at {}. \
                 Without it Mesen would pop a firmware prompt and break the headless launch.",
                src.display()
            ),
        ));
    }
    let size = std::fs::metadata(&src)?.len();
    if size != 0x4000 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "GBA BIOS must be exactly 16384 bytes, but {} is {size} bytes",
                src.display()
            ),
        ));
    }
    std::fs::create_dir_all(&firmware)?;
    super::copy_file_replace(&src, &dst)
}

#[cfg(test)]
#[path = "mesen_tests.rs"]
mod tests;
