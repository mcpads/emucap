//! PCSX2 launch preparation for PlayStation 2.
//!
//! The supported binary uses pinned upstream source and maintained patches under `adapters/pcsx2`.
//! The patch stack extends PINE with terminally acknowledged debugger operations and accepts an emucap-owned data root.
//! Each launch therefore uses private settings, memory cards, caches, logs, and PINE endpoint while
//! referring to the operator-supplied BIOS in place.

mod recording;

use serde::{Deserialize, Serialize};
use std::io;
use std::net::TcpListener;
#[cfg(windows)]
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{
    find_on_path, is_runnable_file, process_alive, spawn_detached, terminate_detached, LaunchSpec,
    RuntimeEnv,
};

pub const REQUIRED_HOST_API: u32 = 23;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Secondary {
    Iop,
    Vu0,
    Vu1,
}

impl Secondary {
    pub fn identity(self) -> crate::live::runtime::ExecutionProfileIdentity {
        match self {
            Self::Iop => iop_profile(),
            Self::Vu1 => {
                use sha2::{Digest, Sha256};
                crate::live::runtime::ExecutionProfileIdentity {
                    id: "pcsx2_vu1_micro".into(),
                    conditions_sha256: hex::encode(Sha256::digest(b"pcsx2-vu1-micro-v1;ee-and-vu1-interpreters;mtvu-and-instant-off;default-ee-cycle-rate;vif1-observed-mpg-words-and-actual-start;native-vsync;pair-work")),
                }
            }
            Self::Vu0 => {
                use sha2::{Digest, Sha256};
                crate::live::runtime::ExecutionProfileIdentity {
                    id: "pcsx2_vu0_micro".into(),
                    conditions_sha256: hex::encode(Sha256::digest(b"pcsx2-vu0-micro-v1;ee-and-vu0-interpreters;default-ee-cycle-rate;native-vsync-window;micro-pair-accounted-work;no-ee-cop2-macro")),
                }
            }
        }
    }
    pub(crate) fn api(self) -> u32 {
        match self {
            Self::Iop => 17,
            Self::Vu0 => 18,
            Self::Vu1 => 19,
        }
    }
    pub(crate) fn pine_base(self) -> u8 {
        match self {
            Self::Iop => 0xB1,
            Self::Vu0 => 0xB7,
            Self::Vu1 => 0xBD,
        }
    }
}
pub(crate) fn supported_api(api: u32) -> bool {
    (12..=REQUIRED_HOST_API).contains(&api)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildMetadata {
    pub binary_sha256: String,
    pub upstream: String,
    pub commit: String,
    pub patches_upstream: String,
    pub patches_commit: String,
    pub patches_tree: String,
    pub patches_archive_sha256: String,
    pub host_api: u32,
    pub patchset_sha256: String,
}

fn patch_required(message: impl Into<String>) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("pcsx2-patch-required: {}", message.into()),
    )
}

fn lock_value(lock: &str, key: &str) -> Option<String> {
    lock.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")).map(str::to_owned))
}

pub fn build_metadata_path(binary: &Path) -> PathBuf {
    super::native_build_metadata_path(binary, "emucap-pcsx2-build.json")
}

