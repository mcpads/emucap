//! Cross-platform emulator launch.
//!
//! Starts an emulator from the (cross-platform) Rust core instead of a per-OS shell
//! script, and gives each emulator an emucap-owned config/data directory so the user's
//! real emulator install is never touched.
//!
//! This is the launcher foundation: a `LaunchSpec` describing one process, the
//! emucap-owned directory resolution, and a detached spawn. The per-adapter spec
//! builders and the MCP tool that drives them are layered on top.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub mod battery;
pub mod desmume_nds;
mod directory_replace;
pub mod dolphin;
pub mod flycast;
pub mod mame;
mod mame_host;
pub mod mame_neogeo;
pub mod mednafen;
pub mod mesen;
pub mod mupen64plus;
pub mod np2kai;
pub mod openmsx;
#[cfg(unix)]
mod packaged_libraries;
pub mod pcsx2;
pub mod ppsspp;
pub mod spec;
pub mod startup;
pub mod xemu;

pub(crate) fn new_native_debug_token() -> String {
    format!(
        "native-{}{}{}{}",
        ulid::Ulid::generate().to_string().to_lowercase(),
        ulid::Ulid::generate().to_string().to_lowercase(),
        ulid::Ulid::generate().to_string().to_lowercase(),
        ulid::Ulid::generate().to_string().to_lowercase()
    )
}

#[cfg(test)]
mod home_tests;
#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;

/// Prefer package metadata outside an app's signed resources; accept legacy builds.
pub(crate) fn native_build_metadata_path(binary: &Path, filename: &str) -> PathBuf {
    if let Some(app) = binary
        .ancestors()
        .find(|p| p.extension().is_some_and(|x| x == "app"))
    {
        if let Some(parent) = app.parent() {
            let external = parent.join(filename);
            if std::fs::symlink_metadata(&external).is_ok() {
                return external;
            }
        }
    }
    binary
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(filename)
}

/// Base directory for emucap-owned emulator data, per OS. `EMUCAP_EMU_HOME` overrides it.
/// Discovery never falls back to a shared temporary directory. Unix uses the OS account home
/// when HOME is missing; unavailable or non-absolute roots are explicit setup errors.
pub(crate) fn emu_home_base() -> std::io::Result<PathBuf> {
    resolve_emu_home_base(std::env::var_os("EMUCAP_EMU_HOME"), platform_data_home())
}

fn resolve_emu_home_base(
    explicit: Option<std::ffi::OsString>,
    platform: std::io::Result<PathBuf>,
) -> std::io::Result<PathBuf> {
    let path = explicit.map(PathBuf::from).map_or(platform, Ok)?;
    if !path.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "emucap data directory must be absolute; set EMUCAP_EMU_HOME",
        ));
    }
    Ok(path)
}

fn platform_data_home() -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(|home| PathBuf::from(home).join("emucap"));
    #[cfg(unix)]
    let base = {
        #[cfg(not(target_os = "macos"))]
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return resolve_emu_home_base(None, Ok(PathBuf::from(xdg).join("emucap")));
        }
        std::env::home_dir()
            .filter(|home| home.is_absolute())
            .map(|home| {
                #[cfg(target_os = "macos")]
                let suffix = "Library/Application Support/emucap";
                #[cfg(not(target_os = "macos"))]
                let suffix = ".local/share/emucap";
                home.join(suffix)
            })
    };
    base.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound,
        "user data directory is unavailable; set EMUCAP_EMU_HOME to an absolute private directory")
    })
}

fn join_emu_home(base: &Path, emu: &str, port: u16) -> PathBuf {
    base.join(emu).join(port.to_string())
}

/// The emucap-owned namespace for one emulator + Control port.
///
/// This is suitable for bounded transport rendezvous and compatibility data. Managed mutable
/// emulator state belongs under [`emu_generation_dir`], not directly in this directory.
pub fn emu_home_dir(emu: &str, port: u16) -> std::io::Result<PathBuf> {
    Ok(join_emu_home(&emu_home_base()?, emu, port))
}

