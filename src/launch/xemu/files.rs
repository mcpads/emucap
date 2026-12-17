use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileIdentity {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareInventory {
    pub root: PathBuf,
    pub mcpx: PathBuf,
    pub flash: PathBuf,
    pub hdd_template: PathBuf,
    pub snapshot_selected: bool,
    pub eeprom_template: Option<PathBuf>,
    pub mcpx_identity: FileIdentity,
    pub flash_identity: FileIdentity,
    pub hdd_template_identity: FileIdentity,
    pub eeprom_template_identity: Option<FileIdentity>,
}

fn managed_firmware_root() -> io::Result<PathBuf> {
    Ok(super::super::emu_home_base()?.join("firmware/xemu"))
}

pub fn resolve_firmware() -> io::Result<FirmwareInventory> {
    resolve_firmware_with_snapshot(None)
}

pub fn resolve_firmware_with_snapshot(disk: Option<&Path>) -> io::Result<FirmwareInventory> {
    if let Some(image) = disk {
        if !image.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Xbox snapshot HDD path must be absolute",
            ));
        }
        verify_standalone_hdd(image)?;
    }
    if let Some(explicit) = std::env::var_os("EMUCAP_XEMU_FIRMWARE") {
        let root = PathBuf::from(explicit);
        if !root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "EMUCAP_XEMU_FIRMWARE must be an absolute directory",
            ));
        }
        return validate_firmware_with_disk(&root, disk);
    }
    let root = managed_firmware_root()?;
    if root.is_dir()
        && (disk.is_some() || root.join("xbox_hdd.qcow2").is_file())
        && ["mcpx_1.0.bin", "Complex_4627.bin"]
            .iter()
            .all(|name| root.join(name).exists())
    {
        return validate_firmware_with_disk(&root, disk);
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "original Xbox firmware inventory is unavailable; set EMUCAP_XEMU_FIRMWARE to an absolute directory containing mcpx_1.0.bin, Complex_4627.bin, and xbox_hdd.qcow2",
    ))
}

pub fn validate_firmware_root(root: &Path) -> io::Result<FirmwareInventory> {
    validate_firmware_with_disk(root, None)
}

fn validate_firmware_with_disk(root: &Path, disk: Option<&Path>) -> io::Result<FirmwareInventory> {
    let metadata = fs::symlink_metadata(root)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "xemu firmware inventory must be a plain directory: {}",
                root.display()
            ),
        ));
    }
    let mcpx = root.join("mcpx_1.0.bin");
    let flash = root.join("Complex_4627.bin");
    let hdd_template = disk
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join("xbox_hdd.qcow2"));
    let eeprom_candidate = root.join("xemu_eeprom.bin");
    let mcpx_identity = identity_for_regular_file(&mcpx)?;
    if mcpx_identity.size != 512 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "xemu MCPX must be exactly 512 bytes, got {}",
                mcpx_identity.size
            ),
        ));
    }
    let flash_identity = identity_for_regular_file(&flash)?;
    if ![256 * 1024, 512 * 1024, 1024 * 1024].contains(&flash_identity.size) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "xemu flash ROM must be 256 KiB, 512 KiB, or 1 MiB, got {} bytes",
                flash_identity.size
            ),
        ));
    }
    let hdd_template_identity = identity_for_regular_file(&hdd_template)?;
    let (mut hdd, _) = open_regular_no_follow(&hdd_template)?;
    let mut magic = [0_u8; 4];
    hdd.read_exact(&mut magic)?;
    if magic != *b"QFI\xfb" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "xemu HDD template is not a QCOW image",
        ));
    }
    let (eeprom_template, eeprom_template_identity) = match fs::symlink_metadata(&eeprom_candidate)
    {
        Ok(_) => {
            let identity = identity_for_regular_file(&eeprom_candidate)?;
            if identity.size != 256 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "xemu EEPROM template must be 256 bytes, got {}",
                        identity.size
                    ),
                ));
            }
            (Some(eeprom_candidate), Some(identity))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (None, None),
        Err(error) => return Err(error),
    };
    Ok(FirmwareInventory {
        root: root.to_path_buf(),
        snapshot_selected: disk.is_some(),
        mcpx,
        flash,
        hdd_template,
        eeprom_template,
        mcpx_identity,
        flash_identity,
        hdd_template_identity,
        eeprom_template_identity,
    })
}

/// The recording manifest hashes this generation's QCOW2 file. Reject disk
/// layouts whose guest sectors would also come from a second host file.
pub(crate) fn verify_standalone_hdd(path: &Path) -> io::Result<()> {
    let (mut file, _) = open_regular_no_follow(path)?;
    verify_standalone_hdd_header(&mut file)
}

pub(crate) fn verify_standalone_hdd_header(mut file: impl Read) -> io::Result<()> {
    let mut header = [0u8; 72]; // QCOW2 v2 header, big endian
    file.read_exact(&mut header)?;
    let version = u32::from_be_bytes(header[4..8].try_into().unwrap());
    if &header[..4] != b"QFI\xfb" || !matches!(version, 2 | 3) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Xbox recording requires a QCOW2 v2 or v3 HDD",
        ));
    }
    if header[8..20].iter().any(|b| *b != 0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Xbox recording requires an HDD without a backing file",
        ));
    }
    if version == 3 {
        let mut features = [0u8; 8];
        file.read_exact(&mut features)?;
        if u64::from_be_bytes(features) & (1 << 2) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Xbox recording requires an HDD without an external data file",
            ));
        }
    }
    Ok(())
}

fn open_regular_no_follow(path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
    let before = fs::symlink_metadata(path)?;
    if before.file_type().is_symlink() || !before.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected a regular non-symlink file: {}", path.display()),
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.len() != before.len() {
        return Err(io::Error::other(format!(
            "file changed while opening: {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return Err(io::Error::other(format!(
                "file identity changed while opening: {}",
                path.display()
            )));
        }
    }
    Ok((file, opened))
}

pub(crate) fn hash_reader(mut reader: impl Read) -> io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut size = 0_u64;
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size = size
            .checked_add(count as u64)
            .ok_or_else(|| io::Error::other("file size overflow while hashing"))?;
        hasher.update(&buffer[..count]);
    }
    Ok((size, hex::encode(hasher.finalize())))
}

pub fn identity_for_regular_file(path: &Path) -> io::Result<FileIdentity> {
    let (file, metadata) = open_regular_no_follow(path)?;
    let (size, sha256) = hash_reader(file)?;
    if size != metadata.len() {
        return Err(io::Error::other(format!(
            "file changed while hashing: {}",
            path.display()
        )));
    }
    Ok(FileIdentity { size, sha256 })
}

pub(crate) fn copy_verified(
    source: &Path,
    destination: &Path,
    expected: &FileIdentity,
) -> io::Result<()> {
    let (mut input, metadata) = open_regular_no_follow(source)?;
    if metadata.len() != expected.size {
        return Err(io::Error::other(format!(
            "source changed before managed copy: {}",
            source.display()
        )));
    }
    let mut output = crate::private_fs::create_private_file(destination)?;
    let mut hasher = Sha256::new();
    let mut copied = 0_u64;
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
        hasher.update(&buffer[..count]);
        copied += count as u64;
    }
    output.flush()?;
    output.sync_all()?;
    let actual = hex::encode(hasher.finalize());
    if copied != expected.size || actual != expected.sha256 {
        drop(output);
        let _ = fs::remove_file(destination);
        return Err(io::Error::other(format!(
            "source changed while creating managed copy: {}",
            source.display()
        )));
    }
    Ok(())
}