pub fn read_build_metadata(binary: &Path) -> io::Result<BuildMetadata> {
    let path = build_metadata_path(binary);
    let raw = crate::path_safety::read_bounded_utf8_regular_file_no_follow(&path, 256 * 1024)
        .map_err(|error| {
            patch_required(format!(
                "compatible build metadata is missing at {} ({error}); run adapters/pcsx2/build.sh",
                path.display()
            ))
        })?;
    let metadata: BuildMetadata = serde_json::from_str(&raw).map_err(|error| {
        patch_required(format!(
            "invalid build metadata at {}: {error}",
            path.display()
        ))
    })?;
    if !supported_api(metadata.host_api) {
        return Err(patch_required(format!(
            "host API {} is incompatible; expected {}",
            metadata.host_api, REQUIRED_HOST_API
        )));
    }
    if metadata.commit.len() != 40 || !metadata.commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(patch_required(
            "metadata commit is not a full git object id",
        ));
    }
    if metadata.patches_commit.len() != 40
        || !metadata
            .patches_commit
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(patch_required(
            "metadata patches_commit is not a full git object id",
        ));
    }
    if metadata.patches_tree.len() != 40
        || !metadata
            .patches_tree
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(patch_required(
            "metadata patches_tree is not a full git object id",
        ));
    }
    if metadata.patches_archive_sha256.len() != 64
        || !metadata
            .patches_archive_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(patch_required("metadata patches_archive_sha256 is invalid"));
    }
    if metadata.patchset_sha256.len() != 64
        || !metadata
            .patchset_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(patch_required("metadata patchset_sha256 is invalid"));
    }
    if crate::content_identity::hash_regular_file(&binary.canonicalize()?, u64::MAX)?.1
        != metadata.binary_sha256
    {
        return Err(patch_required(
            "selected executable differs from sidecar binary_sha256",
        ));
    }
    Ok(metadata)
}

pub fn require_compatible_build(root: &Path, binary: &Path) -> io::Result<BuildMetadata> {
    let metadata = read_build_metadata(binary)?;
    let lock_path = root.join("adapters/pcsx2/upstream.lock");
    let lock = std::fs::read_to_string(&lock_path)?;
    let expected_repo = lock_value(&lock, "PCSX2_REPO")
        .ok_or_else(|| patch_required("PCSX2_REPO missing from upstream.lock"))?;
    let expected_commit = lock_value(&lock, "PCSX2_COMMIT")
        .ok_or_else(|| patch_required("PCSX2_COMMIT missing from upstream.lock"))?;
    let expected_patches_repo = lock_value(&lock, "PCSX2_PATCHES_REPO")
        .ok_or_else(|| patch_required("PCSX2_PATCHES_REPO missing from upstream.lock"))?;
    let expected_patches_commit = lock_value(&lock, "PCSX2_PATCHES_COMMIT")
        .ok_or_else(|| patch_required("PCSX2_PATCHES_COMMIT missing from upstream.lock"))?;
    let expected_patches_tree = lock_value(&lock, "PCSX2_PATCHES_TREE")
        .ok_or_else(|| patch_required("PCSX2_PATCHES_TREE missing from upstream.lock"))?;
    let expected_patches_archive = lock_value(&lock, "PCSX2_PATCHES_ARCHIVE_SHA256")
        .ok_or_else(|| patch_required("PCSX2_PATCHES_ARCHIVE_SHA256 missing from upstream.lock"))?;
    let expected_api = lock_value(&lock, "PCSX2_HOST_API")
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| patch_required("PCSX2_HOST_API invalid in upstream.lock"))?;
    let expected_patchset = lock_value(&lock, "PCSX2_PATCHSET_SHA256")
        .ok_or_else(|| patch_required("PCSX2_PATCHSET_SHA256 missing from upstream.lock"))?;
    if metadata.upstream != expected_repo
        || metadata.commit != expected_commit
        || metadata.patches_upstream != expected_patches_repo
        || metadata.patches_commit != expected_patches_commit
        || metadata.patches_tree != expected_patches_tree
        || metadata.patches_archive_sha256 != expected_patches_archive
        || !((metadata.host_api == expected_api && metadata.patchset_sha256 == expected_patchset)
            || (supported_api(metadata.host_api)
                && metadata.host_api < expected_api
                && lock_value(
                    &lock,
                    &format!("PCSX2_API{}_PATCHSET_SHA256", metadata.host_api),
                )
                .as_deref()
                    == Some(metadata.patchset_sha256.as_str())))
    {
        return Err(patch_required(format!(
            "build sidecar does not match {}",
            lock_path.display()
        )));
    }
    Ok(metadata)
}

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "pcsx2-qt.exe"
    } else {
        "pcsx2-qt"
    }
}

