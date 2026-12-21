//! Bind a managed headless recording to the bytes executed and the isolated lookup root.
use super::{BuildMetadata, Launch, PreparedRuntime};
use crate::content_identity::hash_regular_file;
use crate::launch::LaunchSpec;
use crate::private_fs::create_private_dir;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    io::Read,
    path::{Path, PathBuf},
};

pub(super) const ID: &str = "EMUCAP_DOLPHIN_RECORDING_IDENTITY";
pub(super) const BOOT: &str = "EMUCAP_DOLPHIN_RECORDING_BOOT_PATH";
pub(super) const SYS: &str = "EMUCAP_DOLPHIN_RECORDING_SYS_PATH";

const GC_PAD_CONFIG: &[u8] = b"[GCPad1]\nDevice =\nOptions/Always Connected = True\n";

const WII_REMOTE_CONFIG: &[u8] = b"[Wiimote1]\nSource = 1\nDevice =\nExtension = None\n[Wiimote2]\nSource = 0\n[Wiimote3]\nSource = 0\n[Wiimote4]\nSource = 0\n[BalanceBoard]\nSource = 0\n";

const SETTINGS: [&str; 5] = [
    "--config=Dolphin.Core.CPUCore=0",
    "--config=Dolphin.Core.CPUThread=False",
    "--config=Dolphin.Core.DSPHLE=True",
    "--config=Dolphin.Core.SkipIPL=True",
    "--config=Dolphin.Core.WiiSDCard=False",
];

pub fn instruction_recording_profile() -> crate::live::runtime::ExecutionProfileIdentity {
    recording_profile(None)
}

pub fn gc_pad_recording_profile() -> crate::live::runtime::ExecutionProfileIdentity {
    recording_profile(Some(("GCPadNew.ini", GC_PAD_CONFIG)))
}

pub fn wii_acl_recording_profile() -> crate::live::runtime::ExecutionProfileIdentity {
    recording_profile(Some(("WiimoteNew.ini", WII_REMOTE_CONFIG)))
}

fn stages_gc_pad(system: &str, api: u32) -> bool {
    system == "gamecube" && api >= 11
}

fn pad_config(system: &str, api: u32) -> Option<(&'static str, &'static [u8])> {
    if stages_gc_pad(system, api) {
        Some(("GCPadNew.ini", GC_PAD_CONFIG))
    } else if system == "wii" && api >= 12 {
        Some(("WiimoteNew.ini", WII_REMOTE_CONFIG))
    } else {
        None
    }
}

pub fn recording_profile_for_host(
    system: &str,
    api: u32,
) -> crate::live::runtime::ExecutionProfileIdentity {
    recording_profile(pad_config(system, api))
}

fn recording_profile(
    config: Option<(&str, &[u8])>,
) -> crate::live::runtime::ExecutionProfileIdentity {
    let mut digest = Sha256::new();
    digest.update(b"dolphin-headless-single-file-fresh-user-v1\0");
    for setting in SETTINGS {
        digest.update(setting);
        digest.update([0]);
    }
    if let Some((name, bytes)) = config {
        digest.update(b"Config/");
        digest.update(name);
        digest.update([0]);
        digest.update(bytes);
    }
    crate::live::runtime::ExecutionProfileIdentity {
        id: "dolphin_ppc_instruction_recording".into(),
        conditions_sha256: hex::encode(digest.finalize()),
    }
}

pub(super) struct Files {
    pub boot: PathBuf,
    sys: PathBuf,
    identity: String,
}

fn tree(root: &Path, dir: &Path, entries: &mut BTreeMap<String, String>) -> io::Result<()> {
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other(
            "Dolphin Sys directory is not a real directory",
        ));
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            tree(root, &path, entries)?;
        } else if ty.is_file() {
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .ok_or_else(|| io::Error::other("non UTF-8 Sys entry"))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if relative.contains(['\n', '\r']) {
                return Err(io::Error::other("invalid Sys filename"));
            }
            entries.insert(relative, hash_regular_file(&path, u64::MAX)?.1);
        } else {
            return Err(io::Error::other(
                "unsupported non-regular Dolphin Sys entry",
            ));
        }
    }
    Ok(())
}

