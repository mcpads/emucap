//! Mednafen (Saturn / PSX / PC Engine / PC-FX / Mega Drive / WonderSwan / Neo Geo Pocket) launch orchestration. One
//! built binary handles every system; the caller passes the force_module. We run a per-generation copy of
//! the binary so that
//! rebuilding the shared work tree doesn't disturb a running instance (the copy is a separate inode).

use super::spec::{mednafen_spec_with_conditions, MednafenSpecOpts, SpecOpts};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

pub const PCFX_BIOS_SHA256: &str =
    "4b44ccf5d84cc83daa2e6a2bee00fdafa14eb58bdf5859e96d8861a891675417";
pub const MD_REPEATABLE_PROFILE_ID: &str = "mednafen_md_repeatable";
pub const MD_REPEATABLE_CONDITIONS_SHA256: &str =
    "c2e0f5529d92090521831109ff2e757f48140234c2f145651c790f0e41ef6d69";
pub const MD_SAVE_CONDITIONS_SHA256: &str =
    "7d84057505f30c968f4db2ab8f23c3a77098dd4c86c9c9f3e5e2eaef7a8d5216";
const PCFX_BIOS_SIZE: u64 = 1024 * 1024;
const SHARED_FIRMWARE_NAMES: &[&str] = &[
    "sega_101.bin",
    "mpr-17933.bin",
    "scph5500.bin",
    "scph5501.bin",
    "scph5502.bin",
    "syscard3.pce",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildMetadata {
    pub upstream: String,
    pub upstream_revision: String,
    pub patchset_sha256: String,
    pub binary_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md_repeatable_conditions_sha256: Option<String>,
}

pub fn md_repeatable_conditions(metadata: Option<&BuildMetadata>) -> &str {
    metadata
        .and_then(|m| m.md_repeatable_conditions_sha256.as_deref())
        .unwrap_or(MD_REPEATABLE_CONDITIONS_SHA256)
}

fn metadata_path(binary: &Path) -> PathBuf {
    let mut value = binary.as_os_str().to_os_string();
    value.push(".emucap-build.json");
    PathBuf::from(value)
}

pub fn read_build_metadata(binary: &Path) -> std::io::Result<Option<BuildMetadata>> {
    let path = metadata_path(binary);
    let bytes = match crate::path_safety::read_bounded_regular_file_no_follow(&path, 256 * 1024) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata: BuildMetadata = serde_json::from_slice(&bytes).map_err(|error| {
        Error::new(
            ErrorKind::InvalidData,
            format!("invalid Mednafen build sidecar {}: {error}", path.display()),
        )
    })?;
    let digest =
        |value: &str| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
    if metadata.upstream.is_empty()
        || metadata.upstream_revision.is_empty()
        || !digest(&metadata.patchset_sha256)
        || !digest(&metadata.binary_sha256)
        || metadata
            .md_repeatable_conditions_sha256
            .as_deref()
            .is_some_and(|s| s != MD_SAVE_CONDITIONS_SHA256)
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "Mednafen build sidecar identity is incomplete",
        ));
    }
    let mut file = File::open(binary)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual = hex::encode(hasher.finalize());
    if !metadata.binary_sha256.eq_ignore_ascii_case(&actual) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "Mednafen build sidecar binary_sha256 does not match {}",
                binary.display()
            ),
        ));
    }
    Ok(Some(metadata))
}

fn default_pcfx_bios_source() -> std::io::Result<PathBuf> {
    Ok(super::emu_home_base()?.join("firmware/pcfx.rom"))
}

/// Shared operator-supplied firmware inventory. Managed launches copy only the
/// canonical Mednafen filenames they understand into the generation-owned profile.
pub fn default_firmware_root() -> std::io::Result<PathBuf> {
    Ok(super::emu_home_base()?.join("firmware"))
}

fn resolve_firmware_root() -> std::io::Result<(PathBuf, bool)> {
    let explicit = std::env::var_os("EMUCAP_MEDNAFEN_FIRMWARE");
    let root = explicit
        .as_ref()
        .map(|path| Ok(PathBuf::from(path)))
        .unwrap_or_else(default_firmware_root)?;
    if explicit.is_some() && !root.is_absolute() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "EMUCAP_MEDNAFEN_FIRMWARE must be an absolute directory",
        ));
    }
    Ok((root, explicit.is_some()))
}