pub fn local_build_candidates(root: &Path) -> Vec<PathBuf> {
    let build = root.join("adapters/pcsx2/work/pcsx2/build-emucap");
    vec![
        build.join("pcsx2-qt/PCSX2.app/Contents/MacOS/PCSX2"),
        build.join("pcsx2-qt/pcsx2-qt.app/Contents/MacOS/pcsx2-qt"),
        build.join("pcsx2-qt/PCSX2-Qt.app/Contents/MacOS/PCSX2-Qt"),
        build.join("pcsx2-qt/pcsx2-qt"),
        build.join("bin/pcsx2-qt"),
        build.join("bin/pcsx2-qt.exe"),
    ]
}

pub fn resolve_binary(root: &Path) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("EMUCAP_PCSX2_BIN") {
        let path = PathBuf::from(explicit);
        return is_runnable_file(&path).then_some(path);
    }
    local_build_candidates(root)
        .into_iter()
        .find(|path| is_runnable_file(path))
        .or_else(|| find_on_path(binary_name()))
}

fn bridge_binary_name() -> &'static str {
    if cfg!(windows) {
        "emucap-pcsx2-bridge.exe"
    } else {
        "emucap-pcsx2-bridge"
    }
}

pub fn resolve_bridge(root: &Path) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("EMUCAP_PCSX2_BRIDGE_BIN") {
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
    candidates.push(root.join("target/release").join(name));
    candidates.push(root.join("target/debug").join(name));
    if let Some(path) = find_on_path(name) {
        candidates.push(path);
    }
    candidates.into_iter().find(|path| is_runnable_file(path))
}

pub fn resolve_bios() -> io::Result<PathBuf> {
    let raw = std::env::var_os("EMUCAP_PCSX2_BIOS").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "EMUCAP_PCSX2_BIOS must name an operator-supplied PS2 BIOS file",
        )
    })?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "EMUCAP_PCSX2_BIOS must be an absolute path",
        ));
    }
    let metadata = std::fs::metadata(&path)?;
    if !metadata.is_file() || !(4 * 1024 * 1024..=8 * 1024 * 1024).contains(&metadata.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "EMUCAP_PCSX2_BIOS must be a 4-8 MiB file, got {} bytes at {}",
                metadata.len(),
                path.display()
            ),
        ));
    }
    Ok(path)
}

#[derive(Debug)]
struct PineSlot {
    slot: u16,
    reservation: Option<TcpListener>,
}

fn resolve_pine_slot() -> io::Result<PineSlot> {
    if let Some(raw) = std::env::var_os("EMUCAP_PCSX2_PINE_SLOT") {
        let raw = raw.to_string_lossy();
        let slot = raw.parse::<u16>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("EMUCAP_PCSX2_PINE_SLOT must be a decimal port, got {raw:?}"),
            )
        })?;
        if slot == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "EMUCAP_PCSX2_PINE_SLOT must be in 1..=65535",
            ));
        }
        return Ok(PineSlot {
            slot,
            reservation: None,
        });
    }
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(PineSlot {
        slot: listener.local_addr()?.port(),
        reservation: Some(listener),
    })
}

/// Longest Unix socket path the platform accepts, excluding the terminating NUL. A longer PINE
/// path makes PCSX2's bind fail without a log line, so the launch refuses it up front.
const MAX_UNIX_SOCKET_PATH: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

fn unix_socket_path_fits(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_UNIX_SOCKET_PATH
}