fn validate_emulator_component(value: &str) -> std::io::Result<()> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "emulator profile component must be a bounded portable identifier",
        ));
    }
    Ok(())
}

/// The already prepared private capsule for one managed launch generation.
pub fn runtime_generation_dir(port: u16, runtime: RuntimeEnv<'_>) -> std::io::Result<PathBuf> {
    if !crate::path_safety::is_hyphenated_ascii_id(runtime.launch_id, 96)
        || !runtime.adapter_failure_path.is_absolute()
        || runtime
            .adapter_failure_path
            .file_name()
            .and_then(|value| value.to_str())
            != Some("adapter-failure.json")
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "runtime generation identity or failure path is invalid",
        ));
    }
    let generation = runtime.adapter_failure_path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "runtime failure path has no generation directory",
        )
    })?;
    if generation.file_name().and_then(|value| value.to_str()) != Some(runtime.launch_id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "runtime failure path does not belong to the declared launch generation",
        ));
    }
    let generations = generation.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "runtime generation path has no generations directory",
        )
    })?;
    let port_component = port.to_string();
    if generations.file_name().and_then(|value| value.to_str()) != Some("generations")
        || generations
            .parent()
            .and_then(Path::file_name)
            .and_then(|value| value.to_str())
            != Some(port_component.as_str())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "runtime generation path does not belong to the declared Control port",
        ));
    }
    let expected = emu_home_base()?
        .join("sessions")
        .join(port_component)
        .join("generations")
        .join(runtime.launch_id);
    if generation != expected {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "runtime generation path is outside the managed runtime store",
        ));
    }
    crate::private_fs::verify_private_dir(generation)?;
    Ok(generation.to_path_buf())
}

/// Create or verify an emulator's mutable workspace for exactly one launch generation.
pub fn emu_generation_dir(
    emu: &str,
    port: u16,
    runtime: Option<RuntimeEnv<'_>>,
) -> std::io::Result<PathBuf> {
    validate_emulator_component(emu)?;
    if let Some(runtime) = runtime {
        let generation = runtime_generation_dir(port, runtime)?;
        let profile = generation.join("emulators").join(emu);
        crate::private_fs::ensure_private_dir_tree(&generation, &profile)?;
        return Ok(profile);
    }

    let base = emu_home_base()?;
    let manual_root = join_emu_home(&base, emu, port).join("manual");
    crate::private_fs::ensure_private_dir_tree(&base, &manual_root)?;
    let profile = manual_root.join(format!(
        "manual-{}",
        ulid::Ulid::generate().to_string().to_ascii_lowercase()
    ));
    crate::private_fs::create_private_dir(&profile)?;
    Ok(profile)
}

/// OS-agnostic description of how to start one emulator process.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LaunchSpec {
    /// The emulator executable to run.
    pub program: PathBuf,
    /// Arguments passed to the executable, in order.
    pub args: Vec<String>,
    /// Environment variables set for the child, on top of the inherited environment.
    pub env: Vec<(String, String)>,
    /// File that receives the child's stdout + stderr.
    pub log_path: PathBuf,
    /// Working directory for the child, if it must run from a specific place.
    pub cwd: Option<PathBuf>,
}

/// Runtime-generation identity handed to the adapter process.  The failure path belongs to the
/// same generation as `launch_id`, so a later MCP can reject stale evidence without relying on the
/// listening port or PID alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeEnv<'a> {
    pub launch_id: &'a str,
    pub adapter_failure_path: &'a Path,
}