pub fn runtime_home(port: u16, _repeatable: bool) -> std::io::Result<PathBuf> {
    super::emu_generation_dir("mednafen", port, None)
}

/// Resolve the Mednafen profile owned by an already prepared managed generation.
pub fn managed_runtime_home(port: u16, runtime: super::RuntimeEnv<'_>) -> std::io::Result<PathBuf> {
    super::emu_generation_dir("mednafen", port, Some(runtime))
}

fn prepare_runtime_home_for(
    port: u16,
    runtime: Option<super::RuntimeEnv<'_>>,
) -> std::io::Result<PathBuf> {
    let base = super::emu_home_base()?;
    let home = match runtime {
        Some(runtime) => managed_runtime_home(port, runtime)?,
        None => runtime_home(port, false)?,
    };
    if super::has_symlink_component_under(&base, &home) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "Mednafen runtime home is not private because it contains a symlink: {}",
                home.display()
            ),
        ));
    }
    let firmware = home.join("firmware");
    if super::has_symlink_component_under(&base, &firmware) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "Mednafen runtime firmware directory is not private: {}",
                firmware.display()
            ),
        ));
    }
    std::fs::create_dir_all(&firmware)?;

    let (source, explicit) = resolve_firmware_root()?;
    if !source.exists() {
        if explicit {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!(
                    "EMUCAP_MEDNAFEN_FIRMWARE directory does not exist: {}",
                    source.display()
                ),
            ));
        }
        return Ok(home);
    }
    if !source.is_dir() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "Mednafen firmware inventory is not a directory: {}",
                source.display()
            ),
        ));
    }
    for name in SHARED_FIRMWARE_NAMES {
        let src = source.join(name);
        if src.is_file() {
            super::copy_file_replace(&src, &firmware.join(name))?;
        }
    }
    Ok(home)
}

#[cfg(test)]
fn prepare_runtime_home(port: u16) -> std::io::Result<PathBuf> {
    prepare_runtime_home_for(port, None)
}

/// Resolve the operator-supplied PC-FX BIOS without touching Mednafen's user profile.
///
/// Source order: `EMUCAP_PCFX_BIOS`, then `<emucap-home>/firmware/pcfx.rom`.
/// Mednafen's PC-FX module requires the version 1.00 BIOS; fail before process spawn when
/// the file is missing, wrong-sized, or not that known image.
pub fn resolve_pcfx_bios() -> std::io::Result<PathBuf> {
    let explicit = std::env::var_os("EMUCAP_PCFX_BIOS");
    let path = explicit
        .as_ref()
        .map(|path| Ok(PathBuf::from(path)))
        .unwrap_or_else(default_pcfx_bios_source)?;
    if explicit.is_some() && !path.is_absolute() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "EMUCAP_PCFX_BIOS must be an absolute path",
        ));
    }
    let bytes = std::fs::read(&path).map_err(|error| {
        Error::new(
            error.kind(),
            format!(
                "PC-FX needs the version 1.00 pcfx.rom BIOS: set EMUCAP_PCFX_BIOS or place it at {}: {error}",
                path.display()
            ),
        )
    })?;
    if bytes.len() as u64 != PCFX_BIOS_SIZE {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "PC-FX BIOS must be {PCFX_BIOS_SIZE} bytes, got {} at {}",
                bytes.len(),
                path.display()
            ),
        ));
    }
    let actual = hex::encode(Sha256::digest(&bytes));
    if actual != PCFX_BIOS_SHA256 {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "PC-FX BIOS is not the supported version 1.00 image: sha256={actual} path={}",
                path.display()
            ),
        ));
    }
    Ok(path)
}