fn pine_socket_path(runtime_dir: &Path, slot: u16) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let suffix = if slot == 28011 {
            String::new()
        } else {
            format!(".{slot}")
        };
        Some(runtime_dir.join(format!("pcsx2.sock{suffix}")))
    }
    #[cfg(not(unix))]
    {
        let _ = (runtime_dir, slot);
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSession {
    pub home: PathBuf,
    pub data_root: PathBuf,
    pub pine_runtime: PathBuf,
    pub pine_socket: Option<PathBuf>,
}

fn prepare_session(
    port: u16,
    bios: &Path,
    pine_slot: u16,
    runtime: Option<RuntimeEnv<'_>>,
    elf_entry: bool,
    bios_reset: bool,
    secondary: Option<Secondary>,
) -> io::Result<PreparedSession> {
    let home = super::emu_generation_dir("pcsx2", port, runtime)?;
    let data_root = home.join("data");
    let settings = data_root.join("inis");
    let memory_cards = data_root.join("memcards");
    // Unix-domain socket paths are sharply bounded. Keep only the authenticated, slot-unique
    // transport rendezvous in the short port root; guest and emulator state remain generation-owned.
    let pine_root = super::emu_home_dir("pcsx2", port)?;
    let pine_runtime = pine_root.join("pine");
    let pine_socket = pine_socket_path(&pine_runtime, pine_slot);
    if let Some(socket) = pine_socket
        .as_deref()
        .filter(|path| !unix_socket_path_fits(path))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "PCSX2 PINE socket path is {} bytes, above the {MAX_UNIX_SOCKET_PATH}-byte Unix socket limit; use a shorter EMUCAP_EMU_HOME: {}",
                socket.as_os_str().len(),
                socket.display()
            ),
        ));
    }
    let base = super::emu_home_base()?;
    for path in [&home, &data_root, &settings, &memory_cards, &pine_runtime] {
        if super::has_symlink_component_under(&base, path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "PCSX2 session directory contains a symlink, refusing to launch: {}",
                    path.display()
                ),
            ));
        }
    }
    crate::private_fs::ensure_private_dir_tree(&home, &settings)?;
    crate::private_fs::ensure_private_dir_tree(&home, &memory_cards)?;
    crate::private_fs::ensure_private_dir_tree(&pine_root, &pine_runtime)?;
    let bios_directory = bios.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "EMUCAP_PCSX2_BIOS has no parent directory",
        )
    })?;
    let bios_name = bios
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "EMUCAP_PCSX2_BIOS filename must be valid UTF-8",
            )
        })?;
    let mut ini = format!(
        "[UI]\nSettingsVersion = 1\nSetupWizardIncomplete = false\nConfirmShutdown = false\nLanguage = en-US\n\n\
         [Folders]\nBios = {}\n\n\
         [Filenames]\nBIOS = {}\n\n\
         [EmuCore]\nEnablePINE = true\nPINESlot = {}\nEnableDiscordPresence = false\n\n\
         [SPU2/Output]\nOutputMuted = true\n",
        bios_directory.display(),
        bios_name,
        pine_slot
    );
    if bios_reset {
        ini.push_str("\n[EmuCore]\nManuallySetRealTimeClock = true\nRtcYear = 20\nRtcMonth = 3\nRtcDay = 4\nRtcHour = 0\nRtcMinute = 0\nRtcSecond = 0\n");
    }
    let engine = if elf_entry || bios_reset || secondary.is_some() {
        Ok("interpreter".to_owned())
    } else {
        std::env::var("EMUCAP_PCSX2_EE_ENGINE")
    };
    match engine.as_deref() {
        Ok("interpreter") if secondary == Some(Secondary::Vu0) => ini.push_str("\n[EmuCore/CPU/Recompiler]\nEnableEE = false\nEnableVU0 = false\n[EmuCore/Speedhacks]\nEECycleRate = 0\n"),
        Ok("interpreter") if secondary == Some(Secondary::Vu1) => ini.push_str("\n[EmuCore/CPU/Recompiler]\nEnableEE = false\nEnableVU1 = false\n[EmuCore/Speedhacks]\nvuThread = false\nvu1Instant = false\nEECycleRate = 0\n"),
        Ok("interpreter") if secondary == Some(Secondary::Iop) => ini.push_str("\n[EmuCore/CPU/Recompiler]\nEnableEE = false\nEnableIOP = false\n"),
        Ok("interpreter") => ini.push_str("\n[EmuCore/CPU/Recompiler]\nEnableEE = false\n"),
        Err(std::env::VarError::NotPresent) => {}
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "EMUCAP_PCSX2_EE_ENGINE must be interpreter when set",
            ))
        }
    }
    crate::private_fs::write_private_file(&settings.join("PCSX2.ini"), ini.as_bytes())?;
    Ok(PreparedSession {
        pine_socket,
        home,
        data_root,
        pine_runtime,
    })
}