impl LaunchSpec {
    pub fn new(program: impl Into<PathBuf>, log_path: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            log_path: log_path.into(),
            ..Default::default()
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    pub fn args<I, S>(mut self, it: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(it.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }

    /// Add the optional runtime-generation contract understood by continuity-aware adapters.
    /// Older adapters harmlessly ignore the environment variables.
    pub fn runtime_env(mut self, runtime: Option<RuntimeEnv<'_>>) -> Self {
        if let Some(runtime) = runtime {
            self.env
                .push(("EMUCAP_LAUNCH_ID".into(), runtime.launch_id.to_string()));
            self.env.push((
                "EMUCAP_FAILURE_FILE".into(),
                runtime.adapter_failure_path.to_string_lossy().into_owned(),
            ));
        }
        self
    }

    /// Bind a generation-scoped helper to the exact emulator process it serves. The helper polls
    /// this identity while its front connection is idle and exits if the emulator ends or the PID
    /// is reused, so a dead backend cannot leave a live bridge occupying the control link.
    pub fn emulator_dependency(mut self, pid: u32) -> std::io::Result<Self> {
        let identity = crate::live::runtime::capture_process(pid);
        let start_identity = identity.start_identity.ok_or_else(|| {
            std::io::Error::other(format!(
                "could not capture process start identity for emulator pid {pid}"
            ))
        })?;
        self.env
            .push(("EMUCAP_EMULATOR_PID".into(), pid.to_string()));
        self.env
            .push(("EMUCAP_EMULATOR_START_IDENTITY".into(), start_identity));
        Ok(self)
    }

    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    fn build_command(&self) -> std::io::Result<Command> {
        if let Some(parent) = self.log_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let out = crate::private_fs::open_private_append(&self.log_path)?;
        let err = out.try_clone()?;
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        Ok(cmd)
    }
}

/// Spawn the emulator detached from this process, stdio redirected to the log; return its PID.
///
/// The emulator must survive an MCP restart, so on Unix it starts in a new session (setsid)
/// and on Windows with DETACHED_PROCESS + a new process group. A reaper thread waits on the
/// child so it does not linger as a zombie while the MCP runs; if the MCP exits first, the
/// child has already left this session and is reparented to init.
pub fn spawn_detached(spec: &LaunchSpec) -> std::io::Result<u32> {
    let mut cmd = spec.build_command()?;

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: umask() and setsid() are async-signal-safe. The managed child must not create
        // firmware, guest data, screenshots, memory cards or logs with ambient group/other access.
        unsafe {
            cmd.pre_exec(|| {
                libc::umask(0o077);
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    let mut child = cmd.spawn()?;
    let pid = child.id();
    let reporter = startup::reporter();
    std::thread::spawn(move || {
        if let (Ok(status), Some(send)) = (child.wait(), reporter) {
            let _ = send.send((pid, status));
        }
    });
    Ok(pid)
}

/// Spawn a short-lived helper child with a reaper thread so it never lingers as a zombie in the
/// long-lived MCP. Mirrors `spawn_detached`'s reaper but starts no new session — the caller ties the
/// helper to another process's lifetime rather than detaching it as its own emulator. Returns the
/// child pid.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn spawn_reaped(mut cmd: Command) -> std::io::Result<u32> {
    let mut child = cmd.spawn()?;
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// Keep the macOS display awake while a HITL GUI window is open, releasing when the emulator process
/// `target_pid` exits (`caffeinate -d -w <pid>`). GUI emulator windows die if the display sleeps, so
/// this is required on macOS. The helper is reaped (see `spawn_reaped`) so it never accumulates as a
/// zombie across relaunches in the long-lived MCP. No-op off macOS (windows there don't need it).
pub(crate) fn spawn_display_caffeinate(target_pid: u32) {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("caffeinate");
        cmd.args(["-d", "-w", &target_pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = spawn_reaped(cmd);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = target_pid;
    }
}

/// Wake the macOS display before starting a GUI emulator. Keeping the display awake only after the
/// child exists is too late for Avalonia renderers that initialize while a sleeping display is
/// still transitioning. This mirrors the guarded pre-launch wake used by the Mesen fallback
/// launcher. No-op on other platforms.
pub(crate) fn wake_display_before_gui_launch() {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("caffeinate");
        cmd.args(["-u", "-t", "5"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if spawn_reaped(cmd).is_ok() {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
}

/// Whether a process is still alive. Unix uses `kill(pid, 0)`; Windows queries the process exit
/// code through a limited-information handle. Runtime ownership additionally compares the process
/// start identity before treating an alive PID as the launched process.
pub(crate) fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        pid > 0 && unsafe { libc::kill(pid, 0) == 0 }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut exit_code = 0u32;
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) } != 0;
        unsafe { CloseHandle(handle) };
        ok && exit_code == STILL_ACTIVE as u32
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminationMethod {
    AlreadyExited,
    Term,
    Kill,
    Taskkill,
}

/// Terminate a PID that the caller has already proven it owns. Runtime callers normally validate
/// process start identity first; launch rollback may call this immediately for a PID it just spawned.
/// Success means the PID no longer names a live process, not merely that a signal was accepted.
pub fn terminate_detached(pid: u32) -> std::io::Result<TerminationMethod> {
    terminate_detached_checked(pid, || process_alive(pid))
}

// A macOS GUI process can spend several seconds inside exit() with its
// original identity still visible. Give it up to seven more seconds before
// escalation. Only the caller's identity check can confirm exit.
#[cfg(target_os = "macos")]
fn wait_for_macos_teardown(
    exiting: bool,
    mut target_is_alive: impl FnMut() -> bool,
    interval: std::time::Duration,
) -> bool {
    exiting
        && (0..70).any(|_| {
            std::thread::sleep(interval);
            !target_is_alive()
        })
}

/// Terminate a PID while rechecking that it still identifies the caller-owned process before every
/// signal. The predicate must return false after the recorded process exits or its PID is reused.
pub(crate) fn terminate_detached_checked<F>(
    pid: u32,
    mut target_is_alive: F,
) -> std::io::Result<TerminationMethod>
where
    F: FnMut() -> bool,
{
    #[cfg(unix)]
    {
        let p = libc::pid_t::try_from(pid).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("pid {pid} is outside the platform process-id range"),
            )
        })?;
        if p <= 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("pid {pid} is not a signalable process id"),
            ));
        }
        if !target_is_alive() {
            return Ok(TerminationMethod::AlreadyExited);
        }
        // SIGTERM 먼저, 안 죽으면 SIGKILL. desmume-cli는 SIGTERM을 무시하므로
        // (adapters/desmume-nds/README.md) SIGTERM만 보내는 종료 처리는 실패한 launch에서 프로세스를
        // orphan으로 남긴다. 종료를 잠깐 폴링한 뒤 살아있으면 SIGKILL로 강제한다(shell launcher의 kill_ours와
        // 동일 규약). Windows는 taskkill /F가 이미 강제 종료.
        if unsafe { libc::kill(p, libc::SIGTERM) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(TerminationMethod::AlreadyExited);
            }
            return Err(error);
        }
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !target_is_alive() {
                return Ok(TerminationMethod::Term);
            }
        }
        #[cfg(target_os = "macos")]
        if wait_for_macos_teardown(
            crate::live::runtime::macos_exit_in_progress(pid),
            &mut target_is_alive,
            std::time::Duration::from_millis(100),
        ) {
            return Ok(TerminationMethod::Term);
        }
        // The PID may have been reused after SIGTERM. Revalidate the recorded identity immediately
        // before escalation so SIGKILL can never target the replacement process.
        if !target_is_alive() {
            return Ok(TerminationMethod::Term);
        }
        if unsafe { libc::kill(p, libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(TerminationMethod::Term);
            }
            return Err(error);
        }
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if !target_is_alive() {
                return Ok(TerminationMethod::Kill);
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("pid {pid} remained alive after SIGKILL"),
        ))
    }
    #[cfg(windows)]
    {
        if !target_is_alive() {
            return Ok(TerminationMethod::AlreadyExited);
        }
        // Recheck immediately before the single taskkill operation. Unlike the Unix path, there is
        // no later escalation signal.
        if !target_is_alive() {
            return Ok(TerminationMethod::AlreadyExited);
        }
        let pid_s = pid.to_string();
        let status = Command::new("taskkill")
            .args(["/PID", &pid_s, "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other(format!(
                "taskkill failed for pid {pid}"
            )));
        }
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if !target_is_alive() {
                return Ok(TerminationMethod::Taskkill);
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("pid {pid} remained alive after taskkill"),
        ))
    }
}