/// Resolve the Mednafen binary. Returns `(path, explicit)`: `explicit == true` means the caller pinned
/// `MEDNAFEN_BIN`, so it's trusted as-is and must not be copied. Repo-local and PATH binaries are copied
/// per port before launch.
pub fn resolve_binary(repo_root: &Path) -> Option<(PathBuf, bool)> {
    if let Some(explicit) = std::env::var_os("MEDNAFEN_BIN") {
        let p = PathBuf::from(explicit);
        if super::is_runnable_file(&p) {
            return Some((p, true));
        }
    }
    repo_local_binary(repo_root)
        .or_else(|| super::first_existing_file(default_install_candidates()))
        .or_else(|| super::find_on_path("mednafen"))
        .map(|p| (p, false))
}

pub fn default_install_candidates() -> Vec<PathBuf> {
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        Vec::new()
    }
    #[cfg(any(windows, all(unix, not(target_os = "macos"))))]
    {
        let mut candidates = Vec::new();
        #[cfg(windows)]
        {
            for key in [
                "LOCALAPPDATA",
                "ProgramFiles",
                "ProgramFiles(x86)",
                "USERPROFILE",
            ] {
                if let Some(base) = std::env::var_os(key).map(PathBuf::from) {
                    candidates.push(base.join("Programs/Mednafen/mednafen.exe"));
                    candidates.push(base.join("Mednafen/mednafen.exe"));
                    candidates.push(base.join("mednafen/mednafen.exe"));
                }
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                candidates.push(home.join(".local/bin/mednafen"));
            }
        }
        candidates
    }
}

fn repo_local_binary(repo_root: &Path) -> Option<PathBuf> {
    let src = repo_root.join("adapters/mednafen/work/mednafen/src");
    let name = if cfg!(windows) {
        "mednafen.exe"
    } else {
        "mednafen"
    };
    let p = src.join(name);
    super::is_runnable_file(&p).then_some(p)
}

fn default_binary_name() -> &'static str {
    if cfg!(windows) {
        "mednafen.exe"
    } else {
        "mednafen"
    }
}

fn run_binary_path(src: &Path, dir: &Path) -> PathBuf {
    dir.join(
        src.file_name()
            .unwrap_or_else(|| OsStr::new(default_binary_name())),
    )
}

pub struct Launch<'a> {
    pub binary: &'a Path,
    /// The caller pinned MEDNAFEN_BIN — run it in place instead of copying.
    pub explicit_binary: bool,
    pub content: &'a str,
    /// The approved graph staged into this launch generation by the managed launcher.
    pub content_graph: Option<&'a crate::content_identity::ContentIdentity>,
    /// force_module (ss / psx / pce / pcfx / md / wswan / ngp), or None to let Mednafen auto-detect.
    pub module: Option<&'a str>,
    pub log_path: &'a Path,
    pub port: u16,
    pub name: Option<&'a str>,
    pub session_token: Option<&'a str>,
    pub runtime: Option<super::RuntimeEnv<'a>>,
    pub headless: bool,
    /// Explicit audio-output policy. False preserves the debugger-oriented silent default.
    pub sound: bool,
    /// Halt before the first guest instruction and service control while halted.
    pub start_frozen: bool,
    /// Select the advertised repeatable Mega Drive execution conditions.
    pub repeatable: bool,
    /// Declared cartridge battery bytes, placed before the first load.
    pub battery: Option<&'a [u8]>,
}

fn copy_run_binary(src: &Path, dst: &Path) -> std::io::Result<()> {
    super::copy_file_replace(src, dst)?;
    super::copy_adjacent_dlls(
        src,
        dst.parent().ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "runtime binary has no parent directory",
            )
        })?,
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn saved_cue_digest<'a>(
    module: Option<&str>,
    staged_entry: &Path,
    approved: Option<&'a crate::content_identity::ContentIdentity>,
) -> std::io::Result<&'a str> {
    use crate::content_identity::{identify_composite_content_for_adapter, ContentIdentityScope};
    let Some(graph) = approved.filter(|graph| {
        matches!(module, Some("ss" | "pcfx")) && graph.scope == ContentIdentityScope::CueGraph
    }) else {
        return Ok("");
    };
    if identify_composite_content_for_adapter(staged_entry, Some("mednafen"))?.as_ref()
        != Some(graph)
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "staged Mednafen CUE graph differs from its approved identity",
        ));
    }
    Ok(&graph.digest)
}