pub fn elf_entry_profile() -> crate::live::runtime::ExecutionProfileIdentity {
    use sha2::{Digest, Sha256};
    crate::live::runtime::ExecutionProfileIdentity {
        id: "pcsx2_elf_entry".into(),
        conditions_sha256: hex::encode(Sha256::digest(b"pcsx2-direct-elf-entry-v1;fastboot;ee-interpreter;single-staged-elf32-mips;frozen-before-first-elf-dispatch;absolute-vsync-ee-ordinal-q3;firmware-bound"))
    }
}

pub fn bios_reset_profile() -> crate::live::runtime::ExecutionProfileIdentity {
    use sha2::{Digest, Sha256};
    crate::live::runtime::ExecutionProfileIdentity {
        id: "pcsx2_bios_reset".into(),
        conditions_sha256: hex::encode(Sha256::digest(b"pcsx2-bios-reset-v1;ee-interpreter;fresh-vm;pinned-firmware-members;before-ordinal-zero-at-bfc00000;manual-cdvd-rtc=2020-03-04T00:00:00-bios-local;vsync-frame-zero"))
    }
}

pub fn iop_profile() -> crate::live::runtime::ExecutionProfileIdentity {
    use sha2::{Digest, Sha256};
    crate::live::runtime::ExecutionProfileIdentity {
        id: "pcsx2_iop_interpreter".into(),
        conditions_sha256: hex::encode(Sha256::digest(b"pcsx2-iop-interpreter-v1;ee-and-iop-interpreters;exclusive-native-vsync-window;native-iop-cycle;guest-decode")),
    }
}

pub struct Launch<'a> {
    pub elf_entry: bool,
    pub bios_reset: bool,
    pub secondary: Option<Secondary>,
    pub binary: &'a Path,
    pub bridge: &'a Path,
    pub bios: &'a Path,
    pub content_graph: Option<&'a crate::content_identity::ContentIdentity>,
    pub content: &'a str,
    pub log_path: &'a Path,
    pub port: u16,
    pub name: Option<&'a str>,
    pub session_token: Option<&'a str>,
    pub runtime: Option<RuntimeEnv<'a>>,
    pub display: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    pub pcsx2_pid: u32,
    pub bridge_pid: u32,
    pub pine_slot: u16,
    pub pine_socket: Option<PathBuf>,
    pub data_root: PathBuf,
}

fn emulator_spec(
    launch: &Launch<'_>,
    prepared: &PreparedSession,
    slot: u16,
    native_token: &str,
) -> LaunchSpec {
    let mut spec = LaunchSpec::new(launch.binary, launch.log_path)
        .env(
            "EMUCAP_PCSX2_BIOS_RESET",
            if launch.bios_reset { "1" } else { "" },
        )
        .env(
            "EMUCAP_PCSX2_SIF1_OBSERVE",
            if launch.secondary == Some(Secondary::Iop) {
                "1"
            } else {
                ""
            },
        )
        .env(
            "EMUCAP_PCSX2_ELF_ENTRY",
            if launch.elf_entry { launch.content } else { "" },
        )
        .arg("-batch")
        .arg("-fastboot")
        .arg("-nofullscreen")
        .env(
            "EMUCAP_PCSX2_DATAROOT",
            prepared.data_root.to_string_lossy().into_owned(),
        )
        .env("EMUCAP_NATIVE_DEBUG_TOKEN", native_token)
        .env("HOME", prepared.home.to_string_lossy().into_owned());
    if !launch.display {
        spec = spec.arg("-nogui");
    }
    spec = spec.arg("--").arg(launch.content);
    #[cfg(target_os = "macos")]
    {
        spec = spec.env(
            "TMPDIR",
            prepared.pine_runtime.to_string_lossy().into_owned(),
        );
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        spec = spec.env(
            "XDG_RUNTIME_DIR",
            prepared.pine_runtime.to_string_lossy().into_owned(),
        );
    }
    let _ = slot;
    spec
}