pub(crate) fn copy_file_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    crate::path_safety::atomic_copy_file(src, dst).map(|_| ())
}

/// Preserve Windows' executable-relative dependency lookup in an isolated runtime.
pub(crate) fn copy_adjacent_dlls(binary: &Path, destination: &Path) -> std::io::Result<()> {
    if !binary
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Ok(());
    }
    for entry in std::fs::read_dir(binary.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "binary has no parent directory",
        )
    })?)? {
        let entry = entry?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            if !entry.file_type()?.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "native dependency must be a regular file: {}",
                        path.display()
                    ),
                ));
            }
            copy_file_replace(&path, &destination.join(entry.file_name()))?;
        }
    }
    Ok(())
}

pub(crate) fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

pub(crate) fn has_symlink_component_under(base: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(base) else {
        return false;
    };
    let mut cur = base.to_path_buf();
    for component in rel.components() {
        cur.push(component.as_os_str());
        if is_symlink(&cur) {
            return true;
        }
    }
    false
}

#[cfg(unix)]
fn copy_symlink_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let target = std::fs::read_link(src)?;
    let tmp = unique_sibling_path(dst, "link");
    std::os::unix::fs::symlink(target, &tmp)?;
    if dst.exists() || dst.is_symlink() {
        std::fs::remove_file(dst)?;
    }
    match std::fs::rename(&tmp, dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

pub(crate) fn copy_dir_contents(src: &Path, dst: &Path) -> std::io::Result<()> {
    copy_dir_contents_with(src, dst, copy_file_replace)
}

fn copy_dir_contents_with(
    src: &Path,
    dst: &Path,
    copy_regular: fn(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir_contents_with(&src_path, &dst_path, copy_regular)?;
        } else if ty.is_file() {
            copy_regular(&src_path, &dst_path).map_err(|e| {
                std::io::Error::new(
                    e.kind(),
                    format!("copy {} to {}: {e}", src_path.display(), dst_path.display()),
                )
            })?;
        } else if ty.is_symlink() {
            #[cfg(unix)]
            {
                copy_symlink_replace(&src_path, &dst_path)?;
            }
            #[cfg(not(unix))]
            {
                copy_file_replace(&src_path, &dst_path).map_err(|e| {
                    std::io::Error::new(
                        e.kind(),
                        format!("copy {} to {}: {e}", src_path.display(), dst_path.display()),
                    )
                })?;
            }
        }
    }
    Ok(())
}