/// Keep the original ROM basename so Mednafen can enforce its built-in filename and region checks.
fn stage_saturn_jp_bios(source: &Path, home: &Path) -> std::io::Result<PathBuf> {
    let Some(name) = source.file_name() else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected a Saturn BIOS filename",
        ));
    };
    if !source.is_absolute() || !source.is_file() || source.metadata()?.len() != 512 * 1024 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "EMUCAP_SATURN_JP_BIOS requires an absolute 512 KiB ROM file",
        ));
    }
    let folder = home.join("firmware").join("selected-jp");
    if super::has_symlink_component_under(home, &folder) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "selected Saturn firmware directory is not private",
        ));
    }
    std::fs::create_dir_all(&folder)?;
    let dest = folder.join(name);
    super::copy_file_replace(source, &dest)?;
    Ok(dest)
}

/// Launch Mednafen detached for emucap. Every module receives a generation-owned Mednafen home. Known
/// firmware files are copied from the shared emucap inventory, and PC-FX additionally receives its
/// explicitly validated BIOS path. The user's Mednafen profile is never read or changed.
pub fn launch(l: &Launch) -> std::io::Result<u32> {
    if l.repeatable && l.module != Some("md") {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "repeatable Mednafen execution is supported only for Mega Drive",
        ));
    }
    let build_metadata = read_build_metadata(l.binary)?;
    let runtime_home = prepare_runtime_home_for(l.port, l.runtime)?;
    if let Some(bytes) = l.battery {
        super::battery::place(&runtime_home.join("sav"), l.content, "sav", bytes)?;
    }
    let run_binary = if l.explicit_binary {
        l.binary.to_path_buf()
    } else {
        let dst = run_binary_path(l.binary, &runtime_home);
        copy_run_binary(l.binary, &dst)?;
        #[cfg(unix)]
        super::packaged_libraries::stage("mednafen", l.binary, &dst, &runtime_home)?;
        dst
    };
    let opts = SpecOpts {
        content: l.content,
        port: l.port,
        name: l.name,
        session_token: l.session_token,
        runtime: l.runtime,
        headless: l.headless,
    };
    let pcfx_bios = if l.module == Some("pcfx") {
        Some(resolve_pcfx_bios()?)
    } else {
        None
    };
    let saturn_jp_bios = if l.module == Some("ss") {
        std::env::var_os("EMUCAP_SATURN_JP_BIOS")
            .map(|source| stage_saturn_jp_bios(Path::new(&source), &runtime_home))
            .transpose()?
    } else {
        None
    };
    let mut spec = mednafen_spec_with_conditions(
        &run_binary,
        l.log_path,
        &runtime_home,
        &MednafenSpecOpts {
            module: l.module,
            sound: l.sound,
            pcfx_bios: pcfx_bios.as_deref(),
            saturn_jp_bios: saturn_jp_bios.as_deref(),
            start_frozen: l.start_frozen,
            repeatable: l.repeatable,
        },
        &opts,
        md_repeatable_conditions(build_metadata.as_ref()),
    );
    let cue_digest = saved_cue_digest(
        l.module,
        Path::new(l.content),
        l.runtime.and(l.content_graph),
    )?;
    spec = spec.env("EMUCAP_MEDNAFEN_CUE_GRAPH_SHA256", cue_digest);
    if let Some(metadata) = build_metadata {
        spec = spec
            .env("EMUCAP_MEDNAFEN_BINARY_SHA256", metadata.binary_sha256)
            .env("EMUCAP_MEDNAFEN_UPSTREAM", metadata.upstream)
            .env(
                "EMUCAP_MEDNAFEN_UPSTREAM_REVISION",
                metadata.upstream_revision,
            )
            .env("EMUCAP_MEDNAFEN_PATCHSET_SHA256", metadata.patchset_sha256);
    }
    super::spawn_detached(&spec)
}

#[cfg(test)]
#[path = "mednafen_tests.rs"]
mod tests;