fn manifest(entries: &BTreeMap<String, String>) -> String {
    let mut h = Sha256::new();
    for (name, sha) in entries {
        h.update(sha.as_bytes());
        h.update(b"  ");
        h.update(name.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

pub fn supports_executable_entry(path: &Path) -> bool {
    path.extension()
        .and_then(|x| x.to_str())
        .is_some_and(|x| x.eq_ignore_ascii_case("dol") || x.eq_ignore_ascii_case("elf"))
}

fn direct(path: &Path) -> io::Result<()> {
    let extension = path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let name = path
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(
        extension.as_str(),
        "iso" | "gcm" | "gcz" | "ciso" | "tgc" | "wbfs" | "wia" | "rvz" | "dol" | "elf"
    ) || name.ends_with(".part0.iso")
        || (name == "main.dol"
            && path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|d| d.eq_ignore_ascii_case("sys"))
            && path.with_file_name("boot.bin").is_file())
    {
        return Err(io::Error::other(
            "Dolphin recording requires a standalone DOL/ELF or single-file disc",
        ));
    }
    let mut magic = [0; 4];
    crate::path_safety::open_regular_file_no_follow(path)?.read_exact(&mut magic)?;
    let mut wbfs_sibling = path.to_path_buf();
    if &magic == b"WBFS" {
        let original = path
            .file_name()
            .and_then(|x| x.to_str())
            .ok_or_else(|| io::Error::other("invalid disc filename"))?;
        let mut sibling = original.to_owned();
        sibling.pop();
        sibling.push('1');
        wbfs_sibling.set_file_name(sibling);
    }
    if &magic == b"EGGS" || (&magic == b"WBFS" && wbfs_sibling.try_exists()?) {
        return Err(io::Error::other(
            "multipart disc reader is outside the single-media recording profile",
        ));
    }
    Ok(())
}

fn recording_system_directory(binary: &Path, home: &Path) -> io::Result<PathBuf> {
    let adjacent = binary
        .parent()
        .ok_or_else(|| io::Error::other("Dolphin runtime has no parent"))?
        .join("Sys");
    let sys = adjacent.canonicalize()?;
    let runtime_dir = home.join("runtime").canonicalize()?;
    if sys != runtime_dir.join("Sys") {
        return Err(io::Error::other(
            "Dolphin recording Sys must be private to the generation",
        ));
    }
    // On Windows Dolphin compares the lexical path from GetModuleFileNameW
    // with the supplied path. canonicalize() adds a verbatim prefix that the
    // loaded executable need not have. Keep its spelling after the identity check.
    #[cfg(windows)]
    return std::path::absolute(adjacent);
    #[cfg(not(windows))]
    Ok(sys)
}

impl Files {
    pub(super) fn prepare(
        launch: &Launch,
        portable: &PreparedRuntime,
        host: &BuildMetadata,
        entry: bool,
    ) -> io::Result<Self> {
        if launch.display
            || launch.runtime.is_none()
            || !matches!(launch.system, "gamecube" | "wii")
        {
            return Err(io::Error::other(
                "Dolphin recording requires a managed headless GameCube or Wii launch",
            ));
        }
        let original = Path::new(launch.content);
        direct(original)?;
        let binary = hash_regular_file(&portable.binary, u64::MAX)?.1;
        if host.digest_for(launch.binary) != Some(binary.as_str()) {
            return Err(io::Error::other(
                "staged Dolphin executable differs from the official build digest",
            ));
        }
        let expected = host
            .sys_manifest_sha256
            .as_deref()
            .ok_or_else(|| io::Error::other("missing Dolphin Sys build identity"))?;
        let sys = recording_system_directory(&portable.binary, &portable.home)?;
        let mut assets = BTreeMap::new();
        tree(&sys, &sys, &mut assets)?;
        let components = manifest(&assets);
        if assets.is_empty() || components != expected {
            return Err(io::Error::other(
                "generation Dolphin Sys differs from its build manifest",
            ));
        }
        for name in assets.keys() {
            let path = sys.join(name);
            let mut perms = fs::metadata(&path)?.permissions();
            perms.set_readonly(true);
            fs::set_permissions(&path, perms)?;
        }
        let firmware: BTreeMap<_, _> = assets
            .into_iter()
            .filter(|(path, _)| path.starts_with("GC/") || path.starts_with("Wii/"))
            .collect();
        if firmware.is_empty() {
            return Err(io::Error::other(
                "missing bundled Dolphin GC/Wii system resources",
            ));
        }
        // No recording configuration import. Dolphin starts with a new, generation-owned user/NAND.
        if fs::read_dir(&portable.user_dir)?.next().is_some() {
            return Err(io::Error::other(
                "Dolphin recording needs a fresh generation user directory",
            ));
        }
        if let Some((filename, bytes)) = pad_config(launch.system, host.host_api) {
            let config = portable.user_dir.join("Config");
            create_private_dir(&config)?;
            crate::private_fs::write_private_file(&config.join(filename), bytes)?;
        }
        let media = portable.home.join("recording-media");
        create_private_dir(&media)?;
        let boot = media.join(original.file_name().unwrap());
        let digest = hash_regular_file(original, u64::MAX)?;
        crate::path_safety::atomic_copy_file(original, &boot)?;
        if hash_regular_file(&boot, u64::MAX)? != digest {
            return Err(io::Error::other(
                "Dolphin recording input changed while staging",
            ));
        }
        let boot = boot.canonicalize()?;
        let mut perms = fs::metadata(&boot)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(&boot, perms)?;
        let mut identity = json!({
            "entry_requested": entry,
            "primary_content_sha1": digest.0,
            "primary_content_sha256": digest.1,
            "primary_content_bytes": digest.2,
            "host_binary_sha256": binary,
            "host_source_commit": host.commit,
            "host_patchset_sha256": host.patchset_sha256,
            "upstream": host.upstream,
            "runtime_components_sha256": components,
            "firmware_manifest_sha256": manifest(&firmware),
        });
        add_recording_capabilities(&mut identity, launch.system, host.host_api, entry)?;
        Ok(Self {
            boot,
            sys,
            identity: identity.to_string(),
        })
    }
}

fn add_recording_capabilities(
    identity: &mut serde_json::Value,
    system: &str,
    api: u32,
    entry: bool,
) -> io::Result<()> {
    use crate::live::dispatch_recording::{
        dolphin_capability, dolphin_gc_si_capability, dolphin_wii_acl_capability,
    };

    let cpu = dolphin_capability(entry, api >= 10).map_err(io::Error::other)?;
    if stages_gc_pad(system, api) {
        identity["gc_si_capability"] =
            json!(dolphin_gc_si_capability(&cpu).map_err(io::Error::other)?);
    }
    if system == "wii" && api >= 12 {
        identity["wii_acl_capability"] =
            json!(dolphin_wii_acl_capability(&cpu).map_err(io::Error::other)?);
    }
    identity["capability"] = json!(cpu);
    Ok(())
}

// BootParameters::GenerateFromFile unifies separators before the producer
// compares its boot parameter to this independent, verified staging path.
// Preserve the spelling for non-Windows filenames containing backslashes.
fn recorded_boot_name(path: &Path) -> std::borrow::Cow<'_, str> {
    let name = path.to_string_lossy();
    #[cfg(windows)]
    if name.contains('\\') {
        return name.replace('\\', "/").into();
    }
    name
}

pub(super) fn configure(spec: LaunchSpec, files: Option<&Files>) -> LaunchSpec {
    if let Some(f) = files {
        spec.env(ID, &f.identity)
            .env(BOOT, recorded_boot_name(&f.boot))
            .env(SYS, f.sys.to_string_lossy())
            .args(SETTINGS)
    } else {
        spec.env(ID, "").env(SYS, "").env(BOOT, "")
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