fn bridge_spec(
    launch: &Launch<'_>,
    prepared: &PreparedSession,
    pine_slot: u16,
    native_token: &str,
) -> LaunchSpec {
    let mut spec = LaunchSpec::new(launch.bridge, launch.log_path)
        .arg(launch.port.to_string())
        .arg(pine_slot.to_string())
        .env("EMUCAP_CONTENT", launch.content)
        .env("EMUCAP_NATIVE_DEBUG_TOKEN", native_token)
        .env(
            "EMUCAP_PCSX2_DATAROOT",
            prepared.data_root.to_string_lossy().into_owned(),
        )
        .env(
            "EMUCAP_PCSX2_CAPTURE_DIR",
            prepared
                .data_root
                .join("captures")
                .to_string_lossy()
                .into_owned(),
        );
    if let Some(path) = prepared.pine_socket.as_deref() {
        spec = spec.arg(path.to_string_lossy().into_owned());
    }
    if let Some(name) = launch.name {
        spec = spec.env("EMUCAP_NAME", name);
    }
    if let Some(token) = launch.session_token {
        spec = spec.env("EMUCAP_SESSION_TOKEN", token);
    }
    spec.runtime_env(launch.runtime)
}

fn wait_pine_ready(
    pcsx2_pid: u32,
    slot: u16,
    socket_path: Option<&Path>,
    timeout: Duration,
) -> io::Result<()> {
    #[cfg(windows)]
    let _ = socket_path;
    let deadline = Instant::now() + timeout;
    loop {
        if !process_alive(pcsx2_pid) {
            return Err(io::Error::other(
                "PCSX2 exited before opening PINE; check the launch log and BIOS path",
            ));
        }
        #[cfg(unix)]
        let ready = socket_path.is_some_and(|path| path.exists());
        #[cfg(windows)]
        let ready = TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], slot)),
            Duration::from_millis(200),
        )
        .is_ok();
        #[cfg(not(any(unix, windows)))]
        let ready = false;
        if ready {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "PCSX2 did not open PINE slot {slot} within {timeout:?}; check the launch log and BIOS configuration"
            )));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_survives(pid: u32, settle: Duration, message: &str) -> io::Result<()> {
    let deadline = Instant::now() + settle;
    while Instant::now() < deadline {
        if !process_alive(pid) {
            return Err(io::Error::other(message.to_string()));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn write_pidfile(log_path: &Path, name: &str, pid: u32) {
    if let Some(directory) = log_path.parent() {
        let _ = crate::private_fs::write_private_file(
            &directory.join(name),
            format!("{pid}\n").as_bytes(),
        );
    }
}

/// The pinned CDVD reader selects a flat sector stream for unknown file types.
/// It cannot interpret a CUE track/index table.
pub fn check_boot_media(content: &Path) -> io::Result<()> {
    if content
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the pinned PCSX2 CDVD reader does not support CUE track/index descriptors",
        ));
    }
    Ok(())
}