fn unique_sibling_path(path: &Path, label: &str) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("runtime-dir");
    parent.join(format!(
        ".{name}.{label}.{}",
        ulid::Ulid::generate().to_string().to_ascii_lowercase()
    ))
}

pub(crate) fn copy_dir_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    copy_dir_replace_preserving_dirs(src, dst, &[])
}

/// Atomically refresh a runtime directory while carrying selected data directories from the old
/// runtime into the staged replacement. `preserved_dirs` are relative to `dst`; every component
/// must be a normal path component. This keeps runtime refresh and persistent guest data ownership
/// separate without ever exposing a half-copied destination.
pub(crate) fn copy_dir_replace_preserving_dirs(
    src: &Path,
    dst: &Path,
    preserved_dirs: &[PathBuf],
) -> std::io::Result<()> {
    stage_runtime_directory(src, dst, preserved_dirs, copy_file_replace)
}

/// Only regular files in the new payload use the adapter's staging strategy.
/// Existing guest data always goes through the ordinary persistent copy path.
fn stage_runtime_directory(
    src: &Path,
    dst: &Path,
    preserved_dirs: &[PathBuf],
    stage_regular: fn(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    replace_runtime_directory(src, dst, preserved_dirs, |tmp| {
        copy_dir_contents_with(src, tmp, stage_regular)
    })
}

fn replace_runtime_directory(
    src: &Path,
    dst: &Path,
    preserved_dirs: &[PathBuf],
    populate: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let contextual = |operation: &str, path: &Path, error: std::io::Error| {
        std::io::Error::new(
            error.kind(),
            format!("{operation} {}: {error}", path.display()),
        )
    };
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if is_symlink(dst) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "destination is a symlink, refusing to replace: {}",
                dst.display()
            ),
        ));
    }
    if dst.exists() && !dst.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("destination is not a directory: {}", dst.display()),
        ));
    }

    let tmp = unique_sibling_path(dst, "tmp");
    let backup = unique_sibling_path(dst, "old");
    std::fs::create_dir(&tmp)
        .map_err(|e| contextual("create runtime staging directory", &tmp, e))?;
    if let Err(e) = populate(&tmp) {
        // A partial recursive copy can already have created the staging temp; remove it so a failed
        // initial copy does not leak it, matching every other error path in this function.
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(contextual("copy runtime payload", src, e));
    }

    for relative in preserved_dirs {
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|component| matches!(component, std::path::Component::Normal(_)))
        {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "preserved runtime data path must be relative and normalized: {}",
                    relative.display()
                ),
            ));
        }
        let old_data = dst.join(relative);
        let old_metadata = match std::fs::symlink_metadata(&old_data) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(error);
            }
        };
        if old_metadata.file_type().is_symlink() || !old_metadata.is_dir() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "preserved runtime data path is not a private directory: {}",
                    old_data.display()
                ),
            ));
        }
        let staged_data = tmp.join(relative);
        match std::fs::symlink_metadata(&staged_data) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "staged runtime data path is not a directory: {}",
                        staged_data.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(error);
            }
        }
        if let Err(error) = copy_dir_contents(&old_data, &staged_data) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(contextual("preserve runtime data", &old_data, error));
        }
    }

    if !dst.exists() {
        return match directory_replace::rename(&tmp, dst) {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                Err(contextual("publish runtime directory", dst, e))
            }
        };
    }

    if let Err(e) = directory_replace::rename(dst, &backup) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(contextual("retire previous runtime directory", dst, e));
    }
    match directory_replace::rename(&tmp, dst) {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&backup);
            Ok(())
        }
        Err(e) => {
            let _ = directory_replace::rename(&backup, dst);
            let _ = std::fs::remove_dir_all(&tmp);
            Err(contextual("publish replacement runtime directory", dst, e))
        }
    }
}

fn executable_candidates(dir: &Path, exe: &str) -> Vec<PathBuf> {
    let plain = dir.join(exe);
    #[cfg(windows)]
    {
        if Path::new(exe).extension().is_some() {
            return vec![plain];
        }
        let pathext = std::env::var_os("PATHEXT")
            .unwrap_or_else(|| std::ffi::OsString::from(".COM;.EXE;.BAT;.CMD"));
        let mut candidates = vec![plain];
        candidates.extend(
            pathext
                .to_string_lossy()
                .split(';')
                .filter(|ext| !ext.trim().is_empty())
                .map(|ext| dir.join(format!("{exe}{}", ext.trim()))),
        );
        candidates
    }
    #[cfg(not(windows))]
    {
        vec![plain]
    }
}

pub(crate) fn first_existing_file(
    candidates: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    candidates.into_iter().find(|p| is_runnable_file(p))
}

/// First executable entry on `PATH`. `std::env::split_paths` handles the per-OS separator.
pub(crate) fn find_on_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .flat_map(|dir| executable_candidates(&dir, exe))
        .find(|c| is_runnable_file(c))
}

pub(crate) fn is_runnable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        path.is_file()
    }
}