pub fn launch(launch: &Launch<'_>) -> io::Result<Launched> {
    check_boot_media(Path::new(launch.content))?;
    let pine = resolve_pine_slot()?;
    let recording = recording::prepare(launch)?;
    if launch.elf_entry
        && (recording.is_none()
            || read_build_metadata(launch.binary)?.host_api < 15
            || !Path::new(launch.content)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("elf")))
    {
        return Err(io::Error::other(
            "EE entry requires an identified direct ELF and PCSX2 host API 15",
        ));
    }
    if launch.bios_reset
        && (recording.is_none()
            || launch.elf_entry
            || read_build_metadata(launch.binary)?.host_api < 16)
    {
        return Err(io::Error::other(
            "EE BIOS reset requires API16 and an identified managed recording",
        ));
    }
    if let Some(cpu) = launch.secondary {
        if recording.is_none()
            || launch.bios_reset
            || launch.elf_entry
            || read_build_metadata(launch.binary)?.host_api < cpu.api()
        {
            return Err(io::Error::other("secondary processor recording requires its native interpreter and identified managed media"));
        }
    }
    let bios = recording
        .as_ref()
        .map_or(launch.bios, |files| files.bios.as_path());
    let prepared = prepare_session(
        launch.port,
        bios,
        pine.slot,
        launch.runtime,
        launch.elf_entry,
        launch.bios_reset,
        launch.secondary,
    )?;
    let boot = recording
        .as_ref()
        .map(|files| {
            files
                .boot
                .to_str()
                .ok_or_else(|| io::Error::other("invalid PS2 staged boot path"))
        })
        .transpose()?;
    let guest = Launch {
        content: boot.unwrap_or(launch.content),
        ..*launch
    };
    let native_token = super::new_native_debug_token();
    if let Some(path) = prepared.pine_socket.as_deref() {
        let _ = std::fs::remove_file(path);
    }
    drop(pine.reservation);

    let pcsx2_pid = spawn_detached(&emulator_spec(&guest, &prepared, pine.slot, &native_token))?;
    write_pidfile(launch.log_path, "pcsx2.pid", pcsx2_pid);
    if let Err(error) = wait_pine_ready(
        pcsx2_pid,
        pine.slot,
        prepared.pine_socket.as_deref(),
        Duration::from_secs(30),
    ) {
        let _ = terminate_detached(pcsx2_pid);
        return Err(error);
    }
    if launch.display {
        super::spawn_display_caffeinate(pcsx2_pid);
    }

    let bridge = match bridge_spec(launch, &prepared, pine.slot, &native_token)
        .env(
            "EMUCAP_PCSX2_RECORDING_IDENTITY",
            recording
                .as_ref()
                .map_or("", |files| files.identity.as_str()),
        )
        .env(
            "EMUCAP_PCSX2_SECONDARY_RECORDING",
            match launch.secondary {
                Some(Secondary::Iop) => "iop",
                Some(Secondary::Vu0) => "vu0",
                Some(Secondary::Vu1) => "vu1",
                None => "",
            },
        )
        .env("EMUCAP_PCSX2_BOOT_PATH", boot.unwrap_or(""))
        .env(
            "EMUCAP_PCSX2_BIOS_RESET",
            if launch.bios_reset {
                bios.to_str().unwrap_or("")
            } else {
                ""
            },
        )
        .env(
            "EMUCAP_PCSX2_ELF_ENTRY",
            if launch.elf_entry {
                boot.unwrap_or("")
            } else {
                ""
            },
        )
        .emulator_dependency(pcsx2_pid)
    {
        Ok(spec) => spec,
        Err(error) => {
            let _ = terminate_detached(pcsx2_pid);
            return Err(error);
        }
    };
    let bridge_pid = match spawn_detached(&bridge) {
        Ok(pid) => pid,
        Err(error) => {
            let _ = terminate_detached(pcsx2_pid);
            return Err(error);
        }
    };
    if let Err(error) = wait_survives(
        bridge_pid,
        Duration::from_secs(2),
        "emucap-pcsx2-bridge exited during startup; check the launch log and host API version",
    ) {
        let _ = terminate_detached(bridge_pid);
        let _ = terminate_detached(pcsx2_pid);
        return Err(error);
    }
    write_pidfile(launch.log_path, "bridge.pid", bridge_pid);
    Ok(Launched {
        pcsx2_pid,
        bridge_pid,
        pine_slot: pine.slot,
        pine_socket: prepared.pine_socket,
        data_root: prepared.data_root,
    })
}

#[cfg(test)]
#[path = "pcsx2_tests.rs"]
mod tests;
